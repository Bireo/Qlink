//! Resumable Chunked File Transfer & Directory Browser over dedicated QUIC Bi-Stream (`0x03`).
//!
//! Features:
//! - Directory listing (`ListDir`) with size, type, and mtime
//! - File metadata + prefix BLAKE3 hash (`Stat`) for safe resume verification
//! - Chunked `Download` & `Upload` with arbitrary byte `offset` resume
//! - End-to-end BLAKE3 digest verification for every transferred slice
//! - Optional `file_root` sandboxing on Host to prevent path traversal when configured

use crate::STREAM_FILE_TRANSFER;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};

#[path = "scoped_file.rs"]
mod scoped_file;
pub use scoped_file::FileRootBinding;
use scoped_file::ScopedUpload;

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns a unique sibling staging path `<target>.qlink-part-<ts>-<seq>` so failed or
/// revoked uploads never destroy an existing target file.
fn make_staging_path(target: &Path) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = target
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("upload"));
    name.push(format!(".qlink-part-{ts}-{seq}"));
    target.with_file_name(name)
}

/// Atomically replaces `final_path` with `staging_path` after durable `sync_all`.
pub async fn atomic_commit(staging_path: &Path, final_path: &Path) -> Result<()> {
    let src = staging_path.to_path_buf();
    let dst = final_path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows::core::PCWSTR;
            use windows::Win32::Storage::FileSystem::{
                MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
            };
            let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
            let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
            win_native::run_with_user_drive_impersonation(&dst, || {
                unsafe {
                    MoveFileExW(
                        PCWSTR(src_w.as_ptr()),
                        PCWSTR(dst_w.as_ptr()),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                }
                .map_err(|_| std::io::Error::last_os_error())
            })
            .with_context(|| format!("atomic MoveFileExW {:?} -> {:?}", src, dst))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            std::fs::rename(&src, &dst)
                .with_context(|| format!("atomic rename {:?} -> {:?}", src, dst))?;
            Ok(())
        }
    })
    .await?
}

/// Checks whether the volume containing `dir` has enough free space for `required_bytes`.
pub fn preflight_disk_space(dir: &Path, required_bytes: u64) -> Result<()> {
    if required_bytes == 0 {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let check_dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        let wide: Vec<u16> = check_dir.as_os_str().encode_wide().chain(Some(0)).collect();
        let res = win_native::run_with_user_drive_impersonation(check_dir, || {
            let mut free_avail = 0u64;
            unsafe {
                GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free_avail), None, None)
            }
            .map(|_| free_avail)
            .map_err(|_| std::io::Error::last_os_error())
        });
        if let Ok(free_avail) = res {
            if free_avail < required_bytes {
                return Err(anyhow!(
                    "insufficient disk space: need {required_bytes} bytes, available {free_avail} bytes"
                ));
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (dir, required_bytes);
    }
    Ok(())
}

const CHUNK_SIZE: usize = 256 * 1024;
const MAX_JSON_HEADER_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_DIR_PAGE_LIMIT: u32 = 500;
pub const MAX_DIR_PAGE_LIMIT: u32 = 2000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FileRequest {
    ListDir {
        path: String,
    },
    ListDirPage {
        path: String,
        #[serde(default)]
        cursor: u32,
        #[serde(default)]
        limit: u32,
        #[serde(default)]
        query: String,
    },
    Stat {
        path: String,
        #[serde(default)]
        hash_prefix_bytes: u64,
    },
    Download {
        remote_path: String,
        #[serde(default)]
        offset: u64,
        /// Optional cap (0 = transfer until EOF).
        #[serde(default)]
        max_bytes: u64,
    },
    Upload {
        remote_path: String,
        #[serde(default)]
        offset: u64,
        /// Exact byte count that will follow on the QUIC stream after this header.
        data_bytes: u64,
        #[serde(default)]
        truncate_if_zero: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirEntryInfo {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix_s: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirListingPage {
    pub path: String,
    pub entries: Vec<DirEntryInfo>,
    pub total_count: u32,
    pub next_cursor: u32,
    pub has_more: bool,
    pub skipped_count: u32,
    #[serde(default)]
    pub error_kind: String,
}

pub type DirPageResult = DirListingPage;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FileResponse {
    DirList {
        path: String,
        entries: Vec<DirEntryInfo>,
    },
    DirPage {
        path: String,
        entries: Vec<DirEntryInfo>,
        total_count: u32,
        next_cursor: u32,
        has_more: bool,
        skipped_count: u32,
        #[serde(default)]
        error_kind: String,
    },
    StatInfo {
        exists: bool,
        is_dir: bool,
        size: u64,
        modified_unix_s: u64,
        prefix_blake3_hex: Option<String>,
    },
    DownloadStart {
        total_size: u64,
        offset: u64,
        data_bytes: u64,
    },
    DownloadDone {
        blake3_hex: String,
    },
    UploadReady {
        offset: u64,
    },
    UploadDone {
        written_bytes: u64,
        final_size: u64,
        blake3_hex: String,
    },
    Error {
        message: String,
    },
}

async fn write_json_frame<T: Serialize>(send: &mut quinn::SendStream, val: &T) -> Result<()> {
    let payload = serde_json::to_vec(val)?;
    send.write_all(&(payload.len() as u32).to_be_bytes()).await?;
    send.write_all(&payload).await?;
    Ok(())
}

async fn read_json_frame<T: for<'de> Deserialize<'de>>(recv: &mut quinn::RecvStream) -> Result<T> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_JSON_HEADER_BYTES {
        return Err(anyhow!("invalid file JSON header length: {len}"));
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

pub(crate) async fn write_error_response(send: &mut quinn::SendStream, msg: &str) -> Result<()> {
    write_json_frame(
        send,
        &FileResponse::Error {
            message: msg.to_string(),
        },
    )
    .await?;
    let _ = send.finish();
    Ok(())
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Normalize client names for the restricted capability boundary. Returns only literal
/// components; no ambient filesystem resolution or path-based authorization.
pub(super) fn restricted_components(requested: &str) -> Result<Vec<String>> {
    if requested.contains('\0') {
        return Err(anyhow!("invalid NUL byte in path rejected"));
    }
    let trimmed = requested.trim();
    // Reject UNC paths (`\\server\share` / `//server/share`) and absolute drive prefixes
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err(anyhow!("UNC path outside file_root rejected"));
    }
    #[cfg(windows)]
    if !trimmed.is_empty() && requested.ends_with(' ') {
        return Err(anyhow!("Windows trailing dot or space path rejected"));
    }
    if has_windows_drive_prefix(trimmed) {
        return Err(anyhow!("absolute drive/UNC prefix outside file_root rejected"));
    }
    // Reject URL-encoded traversal attempts (`%2e%2e`, `%2f`, `%5c`)
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return Err(anyhow!("encoded path traversal rejected"));
    }
    let mut parts = Vec::new();
    for seg in trimmed.split(['\\', '/']) {
        match seg {
            "" | "." => {}
            ".." => {
                return Err(anyhow!("path traversal outside file_root rejected"));
            }
            s => {
                if has_windows_drive_prefix(s) {
                    return Err(anyhow!("absolute drive/UNC prefix outside file_root rejected"));
                }
                if s.contains(':') {
                    return Err(anyhow!("NTFS ADS or colon in path segment rejected: {s}"));
                }
                #[cfg(windows)]
                if s.ends_with('.') || s.ends_with(' ') {
                    return Err(anyhow!("Windows trailing dot or space segment rejected: {s}"));
                }
                if is_windows_reserved_name(s) {
                    return Err(anyhow!("Windows reserved device filename rejected: {s}"));
                }
                parts.push(s.to_owned());
            }
        }
    }
    for comp in Path::new(trimmed).components() {
        if matches!(comp, Component::Prefix(_)) {
            return Err(anyhow!("absolute drive/UNC prefix outside file_root rejected"));
        }
    }
    Ok(parts)
}

/// Resolves `requested` path, enforcing strict `root` containment when `file_root` is configured.
/// Hardened against `../`, `..\`, UNC (`\\host\share`), absolute paths, reserved Windows device names,
/// NUL bytes, and symlink/junction escapes (`FILE-05`, `FILE-06`, `VIEW-03`).
/// Supports friendly mobile shortcuts (`""`, `"DESKTOP"`, `"DOWNLOADS"`, `"DOCUMENTS"`, `"~"`).
pub fn resolve_host_path(requested: &str, file_root: Option<&Path>) -> Result<PathBuf> {
    if requested.contains('\0') {
        return Err(anyhow!("invalid NUL byte in path rejected"));
    }
    let trimmed = requested.trim();
    if let Some(root) = file_root {
        let mut rel = PathBuf::new();
        for part in restricted_components(requested)? {
            rel.push(part);
        }
        let candidate = root.join(&rel);
        // Fail closed on root canonicalization and walk ancestors via `symlink_metadata` so
        // dangling symlinks and Windows NTFS junctions/reparse points can never bypass containment.
        let canon_root = std::fs::canonicalize(root)
            .map_err(|e| anyhow!("file_root canonicalize failed: {e}"))?;
        let mut probe = candidate.as_path();
        let mut verified_ancestor = false;
        loop {
            match std::fs::symlink_metadata(probe) {
                Ok(meta) => {
                    let is_reparse = meta.file_type().is_symlink() || {
                        #[cfg(windows)]
                        {
                            use std::os::windows::fs::MetadataExt;
                            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                            (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                        }
                        #[cfg(not(windows))]
                        {
                            false
                        }
                    };
                    let canon_probe = std::fs::canonicalize(probe).map_err(|e| {
                        if is_reparse {
                            anyhow!("dangling symlink/junction outside file_root rejected: {e}")
                        } else {
                            anyhow!("path canonicalize failed: {e}")
                        }
                    })?;
                    if !canon_probe.starts_with(&canon_root) {
                        return Err(anyhow!("symlink/junction escape outside file_root rejected"));
                    }
                    verified_ancestor = true;
                    break;
                }
                Err(_) => match probe.parent() {
                    Some(p) if !p.as_os_str().is_empty() => probe = p,
                    _ => break,
                },
            }
        }
        if !verified_ancestor {
            return Err(anyhow!("unable to verify path containment within file_root"));
        }
        return Ok(candidate);
    }

    let resolve_alias_with_subpath = |base: PathBuf, sub: &str| -> Result<PathBuf> {
        if sub.starts_with('/') || sub.starts_with('\\') || has_windows_drive_prefix(sub) {
            return Err(anyhow!("absolute component inside shortcut alias rejected"));
        }
        let mut safe_rel = PathBuf::new();
        for seg in sub.split(['\\', '/']) {
            match seg {
                "" | "." => {}
                ".." => {
                    if !safe_rel.pop() {
                        return Err(anyhow!("shortcut alias path traversal rejected"));
                    }
                }
                s => {
                    if has_windows_drive_prefix(s) {
                        return Err(anyhow!("absolute component inside shortcut alias rejected"));
                    }
                    safe_rel.push(s);
                }
            }
        }
        Ok(if safe_rel.as_os_str().is_empty() {
            base
        } else {
            base.join(safe_rel)
        })
    };

    if let Some(split_idx) = trimmed.find(['\\', '/']) {
        let alias = trimmed[..split_idx].to_ascii_uppercase();
        let rest = &trimmed[split_idx + 1..];
        let base_opt = match alias.as_str() {
            "DESKTOP" => Some(resolve_active_user_known_folder(KnownFolderKind::Desktop)),
            "DOWNLOADS" => Some(resolve_active_user_known_folder(KnownFolderKind::Downloads)),
            "DOCUMENTS" => Some(resolve_active_user_known_folder(KnownFolderKind::Documents)),
            "~" | "HOME" => Some(resolve_active_user_known_folder(KnownFolderKind::Home)),
            _ => None,
        };
        if let Some(base) = base_opt {
            return resolve_alias_with_subpath(base, rest);
        }
    }

    let upper = trimmed.to_ascii_uppercase();

    match upper.as_str() {
        "" | "DESKTOP" => Ok(resolve_active_user_known_folder(KnownFolderKind::Desktop)),
        "DOWNLOADS" => Ok(resolve_active_user_known_folder(KnownFolderKind::Downloads)),
        "DOCUMENTS" => Ok(resolve_active_user_known_folder(KnownFolderKind::Documents)),
        "~" | "HOME" => Ok(resolve_active_user_known_folder(KnownFolderKind::Home)),
        _ => {
            if trimmed.len() == 2 && has_windows_drive_prefix(trimmed) {
                return Ok(PathBuf::from(format!("{trimmed}\\")));
            }
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                Ok(p)
            } else {
                // Relative filenames (e.g. mobile uploads when no remote folder was selected)
                // land safely in configured QLINK_DOWNLOAD_DIR or active user's Downloads/Qlink!
                let base = std::env::var_os("QLINK_DOWNLOAD_DIR")
                    .map(PathBuf::from)
                    .filter(|d| !d.as_os_str().is_empty())
                    .unwrap_or_else(|| {
                        resolve_active_user_known_folder(KnownFolderKind::Downloads).join("Qlink")
                    });
                let _ = std::fs::create_dir_all(&base);
                let mut safe_rel = PathBuf::new();
                if trimmed.contains('\0') || has_windows_drive_prefix(trimmed) {
                    return Err(anyhow!("relative upload drive prefix or NUL rejected"));
                }
                for seg in trimmed.split(['\\', '/']) {
                    match seg {
                        "" | "." => {}
                        ".." => {
                            if !safe_rel.pop() {
                                return Err(anyhow!("relative upload path traversal rejected"));
                            }
                        }
                        s => {
                            if has_windows_drive_prefix(s) {
                                return Err(anyhow!("relative upload drive prefix rejected"));
                            }
                            safe_rel.push(s);
                        }
                    }
                }
                if safe_rel.as_os_str().is_empty() {
                    return Err(anyhow!("empty relative target path"));
                }
                Ok(base.join(safe_rel))
            }
        }
    }
}

/// Formats the directory path returned in `DirList.path` / `DirPage.path`.
/// When `file_root` is active (sandboxed mobile/restricted host), strips the physical root prefix
/// and normalizes to a virtual POSIX-style path (`"/"`, `"/DCIM"`, `"/DCIM/Camera"`), preventing
/// physical path disclosure and double-prefix concatenation on subsequent client navigation.
pub fn format_listed_path(target: &Path, file_root: Option<&Path>) -> String {
    let Some(root) = file_root else {
        return target.to_string_lossy().into_owned();
    };
    let rel = if let (Ok(canon_root), Ok(canon_target)) =
        (std::fs::canonicalize(root), std::fs::canonicalize(target))
    {
        canon_target
            .strip_prefix(&canon_root)
            .map(PathBuf::from)
            .ok()
    } else {
        None
    }
    .or_else(|| target.strip_prefix(root).map(PathBuf::from).ok());

    match rel {
        Some(rel_path) => {
            let mut parts: Vec<String> = Vec::new();
            for comp in rel_path.components() {
                if let Component::Normal(seg) = comp {
                    let s = seg.to_string_lossy();
                    if !s.is_empty() {
                        parts.push(s.into_owned());
                    }
                }
            }
            if parts.is_empty() {
                "/".to_string()
            } else {
                format!("/{}", parts.join("/"))
            }
        }
        None => "/".to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KnownFolderKind {
    Home,
    Desktop,
    Downloads,
    Documents,
}

fn is_system_profile_path(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    lower.contains("systemprofile")
        || lower.contains("localservice")
        || lower.contains("networkservice")
}

/// Selects the most recently modified real user profile directory under `users_root`
/// (excluding built-in/system accounts) for pre-login `LOCAL SYSTEM` fallback.
pub(crate) fn pick_most_recent_user_profile(users_root: &Path) -> Option<PathBuf> {
    let rd = std::fs::read_dir(users_root).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "public"
                | "default"
                | "default user"
                | "all users"
                | "systemprofile"
                | "wdagutilityaccount"
                | "defaultapppool"
        ) {
            continue;
        }
        let mtime = std::fs::metadata(path.join("NTUSER.DAT"))
            .or_else(|_| entry.metadata())
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        if best.as_ref().map_or(true, |(best_t, _)| mtime > *best_t) {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, p)| p)
}

fn known_folder_fallback_under_profile(profile: &Path, kind: KnownFolderKind) -> PathBuf {
    let sub = match kind {
        KnownFolderKind::Home => return profile.to_path_buf(),
        KnownFolderKind::Desktop => "Desktop",
        KnownFolderKind::Downloads => "Downloads",
        KnownFolderKind::Documents => "Documents",
    };
    let direct = profile.join(sub);
    if direct.exists() {
        return direct;
    }
    let onedrive = profile.join("OneDrive").join(sub);
    if onedrive.exists() {
        return onedrive;
    }
    profile.to_path_buf()
}

#[cfg(windows)]
mod win_native {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
    use windows::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        GetDriveTypeW, GetFileAttributesW, GetLogicalDrives, FILE_ATTRIBUTE_DIRECTORY,
        FIND_FIRST_EX_LARGE_FETCH, INVALID_FILE_ATTRIBUTES, WIN32_FIND_DATAW,
    };

    const FOLDERID_PROFILE: GUID = GUID::from_u128(0x5e6c858f_0e22_4760_9afe_ea3317b67173);
    const FOLDERID_DESKTOP: GUID = GUID::from_u128(0xb4bfcc3a_db2c_424c_b029_7fe99a87c641);
    const FOLDERID_DOWNLOADS: GUID = GUID::from_u128(0x374de290_123f_4565_9164_39c4925e467b);
    const FOLDERID_DOCUMENTS: GUID = GUID::from_u128(0xfdd39ad0_238f_46af_adb4_6c85480369c7);

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_RAMDISK: u32 = 6;
    const SEM_FAILCRITICALERRORS: u32 = 0x0001;

    #[link(name = "kernel32")]
    extern "system" {
        fn WTSGetActiveConsoleSessionId() -> u32;
        fn SetThreadErrorMode(dw_new_mode: u32, lp_old_mode: *mut u32) -> BOOL;
    }
    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSQueryUserToken(session_id: u32, ph_token: *mut HANDLE) -> BOOL;
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const GUID,
            dw_flags: u32,
            h_token: HANDLE,
            ppsz_path: *mut *mut u16,
        ) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(pv: *const c_void);
    }

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct ThreadErrorModeGuard {
        prev: u32,
        active: bool,
    }
    impl ThreadErrorModeGuard {
        fn suppress_critical_errors() -> Self {
            let mut prev = 0u32;
            let ok = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut prev).as_bool() };
            Self { prev, active: ok }
        }
    }
    impl Drop for ThreadErrorModeGuard {
        fn drop(&mut self) {
            if self.active {
                let mut ignored = 0u32;
                unsafe {
                    let _ = SetThreadErrorMode(self.prev, &mut ignored);
                }
            }
        }
    }

    struct FindHandleGuard(HANDLE);
    impl Drop for FindHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = FindClose(self.0);
                }
            }
        }
    }

    fn active_console_user_token() -> Option<OwnedHandle> {
        let sid = unsafe { WTSGetActiveConsoleSessionId() };
        if sid == 0xFFFF_FFFF {
            return None;
        }
        let mut tok = HANDLE(std::ptr::null_mut());
        let ok = unsafe { WTSQueryUserToken(sid, &mut tok).as_bool() };
        if ok && !tok.is_invalid() {
            Some(OwnedHandle(tok))
        } else {
            None
        }
    }

    /// RAII guard that impersonates the active interactive console user on the current OS thread
    /// and unconditionally calls `RevertToSelf()` + `CloseHandle` on `Drop`.
    /// Must ONLY be used in synchronous / `spawn_blocking` scopes (never across `.await`).
    pub(super) struct ConsoleUserImpersonationGuard {
        _token: OwnedHandle,
    }

    impl ConsoleUserImpersonationGuard {
        pub(super) fn try_enter() -> Option<Self> {
            let token = active_console_user_token()?;
            if unsafe { ImpersonateLoggedOnUser(token.0).is_ok() } {
                Some(Self { _token: token })
            } else {
                None
            }
        }
    }

    impl Drop for ConsoleUserImpersonationGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RevertToSelf();
            }
        }
    }

    pub(super) fn console_session_id() -> u32 {
        unsafe { WTSGetActiveConsoleSessionId() }
    }

    /// Retain the same user token for a restricted mapped root. Unlike a fresh
    /// request-time impersonation lookup, later operations cannot bind to another user.
    pub(super) fn persistent_console_token() -> Option<(u32, std::os::windows::io::OwnedHandle)> {
        use std::os::windows::io::FromRawHandle;
        let sid = console_session_id();
        let token = active_console_user_token()?;
        if sid != console_session_id() { return None; }
        let token = std::mem::ManuallyDrop::new(token);
        Some((sid, unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(token.0.0) }))
    }

    pub(super) fn is_unmapped_in_current_context(path: &Path) -> bool {
        let s = path.to_string_lossy();
        let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let idx = (bytes[0].to_ascii_uppercase() - b'A') as u32;
            if idx < 26 {
                let mask = unsafe { GetLogicalDrives() };
                return (mask & (1u32 << idx)) == 0;
            }
        }
        false
    }

    pub(super) fn is_not_found_or_path_err(err: &std::io::Error) -> bool {
        err.kind() == std::io::ErrorKind::NotFound
            || matches!(err.raw_os_error(), Some(2 | 3 | 15 | 21 | 53 | 67))
    }

    /// Executes a synchronous filesystem operation on `path`.
    /// Under `LOCAL SYSTEM`, if `path` targets a user-mapped drive (absent from SYSTEM's drive mask)
    /// or fails with `NotFound`/`ERROR_PATH_NOT_FOUND`, retries inside a thread-scoped
    /// `ConsoleUserImpersonationGuard` so mapped network drives (e.g. `Z:\`) open & read/write cleanly.
    pub(super) fn run_with_user_drive_impersonation<T, F>(path: &Path, mut op: F) -> std::io::Result<T>
    where
        F: FnMut() -> std::io::Result<T>,
    {
        if is_unmapped_in_current_context(path) {
            if let Some(_guard) = ConsoleUserImpersonationGuard::try_enter() {
                return op();
            }
        }
        match op() {
            Ok(v) => Ok(v),
            Err(e) if is_not_found_or_path_err(&e) => {
                if let Some(_guard) = ConsoleUserImpersonationGuard::try_enter() {
                    op()
                } else {
                    Err(e)
                }
            }
            Err(e) => Err(e),
        }
    }

    fn query_known_folder_with_token(kind: KnownFolderKind, token: HANDLE) -> Option<PathBuf> {
        let guid = match kind {
            KnownFolderKind::Home => FOLDERID_PROFILE,
            KnownFolderKind::Desktop => FOLDERID_DESKTOP,
            KnownFolderKind::Downloads => FOLDERID_DOWNLOADS,
            KnownFolderKind::Documents => FOLDERID_DOCUMENTS,
        };
        let mut raw_ptr: *mut u16 = std::ptr::null_mut();
        let hr = unsafe { SHGetKnownFolderPath(&guid, 0, token, &mut raw_ptr) };
        if hr != 0 || raw_ptr.is_null() {
            if !raw_ptr.is_null() {
                unsafe { CoTaskMemFree(raw_ptr as *const c_void) };
            }
            return None;
        }
        let mut len = 0usize;
        unsafe {
            while *raw_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(raw_ptr, len);
            let s = String::from_utf16_lossy(slice);
            CoTaskMemFree(raw_ptr as *const c_void);
            if s.is_empty() {
                None
            } else {
                Some(PathBuf::from(s))
            }
        }
    }

    pub(super) fn resolve_known_folder(kind: KnownFolderKind) -> Option<PathBuf> {
        // 1. Running as LOCAL SYSTEM (or service): query the active interactive console user's Known Folder!
        if let Some(tok) = active_console_user_token() {
            if let Some(p) = query_known_folder_with_token(kind, tok.0) {
                if !is_system_profile_path(&p) {
                    return Some(p);
                }
            }
        }
        // 2. Normal interactive user process: query current token (handles OneDrive & redirected folders).
        let env_profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let running_as_system = env_profile
            .as_ref()
            .map_or(true, |p| is_system_profile_path(p));
        if !running_as_system {
            if let Some(p) = query_known_folder_with_token(kind, HANDLE(std::ptr::null_mut())) {
                if !is_system_profile_path(&p) {
                    return Some(p);
                }
            }
            if let Some(prof) = env_profile {
                return Some(known_folder_fallback_under_profile(&prof, kind));
            }
        }
        // 3. Pre-login / SYSTEM without active user token: pick most recently active real user profile.
        let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        let users_root = PathBuf::from(format!("{}\\Users", sys_drive.trim_end_matches('\\')));
        if let Some(prof) = pick_most_recent_user_profile(&users_root) {
            return Some(known_folder_fallback_under_profile(&prof, kind));
        }
        None
    }

    fn collect_drives_from_mask(mask: u32, seen: &mut [bool; 26], out: &mut Vec<DirEntryInfo>) {
        for i in 0..26u32 {
            if (mask & (1u32 << i)) == 0 || seen[i as usize] {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
            let dtype = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
            let include = match dtype {
                DRIVE_FIXED | DRIVE_REMOTE | DRIVE_RAMDISK => true,
                DRIVE_REMOVABLE => {
                    // Skip legacy floppy letters A:/B:; probe C..Z non-blockingly under SEM_FAILCRITICALERRORS.
                    i >= 2
                        && unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) != INVALID_FILE_ATTRIBUTES }
                }
                _ => false, // Skip DRIVE_CDROM, DRIVE_UNKNOWN, DRIVE_NO_ROOT_DIR
            };
            if include {
                seen[i as usize] = true;
                out.push(DirEntryInfo {
                    name: root,
                    is_dir: true,
                    size: 0,
                    modified_unix_s: 0,
                });
            }
        }
    }

    pub(super) fn list_drives() -> Vec<DirEntryInfo> {
        let _err_guard = ThreadErrorModeGuard::suppress_critical_errors();
        let mut seen = [false; 26];
        let mut entries = Vec::new();
        let local_mask = unsafe { GetLogicalDrives() };
        collect_drives_from_mask(local_mask, &mut seen, &mut entries);

        // Under LOCAL SYSTEM, mapped network drives live in the active user's DOS device map.
        if let Some(_imp) = ConsoleUserImpersonationGuard::try_enter() {
            let user_mask = unsafe { GetLogicalDrives() };
            collect_drives_from_mask(user_mask, &mut seen, &mut entries);
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
    }

    fn filetime_to_unix_seconds(hi: u32, lo: u32) -> u64 {
        const WINDOWS_TICK: u64 = 10_000_000;
        const SEC_TO_UNIX_EPOCH: u64 = 11_644_473_600;
        let ticks = ((hi as u64) << 32) | (lo as u64);
        (ticks / WINDOWS_TICK).saturating_sub(SEC_TO_UNIX_EPOCH)
    }

    pub(super) fn enumerate_dir(dir: &Path) -> Result<EnumeratedDir, (String, &'static str)> {
        let _err_guard = ThreadErrorModeGuard::suppress_critical_errors();
        if is_unmapped_in_current_context(dir) {
            if let Some(_imp) = ConsoleUserImpersonationGuard::try_enter() {
                return enumerate_dir_inner(dir);
            }
        }
        match enumerate_dir_inner(dir) {
            Ok(res) => Ok(res),
            Err(err) if err.1 == "not_found" => {
                if let Some(_imp) = ConsoleUserImpersonationGuard::try_enter() {
                    enumerate_dir_inner(dir)
                } else {
                    Err(err)
                }
            }
            Err(err) => Err(err),
        }
    }

    fn enumerate_dir_inner(dir: &Path) -> Result<EnumeratedDir, (String, &'static str)> {
        let ext = to_win_extended_path(dir);
        let dir_wide: Vec<u16> = ext.as_os_str().encode_wide().chain(Some(0)).collect();
        let attrs = unsafe { GetFileAttributesW(PCWSTR(dir_wide.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            let err = std::io::Error::last_os_error();
            let kind = classify_io_error(&err);
            return Err((format!("read_dir failed: {err}"), kind));
        }
        if (attrs & FILE_ATTRIBUTE_DIRECTORY.0) == 0 {
            return Err((
                "read_dir failed: path is not a directory".to_string(),
                "io_error",
            ));
        }

        let mut pattern = ext.as_os_str().to_os_string();
        let s = pattern.to_string_lossy();
        if !s.ends_with('\\') {
            pattern.push("\\");
        }
        pattern.push("*");
        let pattern_wide: Vec<u16> = pattern.encode_wide().chain(Some(0)).collect();

        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = match unsafe {
            FindFirstFileExW(
                PCWSTR(pattern_wide.as_ptr()),
                FindExInfoBasic,
                &mut data as *mut WIN32_FIND_DATAW as *mut c_void,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        } {
            Ok(h) => h,
            Err(_) => {
                let err = std::io::Error::last_os_error();
                let raw = err.raw_os_error().unwrap_or(0);
                // ERROR_FILE_NOT_FOUND (2) or ERROR_NO_MORE_FILES (18) on an existing directory = genuinely empty.
                if raw == 2 || raw == 18 {
                    return Ok(EnumeratedDir {
                        entries: Vec::new(),
                        skipped_count: 0,
                    });
                }
                let kind = classify_io_error(&err);
                return Err((format!("read_dir failed: {err}"), kind));
            }
        };
        let _guard = FindHandleGuard(handle);

        let mut entries = Vec::new();
        let mut skipped_count: u32 = 0;

        loop {
            let name_len = data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(data.cFileName.len());
            let name = String::from_utf16_lossy(&data.cFileName[..name_len]);
            if name.is_empty() {
                skipped_count = skipped_count.saturating_add(1);
            } else if name != "." && name != ".." {
                let is_dir = (data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let size = if is_dir {
                    0
                } else {
                    ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64)
                };
                let modified_unix_s = filetime_to_unix_seconds(
                    data.ftLastWriteTime.dwHighDateTime,
                    data.ftLastWriteTime.dwLowDateTime,
                );
                entries.push(DirEntryInfo {
                    name,
                    is_dir,
                    size,
                    modified_unix_s,
                });
            }

            if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
                let err = std::io::Error::last_os_error();
                let raw = err.raw_os_error().unwrap_or(0);
                if raw != 18 {
                    // Non-EOF enumeration error: count as skipped rather than discarding all valid entries.
                    skipped_count = skipped_count.saturating_add(1);
                }
                break;
            }
        }

        sort_dir_entries(&mut entries);
        Ok(EnumeratedDir {
            entries,
            skipped_count,
        })
    }
}

fn resolve_active_user_known_folder(kind: KnownFolderKind) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = win_native::resolve_known_folder(kind) {
            return p;
        }
    }
    let user_home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    known_folder_fallback_under_profile(&user_home, kind)
}

/// Formats a Windows path with the extended-length prefix (`\\?\` or `\\?\UNC\`) so
/// directories and files deeper than 260 characters (`MAX_PATH`) work cleanly.
/// Only prefixes valid absolute drive paths (`X:\...`, normalizing bare `X:` -> `\\?\X:\`) and
/// valid UNC paths (`\\server\share...`), lexically folding all `.` and `..` components BEFORE
/// prepending `\\?\` (since Win32 disables path normalization for `\\?\` paths).
/// Drive-relative paths (e.g. `C:foo`) and relative paths are returned unchanged.
pub fn format_win_extended_path(raw: &str) -> String {
    if raw.starts_with(r"\\?\") || raw.starts_with(r"\\.\") {
        return raw.to_string();
    }
    if let Some(unc) = raw.strip_prefix(r"\\").or_else(|| raw.strip_prefix("//")) {
        let mut iter = unc.split(['\\', '/']).filter(|s| !s.is_empty());
        let Some(server) = iter.next() else {
            return raw.to_string();
        };
        let Some(share) = iter.next() else {
            return raw.to_string();
        };
        if matches!(server, "." | "..") || matches!(share, "." | "..") {
            return raw.to_string();
        }
        let mut stack: Vec<&str> = Vec::new();
        for seg in iter {
            match seg {
                "" | "." => {}
                ".." => {
                    stack.pop();
                }
                s => stack.push(s),
            }
        }
        return if stack.is_empty() {
            format!(r"\\?\UNC\{server}\{share}")
        } else {
            format!(r"\\?\UNC\{server}\{share}\{}", stack.join("\\"))
        };
    }
    if has_windows_drive_prefix(raw) {
        let drive = &raw[..2];
        let rest = &raw[2..];
        if rest.is_empty() {
            return format!(r"\\?\{drive}\");
        }
        // Reject drive-relative paths like `C:foo` — prepending `\\?\` would corrupt Win32 semantics.
        if !rest.starts_with('\\') && !rest.starts_with('/') {
            return raw.to_string();
        }
        let mut stack: Vec<&str> = Vec::new();
        for seg in rest.split(['\\', '/']) {
            match seg {
                "" | "." => {}
                ".." => {
                    stack.pop();
                }
                s => stack.push(s),
            }
        }
        return if stack.is_empty() {
            format!(r"\\?\{drive}\")
        } else {
            format!(r"\\?\{drive}\{}", stack.join("\\"))
        };
    }
    raw.to_string()
}

/// Converts a path to its Windows extended-length (`\\?\`) representation when applicable.
pub fn to_win_extended_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if raw.starts_with(r"\\?\") || raw.starts_with(r"\\.\") {
            return path.to_path_buf();
        }
        if raw.starts_with(r"\\") || raw.starts_with("//") || has_windows_drive_prefix(&raw) {
            return PathBuf::from(format_win_extended_path(&raw));
        }
        if let Ok(abs) = std::env::current_dir().map(|cwd| cwd.join(path)) {
            let abs_str = abs.to_string_lossy();
            return PathBuf::from(format_win_extended_path(&abs_str));
        }
        path.to_path_buf()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[derive(Debug, Clone)]
pub struct EnumeratedDir {
    pub entries: Vec<DirEntryInfo>,
    pub skipped_count: u32,
}

pub fn classify_io_error(err: &std::io::Error) -> &'static str {
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => return "permission_denied",
        std::io::ErrorKind::NotFound => return "not_found",
        std::io::ErrorKind::TimedOut => return "timeout",
        _ => {}
    }
    #[cfg(windows)]
    {
        match err.raw_os_error() {
            Some(5 | 1314) => return "permission_denied",
            Some(2 | 3 | 15 | 21) => return "not_found",
            Some(1460) => return "timeout",
            _ => {}
        }
    }
    "io_error"
}

fn sort_dir_entries(entries: &mut [DirEntryInfo]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

pub fn enumerate_dir_sync(dir: &Path) -> Result<EnumeratedDir, (String, &'static str)> {
    #[cfg(windows)]
    {
        win_native::enumerate_dir(dir)
    }
    #[cfg(not(windows))]
    {
        let rd = std::fs::read_dir(dir)
            .map_err(|e| (format!("read_dir failed: {e}"), classify_io_error(&e)))?;
        let mut entries = Vec::new();
        let mut skipped_count: u32 = 0;
        for item in rd {
            let Ok(entry) = item else {
                skipped_count = skipped_count.saturating_add(1);
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Ok(meta) = entry.metadata() {
                let is_dir = meta.is_dir();
                entries.push(DirEntryInfo {
                    name,
                    is_dir,
                    size: if is_dir { 0 } else { meta.len() },
                    modified_unix_s: modified_unix_seconds(&meta),
                });
            } else if let Ok(ft) = entry.file_type() {
                entries.push(DirEntryInfo {
                    name,
                    is_dir: ft.is_dir(),
                    size: 0,
                    modified_unix_s: 0,
                });
            } else {
                skipped_count = skipped_count.saturating_add(1);
            }
        }
        sort_dir_entries(&mut entries);
        Ok(EnumeratedDir {
            entries,
            skipped_count,
        })
    }
}

async fn enumerate_dir_async(dir: PathBuf) -> Result<EnumeratedDir, (String, &'static str)> {
    tokio::task::spawn_blocking(move || enumerate_dir_sync(&dir))
        .await
        .map_err(|e| (format!("read_dir worker failed: {e}"), "io_error"))?
}

pub fn paginate_dir_entries(
    path: String,
    all_entries: Vec<DirEntryInfo>,
    skipped_count: u32,
    cursor: u32,
    limit: u32,
    query: &str,
) -> DirListingPage {
    let eff_limit = if limit == 0 {
        DEFAULT_DIR_PAGE_LIMIT
    } else {
        limit.clamp(1, MAX_DIR_PAGE_LIMIT)
    } as usize;
    let q = query.trim().to_ascii_lowercase();
    let filtered: Vec<DirEntryInfo> = if q.is_empty() {
        all_entries
    } else {
        all_entries
            .into_iter()
            .filter(|e| e.name.to_ascii_lowercase().contains(&q))
            .collect()
    };
    let total_count = filtered.len() as u32;
    let start = (cursor as usize).min(filtered.len());
    let end = (start + eff_limit).min(filtered.len());
    let has_more = end < filtered.len();
    let entries = filtered[start..end].to_vec();
    DirListingPage {
        path,
        entries,
        total_count,
        next_cursor: end as u32,
        has_more,
        skipped_count,
        error_kind: String::new(),
    }
}

fn list_windows_drives() -> Vec<DirEntryInfo> {
    #[cfg(windows)]
    {
        win_native::list_drives()
    }
    #[cfg(not(windows))]
    {
        vec![DirEntryInfo {
            name: "/".to_string(),
            is_dir: true,
            size: 0,
            modified_unix_s: 0,
        }]
    }
}

fn modified_unix_seconds(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn stat_host_file(path: PathBuf) -> std::io::Result<std::fs::Metadata> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || {
            win_native::run_with_user_drive_impersonation(&path, || std::fs::metadata(&path))
        })
        .await
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?
    }
    #[cfg(not(windows))]
    {
        fs::metadata(&path).await
    }
}

async fn open_host_file_read(path: PathBuf) -> std::io::Result<fs::File> {
    #[cfg(windows)]
    {
        let std_file = tokio::task::spawn_blocking(move || {
            win_native::run_with_user_drive_impersonation(&path, || std::fs::File::open(&path))
        })
        .await
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))??;
        Ok(fs::File::from_std(std_file))
    }
    #[cfg(not(windows))]
    {
        fs::File::open(&path).await
    }
}

async fn open_host_file_write(path: PathBuf, truncate: bool) -> std::io::Result<fs::File> {
    #[cfg(windows)]
    {
        let std_file = tokio::task::spawn_blocking(move || {
            win_native::run_with_user_drive_impersonation(&path, || {
                let mut opts = std::fs::OpenOptions::new();
                opts.create(true).write(true).read(true);
                if truncate {
                    opts.truncate(true);
                }
                opts.open(&path)
            })
        })
        .await
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))??;
        Ok(fs::File::from_std(std_file))
    }
    #[cfg(not(windows))]
    {
        let mut opts = OpenOptions::new();
        opts.create(true).write(true).read(true);
        if truncate {
            opts.truncate(true);
        }
        opts.open(&path).await
    }
}

async fn prepare_host_upload_parent(parent: PathBuf, data_bytes: u64) -> Result<()> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || -> Result<()> {
            if !parent.as_os_str().is_empty() {
                let _ = win_native::run_with_user_drive_impersonation(&parent, || {
                    std::fs::create_dir_all(&parent)
                });
            }
            preflight_disk_space(&parent, data_bytes)
        })
        .await
        .map_err(|e| anyhow!("upload preflight worker failed: {e}"))?
    }
    #[cfg(not(windows))]
    {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(&parent).await;
        }
        preflight_disk_space(&parent, data_bytes)
    }
}

async fn remove_host_file_quiet(path: PathBuf) {
    #[cfg(windows)]
    {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = win_native::run_with_user_drive_impersonation(&path, || {
                std::fs::remove_file(&path)
            });
        })
        .await;
    }
    #[cfg(not(windows))]
    {
        let _ = fs::remove_file(&path).await;
    }
}

async fn hash_file_prefix(path: &Path, max_bytes: u64) -> Result<String> {
    let mut f = open_host_file_read(path.to_path_buf()).await?;
    let mut hasher = blake3::Hasher::new();
    let mut remaining = max_bytes;
    let mut buf = vec![0u8; CHUNK_SIZE];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = f.read(&mut buf[..want]).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// A restricted list must enumerate the selected directory handle. An ambient path
/// resolver is retained only for the existing explicitly unrestricted mode.
async fn list_host_bound(path: String, scope: Option<&FileRootBinding>)
    -> std::result::Result<(String, EnumeratedDir), (String, &'static str)> {
    if let Some(scope) = scope {
        let scope = scope.clone();
        return tokio::task::spawn_blocking(move || {
            scope.list(&path).map_err(|e| (format!("restricted directory unavailable: {e}"), classify_io_error(&e)))
        }).await.map_err(|_| ("restricted directory worker failed".into(), "io_error"))?;
    }
    let target = resolve_host_path(&path, None).map_err(|e| (e.to_string(), "permission_denied"))?;
    let display = format_listed_path(&target, None);
    let listed = enumerate_dir_async(target).await?;
    Ok((display, listed))
}

fn file_cap(perms: Option<&crate::SessionToolPermissions>, cap: u32, why: &'static str) -> bool {
    perms.is_none_or(|p| p.check_cap(cap, None, why))
}

async fn hash_open_prefix(file: &mut fs::File, max_bytes: u64, perms: Option<&crate::SessionToolPermissions>) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    let mut remaining = max_bytes;
    let mut buf = vec![0u8; CHUNK_SIZE];
    while remaining > 0 {
        if !file_cap(perms, qlink_proto::capability::CAP_FILE_DOWNLOAD, "file_hash_revoked") {
            return Err(anyhow!("file download capability revoked"));
        }
        let want = usize::try_from(remaining).unwrap_or(usize::MAX).min(buf.len());
        let n = file.read(&mut buf[..want]).await?;
        if !file_cap(perms, qlink_proto::capability::CAP_FILE_DOWNLOAD, "file_hash_revoked") {
            return Err(anyhow!("file download capability revoked"));
        }
        if n == 0 { break; }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Host-side handler for one `STREAM_FILE_TRANSFER` (`0x03`) QUIC Bi-Stream.
pub async fn handle_host_stream(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    file_root: Option<&Path>,
) -> Result<()> {
    handle_host_stream_with_perms(send, recv, file_root, None).await
}

/// Host-side handler enforcing dynamic Controller vs read-only Viewer permissions (`INP-16`, `VIEW-03`, `VIEW-06`).
pub async fn handle_host_stream_with_perms(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    file_root: Option<&Path>,
    perms: Option<&crate::SessionToolPermissions>,
) -> Result<()> {
    handle_host_stream_with_perms_paced(send, recv, file_root, perms, None).await
}

/// Host-side handler with optional M3 `LinkCoordinator` pacing so bulk downloads never starve video/input.
pub async fn handle_host_stream_with_perms_paced(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    file_root: Option<&Path>,
    perms: Option<&crate::SessionToolPermissions>,
    bulk_pacer: Option<&crate::BulkPaceFn>,
) -> Result<()> {
    // Compatibility entry for callers providing a trusted configuration path directly.
    // The daemon dispatcher uses its persistent authorization-time binding instead.
    let scope = file_root.map(|root| FileRootBinding::bind(root.to_path_buf()));
    handle_host_stream_impl(send, recv, scope.as_ref(), perms, None, bulk_pacer).await
}

pub(crate) async fn handle_host_stream_with_scope_paced(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    scope: Option<&FileRootBinding>,
    perms: Option<std::sync::Arc<crate::SessionToolPermissions>>,
    bulk_pacer: Option<&crate::BulkPaceFn>,
) -> Result<()> {
    handle_host_stream_impl(send, recv, scope, perms.as_deref(), perms.clone(), bulk_pacer).await
}

async fn handle_host_stream_impl(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    scope: Option<&FileRootBinding>,
    perms: Option<&crate::SessionToolPermissions>,
    owned_perms: Option<std::sync::Arc<crate::SessionToolPermissions>>,
    bulk_pacer: Option<&crate::BulkPaceFn>,
) -> Result<()> {
    let req: FileRequest = read_json_frame(&mut recv).await?;
    match req {
        FileRequest::ListDir { path } => {
            if let Some(p) = perms {
                if !p.check_cap(
                    qlink_proto::capability::CAP_FILE_DOWNLOAD,
                    None,
                    "file_list_capability_denied",
                ) {
                    return write_error_response(
                        &mut send,
                        "permission denied: FILE_DOWNLOAD capability required",
                    )
                    .await;
                }
            }
            if scope.is_none() && path.trim().eq_ignore_ascii_case("DRIVES") {
                let drives = tokio::task::spawn_blocking(list_windows_drives)
                    .await
                    .unwrap_or_default();
                write_json_frame(
                    &mut send,
                    &FileResponse::DirList {
                        path: "DRIVES".to_string(),
                        entries: drives,
                    },
                )
                .await?;
                let _ = send.finish();
                return Ok(());
            }
            let (display_path, listed) = match list_host_bound(path, scope).await {
                Ok(r) => r,
                Err((msg, _)) => return write_error_response(&mut send, &msg).await,
            };
            if !file_cap(perms, qlink_proto::capability::CAP_FILE_DOWNLOAD, "file_list_revoked") {
                return write_error_response(&mut send, "permission denied: FILE_DOWNLOAD capability revoked").await;
            }
            write_json_frame(
                &mut send,
                &FileResponse::DirList {
                    path: display_path,
                    entries: listed.entries,
                },
            )
            .await?;
            let _ = send.finish();
        }
        FileRequest::ListDirPage {
            path,
            cursor,
            limit,
            query,
        } => {
            if let Some(p) = perms {
                if !p.check_cap(
                    qlink_proto::capability::CAP_FILE_DOWNLOAD,
                    None,
                    "file_list_capability_denied",
                ) {
                    write_json_frame(
                        &mut send,
                        &FileResponse::DirPage {
                            path,
                            entries: Vec::new(),
                            total_count: 0,
                            next_cursor: 0,
                            has_more: false,
                            skipped_count: 0,
                            error_kind: "permission_denied".to_string(),
                        },
                    )
                    .await?;
                    let _ = send.finish();
                    return Ok(());
                }
            }
            if scope.is_none() && path.trim().eq_ignore_ascii_case("DRIVES") {
                let drives = tokio::task::spawn_blocking(list_windows_drives)
                    .await
                    .unwrap_or_default();
                let page = paginate_dir_entries(
                    "DRIVES".to_string(),
                    drives,
                    0,
                    cursor,
                    limit,
                    &query,
                );
                write_json_frame(
                    &mut send,
                    &FileResponse::DirPage {
                        path: page.path,
                        entries: page.entries,
                        total_count: page.total_count,
                        next_cursor: page.next_cursor,
                        has_more: page.has_more,
                        skipped_count: page.skipped_count,
                        error_kind: page.error_kind,
                    },
                )
                .await?;
                let _ = send.finish();
                return Ok(());
            }
            let requested_path = path.clone();
            match list_host_bound(path, scope).await {
                Ok((display_path, listed)) => {
                    let page = if file_cap(perms, qlink_proto::capability::CAP_FILE_DOWNLOAD, "file_list_revoked") {
                        paginate_dir_entries(display_path, listed.entries, listed.skipped_count, cursor, limit, &query)
                    } else {
                        DirListingPage { path:display_path, entries:Vec::new(), total_count:0, next_cursor:0,
                            has_more:false, skipped_count:0, error_kind:"permission_denied".into() }
                    };
                    write_json_frame(&mut send, &FileResponse::DirPage {
                        path:page.path, entries:page.entries, total_count:page.total_count,
                        next_cursor:page.next_cursor, has_more:page.has_more, skipped_count:page.skipped_count, error_kind:page.error_kind,
                    }).await?;
                }
                Err((_msg, kind)) => {
                    write_json_frame(&mut send, &FileResponse::DirPage {
                        path:requested_path, entries:Vec::new(), total_count:0, next_cursor:0,
                        has_more:false, skipped_count:0, error_kind:kind.to_string(),
                    }).await?;
                }
            }
            let _ = send.finish();
        }
        FileRequest::Stat {
            path,
            hash_prefix_bytes,
        } => {
            if let Some(p) = perms {
                if !p.check_cap(
                    qlink_proto::capability::CAP_FILE_DOWNLOAD,
                    None,
                    "file_stat_capability_denied",
                ) {
                    return write_error_response(
                        &mut send,
                        "permission denied: FILE_DOWNLOAD capability required",
                    )
                    .await;
                }
            }
            let response = if let Some(binding) = scope {
                let binding = binding.clone();
                let wants_hash = hash_prefix_bytes > 0;
                let opened = tokio::task::spawn_blocking(move || {
                    if wants_hash {
                        if let Ok(f) = binding.metadata_file(&path, true) { return Ok((f, true)); }
                    }
                    binding.metadata_file(&path, false).map(|f| (f, false))
                }).await.map_err(|_| anyhow!("restricted stat worker failed"))?;
                match opened {
                    Ok((opened, may_hash)) => {
                        let (mut file, _hold) = opened.into_async();
                        let meta = file.metadata().await?;
                        let prefix_blake3_hex = if may_hash && !meta.is_dir() {
                            hash_open_prefix(&mut file, hash_prefix_bytes.min(meta.len()), perms).await.ok()
                        } else { None };
                        FileResponse::StatInfo { exists:true, is_dir:meta.is_dir(), size:if meta.is_dir(){0}else{meta.len()},
                            modified_unix_s:modified_unix_seconds(&meta), prefix_blake3_hex }
                    }
                    Err(e) if e.kind()==std::io::ErrorKind::NotFound => FileResponse::StatInfo {
                        exists:false, is_dir:false, size:0, modified_unix_s:0, prefix_blake3_hex:None,
                    },
                    Err(_) => return write_error_response(&mut send,"restricted stat denied").await,
                }
            } else {
                let target = match resolve_host_path(&path, None) {
                    Ok(p) => to_win_extended_path(&p),
                    Err(e) => return write_error_response(&mut send,&e.to_string()).await,
                };
                match stat_host_file(target.clone()).await {
                    Ok(meta) => {
                        let prefix_blake3_hex = if !meta.is_dir() && hash_prefix_bytes > 0 {
                            match open_host_file_read(target).await {
                                Ok(mut file) => hash_open_prefix(&mut file,hash_prefix_bytes.min(meta.len()),perms).await.ok(),
                                Err(_) => None,
                            }
                        } else { None };
                        FileResponse::StatInfo { exists:true,is_dir:meta.is_dir(),size:if meta.is_dir(){0}else{meta.len()},
                            modified_unix_s:modified_unix_seconds(&meta),prefix_blake3_hex }
                    }
                    Err(_) => FileResponse::StatInfo { exists:false,is_dir:false,size:0,modified_unix_s:0,prefix_blake3_hex:None },
                }
            };
            if !file_cap(perms, qlink_proto::capability::CAP_FILE_DOWNLOAD, "file_stat_revoked") {
                return write_error_response(&mut send,"permission denied: FILE_DOWNLOAD capability revoked").await;
            }
            write_json_frame(&mut send,&response).await?;
            let _ = send.finish();
        }
        FileRequest::Download {
            remote_path,
            offset,
            max_bytes,
        } => {
            if let Some(p) = perms {
                if !p.check_cap(
                    qlink_proto::capability::CAP_FILE_DOWNLOAD,
                    None,
                    "file_download_capability_denied",
                ) {
                    return write_error_response(
                        &mut send,
                        "permission denied: FILE_DOWNLOAD capability required",
                    )
                    .await;
                }
            }
            let (mut file, _hold) = if let Some(binding) = scope {
                let binding = binding.clone();
                match tokio::task::spawn_blocking(move || binding.download(&remote_path))
                    .await.map_err(|_| anyhow!("restricted download worker failed"))? {
                    Ok(opened) => { let (file,hold) = opened.into_async(); (file,Some(hold)) }
                    Err(_) => return write_error_response(&mut send,"restricted download denied").await,
                }
            } else {
                let target = match resolve_host_path(&remote_path, None) {
                    Ok(p) => to_win_extended_path(&p),
                    Err(e) => return write_error_response(&mut send, &e.to_string()).await,
                };
                match open_host_file_read(target).await {
                    Ok(f) => (f,None),
                    Err(e) => return write_error_response(&mut send,&format!("open failed: {e}")).await,
                }
            };
            let meta = file.metadata().await?;
            let total_size = meta.len();
            if offset > total_size {
                return write_error_response(
                    &mut send,
                    &format!("offset {offset} exceeds file size {total_size}"),
                )
                .await;
            }
            file.seek(SeekFrom::Start(offset)).await?;
            let available = total_size - offset;
            let data_bytes = if max_bytes > 0 {
                available.min(max_bytes)
            } else {
                available
            };

            if !file_cap(perms, qlink_proto::capability::CAP_FILE_DOWNLOAD, "file_download_revoked") {
                return write_error_response(&mut send, "permission denied: FILE_DOWNLOAD capability revoked").await;
            }
            write_json_frame(
                &mut send,
                &FileResponse::DownloadStart {
                    total_size,
                    offset,
                    data_bytes,
                },
            )
            .await?;

            let mut hasher = blake3::Hasher::new();
            let mut remaining = data_bytes;
            let slice_size = if bulk_pacer.is_some() { 32 * 1024 } else { CHUNK_SIZE };
            let mut buf = vec![0u8; slice_size];
            while remaining > 0 {
                if let Some(p) = perms {
                    if !p.check_cap(
                        qlink_proto::capability::CAP_FILE_DOWNLOAD,
                        None,
                        "file_download_revoked_mid_stream",
                    ) {
                        let _ = send.reset(quinn::VarInt::from_u32(1));
                        return Err(anyhow!("download aborted: FILE_DOWNLOAD capability revoked"));
                    }
                }
                let want = (remaining as usize).min(buf.len());
                let n = file.read(&mut buf[..want]).await?;
                if n == 0 {
                    // A short source cannot be followed by a success trailer.
                    // The receiver would interpret the trailer as file data.
                    let _ = send.reset(0u32.into());
                    return Err(anyhow!("download source truncated before the agreed length"));
                }
                hasher.update(&buf[..n]);
                if let Some(pacer) = bulk_pacer {
                    let delay = pacer(n);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
                if !file_cap(perms, qlink_proto::capability::CAP_FILE_DOWNLOAD, "file_download_revoked_before_send") {
                    let _ = send.reset(quinn::VarInt::from_u32(1));
                    return Err(anyhow!("download aborted: capability revoked"));
                }
                send.write_all(&buf[..n]).await?;
                remaining -= n as u64;
            }
            if remaining != 0 {
                let _ = send.reset(quinn::VarInt::from_u32(1));
                return Err(anyhow!("download source became shorter than advertised"));
            }
            if !file_cap(perms, qlink_proto::capability::CAP_FILE_DOWNLOAD, "file_download_revoked_before_done") {
                let _ = send.reset(quinn::VarInt::from_u32(1));
                return Err(anyhow!("download aborted: capability revoked"));
            }
            write_json_frame(
                &mut send,
                &FileResponse::DownloadDone {
                    blake3_hex: hasher.finalize().to_hex().to_string(),
                },
            )
            .await?;
            let _ = send.finish();
        }
        FileRequest::Upload {
            remote_path,
            offset,
            data_bytes,
            truncate_if_zero,
        } => {
            if let Some(p) = perms {
                if !p.check_cap(
                    qlink_proto::capability::CAP_FILE_UPLOAD,
                    None,
                    "file_upload_capability_denied",
                ) {
                    return write_error_response(
                        &mut send,
                        "permission denied: FILE_UPLOAD capability required",
                    )
                    .await;
                }
            }
            let use_staging = offset == 0 && truncate_if_zero;
            // Scope guard declared before file: async abort drops the data handle before
            // cleanup of the verified stage object, and never re-resolves a scoped name.
            let mut scoped_upload: Option<ScopedUpload> = None;
            let mut legacy_paths: Option<(PathBuf,PathBuf)> = None;
            let mut file = if let Some(binding) = scope {
                let binding = binding.clone();
                let result = if let Some(owner) = owned_perms.clone() {
                    tokio::task::spawn_blocking(move || binding.upload(&remote_path,use_staging,data_bytes, ||
                        file_cap(Some(owner.as_ref()), qlink_proto::capability::CAP_FILE_UPLOAD, "file_upload_revoked_open_worker")))
                        .await.map_err(|_| anyhow!("restricted upload worker failed"))?
                } else if perms.is_some() {
                    // Compatibility caller supplies only a borrowed live capability gate;
                    // no task can outlive the borrow or mutate after an asynchronous wait.
                    binding.upload(&remote_path,use_staging,data_bytes, ||
                        file_cap(perms, qlink_proto::capability::CAP_FILE_UPLOAD, "file_upload_revoked_open"))
                } else {
                    tokio::task::spawn_blocking(move || binding.upload(&remote_path,use_staging,data_bytes, || true))
                        .await.map_err(|_| anyhow!("restricted upload worker failed"))?
                };
                match result {
                    Ok((file, upload)) => { scoped_upload=Some(upload); fs::File::from_std(file) }
                    Err(_) => return write_error_response(&mut send,"restricted upload denied or unavailable").await,
                }
            } else {
                let target = match resolve_host_path(&remote_path,None) {
                    Ok(p) => to_win_extended_path(&p),
                    Err(e) => return write_error_response(&mut send,&e.to_string()).await,
                };
                if let Some(parent) = target.parent() {
                    if let Err(e)=prepare_host_upload_parent(parent.to_path_buf(),data_bytes).await {
                        return write_error_response(&mut send,&e.to_string()).await;
                    }
                }
                let write_path = if use_staging { make_staging_path(&target) } else { target.clone() };
                match open_host_file_write(write_path.clone(),use_staging).await {
                    Ok(f) => { legacy_paths=Some((write_path,target)); f }
                    Err(e) => return write_error_response(&mut send,&format!("open for write failed: {e}")).await,
                }
            };
            if offset > 0 {
                file.seek(SeekFrom::Start(offset)).await?;
            }

            if !file_cap(perms, qlink_proto::capability::CAP_FILE_UPLOAD, "file_upload_revoked_before_ready") {
                drop(file);
                if use_staging {
                    if let Some((write_path,_)) = legacy_paths.as_ref() { remove_host_file_quiet(write_path.clone()).await; }
                }
                return write_error_response(&mut send,"upload aborted: FILE_UPLOAD capability revoked").await;
            }
            write_json_frame(&mut send, &FileResponse::UploadReady { offset }).await?;

            let mut hasher = blake3::Hasher::new();
            let mut remaining = data_bytes;
            let mut written = 0u64;
            let mut buf = vec![0u8; CHUNK_SIZE];
            while remaining > 0 {
                if let Some(p) = perms {
                    if !p.check_cap(
                        qlink_proto::capability::CAP_FILE_UPLOAD,
                        None,
                        "file_upload_revoked_mid_stream",
                    ) {
                        drop(file);
                        if use_staging {
                            if let Some((write_path,_)) = legacy_paths.as_ref() { remove_host_file_quiet(write_path.clone()).await; }
                        }
                        return write_error_response(
                            &mut send,
                            "upload aborted: FILE_UPLOAD capability revoked",
                        )
                        .await;
                    }
                }
                let want = (remaining as usize).min(buf.len());
                let n = match recv.read(&mut buf[..want]).await {
                    Ok(Some(n)) => n,
                    Ok(None) => 0,
                    Err(e) => {
                        drop(file);
                        if use_staging {
                            if let Some((write_path,_)) = legacy_paths.as_ref() { remove_host_file_quiet(write_path.clone()).await; }
                        }
                        return Err(e.into());
                    }
                };
                if n == 0 {
                    drop(file);
                    if use_staging {
                        if let Some((write_path,_)) = legacy_paths.as_ref() { remove_host_file_quiet(write_path.clone()).await; }
                    }
                    return write_error_response(
                        &mut send,
                        &format!("unexpected EOF during upload ({written}/{data_bytes} bytes)"),
                    )
                    .await;
                }
                if !file_cap(perms, qlink_proto::capability::CAP_FILE_UPLOAD, "file_upload_revoked_before_write") {
                    drop(file);
                    if use_staging {
                        if let Some((write_path,_)) = legacy_paths.as_ref() { remove_host_file_quiet(write_path.clone()).await; }
                    }
                    return write_error_response(&mut send,"upload aborted: FILE_UPLOAD capability revoked").await;
                }
                if let Err(e) = file.write_all(&buf[..n]).await {
                    drop(file);
                    if use_staging {
                        if let Some((write_path,_)) = legacy_paths.as_ref() { remove_host_file_quiet(write_path.clone()).await; }
                    }
                    return Err(e.into());
                }
                hasher.update(&buf[..n]);
                remaining -= n as u64;
                written += n as u64;
            }
            file.flush().await?;
            if use_staging {
                file.sync_all().await?;
                let final_size = file.metadata().await?.len();
                drop(file);
                if !file_cap(perms, qlink_proto::capability::CAP_FILE_UPLOAD, "file_upload_revoked_before_commit") {
                    if let Some((write_path,_)) = legacy_paths.as_ref() { remove_host_file_quiet(write_path.clone()).await; }
                    return write_error_response(&mut send,"upload aborted: FILE_UPLOAD capability revoked").await;
                }
                if let Some(mut upload) = scoped_upload.take() {
                    // Revalidate again inside the blocking commit, immediately before mutation.
                    let result = if let Some(owner) = owned_perms.clone() {
                        tokio::task::spawn_blocking(move || upload.commit(||
                            file_cap(Some(owner.as_ref()), qlink_proto::capability::CAP_FILE_UPLOAD, "file_upload_revoked_commit_worker")))
                            .await.map_err(|_| anyhow!("restricted commit worker failed"))?
                    } else if perms.is_some() {
                        upload.commit(|| file_cap(perms, qlink_proto::capability::CAP_FILE_UPLOAD, "file_upload_revoked_commit"))
                    } else {
                        tokio::task::spawn_blocking(move || upload.commit(|| true))
                            .await.map_err(|_| anyhow!("restricted commit worker failed"))?
                    };
                    if result.is_err() { return write_error_response(&mut send,"restricted atomic commit failed or denied").await; }
                } else if let Some((write_path,target))=legacy_paths.as_ref() {
                    if let Err(e)=atomic_commit(write_path,target).await {
                        remove_host_file_quiet(write_path.clone()).await;
                        return write_error_response(&mut send,&format!("atomic commit failed: {e}")).await;
                    }
                }
                write_json_frame(
                    &mut send,
                    &FileResponse::UploadDone {
                        written_bytes: written,
                        final_size,
                        blake3_hex: hasher.finalize().to_hex().to_string(),
                    },
                )
                .await?;
            } else {
                let final_size = file.metadata().await?.len();
                if !file_cap(perms, qlink_proto::capability::CAP_FILE_UPLOAD, "file_upload_revoked_before_done") {
                    return write_error_response(&mut send,"upload aborted: FILE_UPLOAD capability revoked").await;
                }
                write_json_frame(
                    &mut send,
                    &FileResponse::UploadDone {
                        written_bytes: written,
                        final_size,
                        blake3_hex: hasher.finalize().to_hex().to_string(),
                    },
                )
                .await?;
            }
            let _ = send.finish();
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Viewer-side ergonomic client APIs
// ---------------------------------------------------------------------------

async fn open_file_stream(conn: &quinn::Connection) -> Result<(quinn::SendStream, quinn::RecvStream)> {
    let (mut send, recv) = conn.open_bi().await?;
    // R8: Bulk file transfer runs at lowest QUIC stream priority (-10) so it NEVER starves
    // high-priority Input (+10) or Control (0) streams!
    let _ = send.set_priority(-10);
    send.write_all(&[STREAM_FILE_TRANSFER]).await?;
    Ok((send, recv))
}

pub async fn list_remote_dir(conn: &quinn::Connection, path: &str) -> Result<Vec<DirEntryInfo>> {
    let (_, entries) = list_remote_dir_with_path(conn, path).await?;
    Ok(entries)
}

pub async fn list_remote_dir_with_path(
    conn: &quinn::Connection,
    path: &str,
) -> Result<(String, Vec<DirEntryInfo>)> {
    let (mut send, mut recv) = open_file_stream(conn).await?;
    write_json_frame(
        &mut send,
        &FileRequest::ListDir {
            path: path.to_string(),
        },
    )
    .await?;
    let _ = send.finish();

    match read_json_frame::<FileResponse>(&mut recv).await? {
        FileResponse::DirList { path, entries } => Ok((path, entries)),
        FileResponse::Error { message } => Err(anyhow!("remote list_dir error: {message}")),
        other => Err(anyhow!("unexpected response to list_dir: {other:?}")),
    }
}

/// Paginated remote directory listing (`ListDirPage`).
/// Transparently falls back to legacy `ListDir` + client-side slicing if the peer runs an older Host.
pub async fn list_remote_dir_page(
    conn: &quinn::Connection,
    path: &str,
    cursor: u32,
    limit: u32,
    query: &str,
) -> Result<DirListingPage> {
    let eff_limit = if limit == 0 {
        DEFAULT_DIR_PAGE_LIMIT
    } else {
        limit.clamp(1, MAX_DIR_PAGE_LIMIT)
    };
    let (mut send, mut recv) = open_file_stream(conn).await?;
    write_json_frame(
        &mut send,
        &FileRequest::ListDirPage {
            path: path.to_string(),
            cursor,
            limit: eff_limit,
            query: query.to_string(),
        },
    )
    .await?;
    let _ = send.finish();

    match read_json_frame::<FileResponse>(&mut recv).await {
        Ok(FileResponse::DirPage {
            path,
            entries,
            total_count,
            next_cursor,
            has_more,
            skipped_count,
            error_kind,
        }) => Ok(DirListingPage {
            path,
            entries,
            total_count,
            next_cursor,
            has_more,
            skipped_count,
            error_kind,
        }),
        Ok(FileResponse::DirList { path, entries }) => Ok(paginate_dir_entries(
            path, entries, 0, cursor, eff_limit, query,
        )),
        Ok(FileResponse::Error { message }) => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("unknown variant") || lower.contains("list_dir_page") {
                let (resolved, entries) = list_remote_dir_with_path(conn, path).await?;
                return Ok(paginate_dir_entries(
                    resolved, entries, 0, cursor, eff_limit, query,
                ));
            }
            Err(anyhow!("remote list_dir_page error: {message}"))
        }
        Err(e) => {
            // Legacy Hosts that reject unknown JSON variants may reset/close the bi-stream cleanly.
            let msg = e.to_string().to_ascii_lowercase();
            if (msg.contains("eof") || msg.contains("stopped") || msg.contains("reset"))
                && conn.close_reason().is_none()
            {
                let (resolved, entries) = list_remote_dir_with_path(conn, path).await?;
                return Ok(paginate_dir_entries(
                    resolved, entries, 0, cursor, eff_limit, query,
                ));
            }
            Err(e)
        }
        Ok(other) => Err(anyhow!("unexpected response to list_dir_page: {other:?}")),
    }
}

pub async fn stat_remote_file(
    conn: &quinn::Connection,
    path: &str,
    hash_prefix_bytes: u64,
) -> Result<FileResponse> {
    let (mut send, mut recv) = open_file_stream(conn).await?;
    write_json_frame(
        &mut send,
        &FileRequest::Stat {
            path: path.to_string(),
            hash_prefix_bytes,
        },
    )
    .await?;
    let _ = send.finish();
    read_json_frame(&mut recv).await
}

/// Sentinel error substring returned when a transfer is cleanly paused by the caller
/// (local partial file is flushed to disk so the next call resumes seamlessly via BLAKE3 prefix check).
pub const TRANSFER_PAUSED_ERR: &str = "QLINK_TRANSFER_PAUSED";

// Only drop work that is read-only or belongs to a stream we are aborting.
// Never drop an in-progress file write or abandon a committed upload's ACK.
fn check_transfer_active(cancel: Option<&AtomicBool>) -> Result<()> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(anyhow!(TRANSFER_PAUSED_ERR));
    }
    Ok(())
}

async fn transfer_step<F: std::future::Future>(
    cancel: Option<&AtomicBool>,
    step: F,
) -> Result<F::Output> {
    let Some(flag) = cancel else {
        return Ok(step.await);
    };
    check_transfer_active(cancel)?;
    tokio::select! {
        biased;
        output = step => Ok(output),
        _ = async {
            while !flag.load(Ordering::Acquire) {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        } => Err(anyhow!(TRANSFER_PAUSED_ERR)),
    }
}

#[derive(Debug, Clone)]
pub struct TransferReport {
    pub resumed_from_offset: u64,
    pub transferred_bytes: u64,
    pub total_size: u64,
    pub chunk_blake3_hex: String,
}

// Only a non-matching existing target needs a separate replacement. A fresh
// or verified partial target remains directly resumable after interruption.
// Declare this guard before the file so the handle closes first on Windows.
#[derive(Default)]
struct PendingReplacement(Option<PathBuf>);

impl Drop for PendingReplacement {
    fn drop(&mut self) {
        if let Some(stage) = self.0.take() {
            let _ = std::fs::remove_file(stage);
        }
    }
}

/// Downloads a remote file to `local_path` with automatic resume if a partial file already exists!
///
/// Resume safety check: if `local_path` already exists with `existing_len > 0`, we compare the
/// BLAKE3 digest of the existing local prefix against the remote file's prefix before resuming;
/// if they diverge, we cleanly restart from offset 0.
pub async fn download_file_resumable<F>(
    conn: &quinn::Connection,
    remote_path: &str,
    local_path: &Path,
    max_bytes: u64,
    on_progress: F,
) -> Result<TransferReport>
where
    F: FnMut(u64, u64),
{
    download_file_resumable_cancellable(conn, remote_path, local_path, max_bytes, None, on_progress)
        .await
}

/// Resumable download with optional cooperative pause/cancel flag.
/// A pause flushes resumable bytes to the current file. If an existing file
/// had an unrelated prefix, leave it untouched and discard this replacement
/// attempt. Only a verified replacement can become visible at the target.
pub async fn download_file_resumable_cancellable<F>(
    conn: &quinn::Connection,
    remote_path: &str,
    local_path: &Path,
    max_bytes: u64,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<TransferReport>
where
    F: FnMut(u64, u64),
{
    check_transfer_active(cancel)?;
    let mut resume_offset = 0u64;
    let mut existing = None;
    if let Ok(local_meta) = fs::metadata(local_path).await {
        if local_meta.is_file() && local_meta.len() > 0 {
            existing = Some(local_meta.permissions());
            let local_len = local_meta.len();
            if let Ok(FileResponse::StatInfo {
                exists: true,
                is_dir: false,
                size,
                prefix_blake3_hex: Some(remote_hash),
                ..
            }) = transfer_step(cancel, stat_remote_file(conn, remote_path, local_len)).await?
            {
                if local_len <= size {
                    let local_hash = transfer_step(cancel, hash_file_prefix(local_path, local_len)).await??;
                    if local_hash == remote_hash {
                        resume_offset = local_len;
                    }
                }
            }
        }
    }

    let (mut send, mut recv) = transfer_step(cancel, open_file_stream(conn)).await??;
    write_json_frame(
        &mut send,
        &FileRequest::Download {
            remote_path: remote_path.to_string(),
            offset: resume_offset,
            max_bytes,
        },
    )
    .await?;
    let _ = send.finish();

    let (total_size, offset, data_bytes) = match transfer_step(cancel, read_json_frame::<FileResponse>(&mut recv)).await?? {
        FileResponse::DownloadStart {
            total_size,
            offset,
            data_bytes,
        } => (total_size, offset, data_bytes),
        FileResponse::Error { message } => return Err(anyhow!("remote download error: {message}")),
        other => return Err(anyhow!("unexpected download header: {other:?}")),
    };
    if offset != resume_offset || total_size.checked_sub(offset).is_none_or(|n| {
        data_bytes != if max_bytes == 0 { n } else { n.min(max_bytes) }
    }) {
        return Err(anyhow!("download size or resume offset changed"));
    }
    check_transfer_active(cancel)?;
    on_progress(offset, total_size);
    check_transfer_active(cancel)?;

    if let Some(parent) = local_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent).await;
        }
    }
    check_transfer_active(cancel)?;
    let mut replacement = PendingReplacement::default();
    let mut file = if let Some(permissions) = existing.filter(|_| offset == 0) {
        if permissions.readonly() {
            return Err(anyhow!("download target is read-only"));
        }
        let stage = make_staging_path(&local_path.with_file_name(".qlink-download"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            opts.mode(permissions.mode() & 0o777);
        }
        let output = opts.open(&stage).await
            .with_context(|| format!("failed to stage replacement of {}", local_path.display()))?;
        replacement.0 = Some(stage);
        output
    } else {
        let output = OpenOptions::new().create(true).write(true).truncate(false)
            .open(local_path).await
            .with_context(|| format!("failed to open local target {}", local_path.display()))?;
        if output.metadata().await?.len() != offset {
            return Err(anyhow!("download target changed while opening"));
        }
        output
    };
    file.seek(SeekFrom::Start(offset)).await?;

    let mut hasher = blake3::Hasher::new();
    let mut remaining = data_bytes;
    let mut received = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let packet = transfer_step(cancel, recv.read(&mut buf[..want])).await;
        let n = match packet {
            Ok(value) if check_transfer_active(cancel).is_ok() => value?.unwrap_or(0),
            _ => {
                let _ = recv.stop(0u32.into());
                file.flush().await?;
                return Err(anyhow!(TRANSFER_PAUSED_ERR));
            }
        };
        if n == 0 {
            let _ = file.flush().await;
            return Err(anyhow!(
                "download truncated prematurely ({received}/{data_bytes} bytes)"
            ));
        }
        file.write_all(&buf[..n]).await?;
        hasher.update(&buf[..n]);
        remaining -= n as u64;
        received += n as u64;
        on_progress(offset + received, total_size);
    }
    file.flush().await?;

    let local_hex = hasher.finalize().to_hex().to_string();
    match transfer_step(cancel, read_json_frame::<FileResponse>(&mut recv)).await?? {
        FileResponse::DownloadDone { blake3_hex } => {
            if blake3_hex != local_hex {
                return Err(anyhow!(
                    "download BLAKE3 mismatch: remote={blake3_hex} local={local_hex}"
                ));
            }
            if let Some(stage) = replacement.0.as_deref() {
                file.sync_all().await?;
                drop(file);
                check_transfer_active(cancel)?;
                atomic_commit(stage, local_path).await?;
                replacement.0 = None;
            }
            Ok(TransferReport {
                resumed_from_offset: offset,
                transferred_bytes: received,
                total_size,
                chunk_blake3_hex: local_hex,
            })
        }
        FileResponse::Error { message } => Err(anyhow!("remote download trailer error: {message}")),
        other => Err(anyhow!("unexpected download trailer: {other:?}")),
    }
}

/// Uploads `local_path` to `remote_path` with automatic resume if the remote partial file matches
/// our local prefix BLAKE3 digest.
pub async fn upload_file_resumable<F>(
    conn: &quinn::Connection,
    local_path: &Path,
    remote_path: &str,
    on_progress: F,
) -> Result<TransferReport>
where
    F: FnMut(u64, u64),
{
    upload_file_resumable_paced(conn, local_path, remote_path, None, on_progress).await
}

/// Resumable upload with optional M3 `LinkCoordinator` pacer so uploads yield to interactive traffic.
pub async fn upload_file_resumable_paced<F>(
    conn: &quinn::Connection,
    local_path: &Path,
    remote_path: &str,
    bulk_pacer: Option<&crate::BulkPaceFn>,
    on_progress: F,
) -> Result<TransferReport>
where
    F: FnMut(u64, u64),
{
    upload_file_resumable_paced_cancellable(conn, local_path, remote_path, bulk_pacer, None, on_progress).await
}

/// Resumable upload with optional pacer + cooperative pause/cancel flag.
pub async fn upload_file_resumable_paced_cancellable<F>(
    conn: &quinn::Connection,
    local_path: &Path,
    remote_path: &str,
    bulk_pacer: Option<&crate::BulkPaceFn>,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<TransferReport>
where
    F: FnMut(u64, u64),
{
    check_transfer_active(cancel)?;
    let mut file = fs::File::open(local_path)
        .await
        .with_context(|| format!("failed to open local source {}", local_path.display()))?;
    let total_size = file.metadata().await?.len();

    let mut resume_offset = 0u64;
    if let Ok(FileResponse::StatInfo {
        exists: true,
        is_dir: false,
        size: remote_len,
        ..
    }) = transfer_step(cancel, stat_remote_file(conn, remote_path, 0)).await?
    {
        if remote_len > 0 && remote_len <= total_size {
            if let Ok(FileResponse::StatInfo {
                prefix_blake3_hex: Some(remote_hash),
                ..
            }) = transfer_step(cancel, stat_remote_file(conn, remote_path, remote_len)).await?
            {
                let local_hash = transfer_step(cancel, hash_file_prefix(local_path, remote_len)).await??;
                if local_hash == remote_hash {
                    resume_offset = remote_len;
                }
            }
        }
    }

    let data_bytes = total_size - resume_offset;
    file.seek(SeekFrom::Start(resume_offset)).await?;

    let (mut send, mut recv) = transfer_step(cancel, open_file_stream(conn)).await??;
    write_json_frame(
        &mut send,
        &FileRequest::Upload {
            remote_path: remote_path.to_string(),
            offset: resume_offset,
            data_bytes,
            truncate_if_zero: resume_offset == 0,
        },
    )
    .await?;

    match transfer_step(cancel, read_json_frame::<FileResponse>(&mut recv)).await?? {
        FileResponse::UploadReady { .. } => {}
        FileResponse::Error { message } => return Err(anyhow!("remote upload rejected: {message}")),
        other => return Err(anyhow!("unexpected upload ready response: {other:?}")),
    }
    on_progress(resume_offset, total_size);

    let mut hasher = blake3::Hasher::new();
    let mut remaining = data_bytes;
    let mut sent = 0u64;
    let slice_size = if bulk_pacer.is_some() { 32 * 1024 } else { CHUNK_SIZE };
    let mut buf = vec![0u8; slice_size];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let n = match transfer_step(cancel, file.read(&mut buf[..want])).await {
            Ok(n) => n?,
            Err(paused) => {
                let _ = send.reset(0u32.into());
                return Err(paused);
            }
        };
        if n == 0 {
            let _ = send.reset(0u32.into());
            return Err(anyhow!("upload source truncated ({sent}/{data_bytes} bytes)"));
        }
        if let Some(pacer) = bulk_pacer {
            let delay = pacer(n);
            if !delay.is_zero() {
                if let Err(paused) = transfer_step(cancel, tokio::time::sleep(delay)).await {
                    let _ = send.reset(0u32.into());
                    return Err(paused);
                }
            }
        }
        // Quinn's single write is cancel-safe. Partial writes are accounted
        // for before waiting for more send credit, without replaying bytes.
        let mut written = 0;
        while written < n {
            match transfer_step(cancel, send.write(&buf[written..n])).await {
                Ok(chunk) => {
                    let count = chunk?;
                    if count == 0 {
                        let _ = send.reset(0u32.into());
                        return Err(anyhow!("upload made no progress"));
                    }
                    written += count;
                }
                Err(paused) => {
                    let _ = send.reset(0u32.into());
                    return Err(paused);
                }
            }
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
        sent += n as u64;
        on_progress(resume_offset + sent, total_size);
    }
    let _ = send.finish();

    let local_hex = hasher.finalize().to_hex().to_string();
    match read_json_frame::<FileResponse>(&mut recv).await? {
        FileResponse::UploadDone {
            written_bytes,
            final_size,
            blake3_hex,
        } => {
            if written_bytes != sent || final_size != total_size {
                return Err(anyhow!("inconsistent upload completion counts"));
            }
            if blake3_hex != local_hex {
                return Err(anyhow!(
                    "upload BLAKE3 mismatch: remote={blake3_hex} local={local_hex}"
                ));
            }
            Ok(TransferReport {
                resumed_from_offset: resume_offset,
                transferred_bytes: written_bytes,
                total_size: final_size,
                chunk_blake3_hex: local_hex,
            })
        }
        FileResponse::Error { message } => Err(anyhow!("remote upload failed: {message}")),
        other => Err(anyhow!("unexpected upload ack: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_host_path;

    #[test]
    fn resolves_shortcut_aliases_and_blocks_traversal() {
        let desktop = resolve_host_path("DESKTOP", None).unwrap();
        let nested = resolve_host_path("DESKTOP\\notes\\todo.txt", None).unwrap();
        assert_eq!(nested, desktop.join("notes").join("todo.txt"));

        let downloads = resolve_host_path("DOWNLOADS", None).unwrap();
        let dl_file = resolve_host_path("DOWNLOADS/archive.zip", None).unwrap();
        assert_eq!(dl_file, downloads.join("archive.zip"));

        // Red-team: escaping alias via .. or embedded absolute prefix must fail closed.
        assert!(resolve_host_path("DESKTOP\\..\\..\\Windows\\win.ini", None).is_err());
        assert!(resolve_host_path("DOWNLOADS/../../etc/passwd", None).is_err());
        assert!(resolve_host_path("DESKTOP\\C:\\Windows\\System32", None).is_err());

        // Red-team: file_root sandbox overrides aliases and blocks traversal.
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root_dir = std::env::temp_dir().join(format!("qlink-ft-sandbox-root-{uniq}"));
        std::fs::create_dir_all(&root_dir).unwrap();
        let root = root_dir.as_path();
        assert_eq!(
            resolve_host_path("/sub/file.bin", Some(root)).unwrap(),
            root.join("sub").join("file.bin")
        );
        assert_eq!(
            resolve_host_path("\\sub\\file.bin", Some(root)).unwrap(),
            root.join("sub").join("file.bin")
        );
        assert!(resolve_host_path("../../escape.txt", Some(root)).is_err());
        assert!(resolve_host_path("..\\..\\escape.txt", Some(root)).is_err());
        assert!(resolve_host_path("C:\\Windows\\System32", Some(root)).is_err());
        // Fail-closed when file_root itself does not exist on disk.
        let missing_root = root_dir.join("nonexistent_root");
        assert!(resolve_host_path("file.bin", Some(&missing_root)).is_err());
        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[test]
    fn sandbox_rejects_dangling_reparse_ads_trailing_dot_and_resolves_bare_drive() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("qlink-ft-p02-root-{uniq}"));
        std::fs::create_dir_all(root.join("sub")).unwrap();

        // 1. NTFS ADS (`file.txt:ads`) and colon segments rejected inside file_root
        assert!(resolve_host_path("file.txt:ads", Some(&root)).is_err());
        assert!(resolve_host_path("sub/file.txt:$DATA", Some(&root)).is_err());

        // 2. Trailing dot or space segments rejected on Windows inside file_root
        #[cfg(windows)]
        {
            assert!(resolve_host_path("sub/file.txt.", Some(&root)).is_err());
            assert!(resolve_host_path("sub/file.txt ", Some(&root)).is_err());
            assert!(resolve_host_path("dir./file.txt", Some(&root)).is_err());
            assert!(resolve_host_path("dir /file.txt", Some(&root)).is_err());
        }

        // 3. Dangling junction / symlink inside file_root MUST be rejected (fail-closed)
        #[cfg(windows)]
        {
            let dangling_target = std::env::temp_dir().join(format!("qlink-ft-dangling-tgt-{uniq}"));
            let _ = std::fs::remove_dir_all(&dangling_target);
            let junc_link = root.join("dangling_junc");
            let status = std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &junc_link.to_string_lossy(),
                    &dangling_target.to_string_lossy(),
                ])
                .output();
            assert!(
                status.map(|o| o.status.success()).unwrap_or(false),
                "mklink /J must succeed on Windows to verify dangling junction rejection"
            );
            assert!(
                resolve_host_path("dangling_junc", Some(&root)).is_err(),
                "dangling junction itself must be rejected"
            );
            assert!(
                resolve_host_path("dangling_junc/escape.txt", Some(&root)).is_err(),
                "child under dangling junction must be rejected"
            );
            let _ = std::fs::remove_dir(&junc_link);
        }
        #[cfg(unix)]
        {
            let dangling_target = std::env::temp_dir().join(format!("qlink-ft-dangling-tgt-{uniq}"));
            let _ = std::fs::remove_dir_all(&dangling_target);
            let sym_link = root.join("dangling_sym");
            std::os::unix::fs::symlink(&dangling_target, &sym_link).unwrap();
            assert!(resolve_host_path("dangling_sym", Some(&root)).is_err());
            assert!(resolve_host_path("dangling_sym/escape.txt", Some(&root)).is_err());
        }

        // 4. Bare Windows drive `"C:"` resolves to `C:\` when file_root is None (not Downloads\Qlink\C:)
        assert_eq!(
            resolve_host_path("C:", None).unwrap(),
            std::path::PathBuf::from("C:\\")
        );
        assert_eq!(
            resolve_host_path("d:", None).unwrap(),
            std::path::PathBuf::from("d:\\")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mixed_slashes_drive_letters_encoded_and_nul_traversal_probes() {
        // 1. file_root sandbox: mixed slashes, drive letters, encoded traversal, NUL, Unix symlink escape
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("qlink-ft-probe-root-{uniq}"));
        let outside = std::env::temp_dir().join(format!("qlink-ft-probe-out-{uniq}"));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), b"SECRET").unwrap();

        let sandbox_vectors = [
            "sub\\..\\..\\escape.txt",
            "sub/..\\../escape.txt",
            "\\sub/..\\..\\escape.txt",
            "C:relative.txt",
            "sub/C:\\Windows\\System32",
            "sub\\D:/secrets.db",
            "sub/a%2e%2e/secret",
            "sub/%5c..%2fsecret",
            "sub/file\0name.txt",
            "\0",
            "sub\\NUL.txt",
            "sub/CON",
        ];
        for vec in sandbox_vectors {
            assert!(
                resolve_host_path(vec, Some(&root)).is_err(),
                "file_root must reject vector {vec:?}"
            );
        }

        // Mixed slashes inside sandbox without traversal must resolve cleanly inside root
        assert_eq!(
            resolve_host_path("\\sub/nested\\file.bin", Some(&root)).unwrap(),
            root.join("sub").join("nested").join("file.bin")
        );

        #[cfg(unix)]
        {
            let link = root.join("sym_escape");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(
                resolve_host_path("sym_escape/secret.txt", Some(&root)).is_err(),
                "Unix symlink escape must be rejected"
            );
            assert!(
                resolve_host_path("sym_escape/new_dir/new_file.txt", Some(&root)).is_err(),
                "Unix symlink escape via nonexistent descendant must be rejected"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn mixed_slash_shortcut_alias_must_not_bypass_alias_and_traversal_checks() {
        // When file_root is None, mixed `/` and `\` in shortcut aliases MUST still bind to the alias
        // and block `..` traversal or embedded drive letters instead of falling back to Downloads/Qlink!
        let desktop = resolve_host_path("DESKTOP", None).unwrap();
        assert_eq!(
            resolve_host_path("DESKTOP/notes\\todo.txt", None).unwrap(),
            desktop.join("notes").join("todo.txt"),
            "mixed `/` and `\\` in DESKTOP shortcut must still resolve under Desktop"
        );
        assert!(
            resolve_host_path("DESKTOP/sub\\..\\..\\etc\\passwd", None).is_err(),
            "mixed `/` and `\\` traversal out of DESKTOP alias must be rejected"
        );
        assert!(
            resolve_host_path("DOWNLOADS/sub\\..\\..\\etc\\passwd", None).is_err(),
            "mixed `/` and `\\` traversal out of DOWNLOADS alias must be rejected"
        );
        assert!(
            resolve_host_path("DESKTOP/C:\\Windows\\System32", None).is_err(),
            "mixed `/` and `\\` drive letter inside DESKTOP alias must be rejected"
        );
    }

    #[tokio::test]
    async fn atomic_commit_replaces_existing_file_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "qlink-atomic-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("important.dat");
        std::fs::write(&target, b"ORIGINAL_DATA").unwrap();
        let staging = super::make_staging_path(&target);
        std::fs::write(&staging, b"NEW_VERIFIED_DATA").unwrap();
        super::atomic_commit(&staging, &target).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"NEW_VERIFIED_DATA");
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_win_extended_path_handles_drive_unc_and_existing_prefix() {
        use super::format_win_extended_path;
        assert_eq!(
            format_win_extended_path(r"C:\Users\Alice\Desktop\"),
            r"\\?\C:\Users\Alice\Desktop"
        );
        assert_eq!(format_win_extended_path(r"C:\"), r"\\?\C:\");
        assert_eq!(format_win_extended_path("C:"), r"\\?\C:\");
        assert_eq!(format_win_extended_path("C:/"), r"\\?\C:\");
        // Drive-relative paths MUST NOT get `\\?\` prefix
        assert_eq!(format_win_extended_path(r"C:foo\bar"), r"C:foo\bar");
        assert_eq!(format_win_extended_path("C:."), "C:.");
        // Pure lexical folding of `.` and `..` before adding `\\?\`
        assert_eq!(
            format_win_extended_path(r"C:\Users\Alice\..\Bob\.\Docs\sub\..\"),
            r"\\?\C:\Users\Bob\Docs"
        );
        assert_eq!(format_win_extended_path(r"C:\a\..\..\.."), r"\\?\C:\");
        // UNC paths + lexical folding without popping past share
        assert_eq!(
            format_win_extended_path(r"\\server\share\dir/file.txt"),
            r"\\?\UNC\server\share\dir\file.txt"
        );
        assert_eq!(
            format_win_extended_path(r"\\server\share\"),
            r"\\?\UNC\server\share"
        );
        assert_eq!(
            format_win_extended_path(r"\\server\share\a\..\b\.\c\"),
            r"\\?\UNC\server\share\b\c"
        );
        assert_eq!(
            format_win_extended_path(r"\\server\share\..\..\escape"),
            r"\\?\UNC\server\share\escape"
        );
        assert_eq!(format_win_extended_path(r"\\server"), r"\\server");
        assert_eq!(
            format_win_extended_path(r"\\?\C:\already\extended"),
            r"\\?\C:\already\extended"
        );
        assert_eq!(
            format_win_extended_path(r"\\.\pipe\qlink"),
            r"\\.\pipe\qlink"
        );
        assert_eq!(format_win_extended_path(r"rel\path"), r"rel\path");
    }

    #[tokio::test]
    async fn sandbox_file_root_returns_virtual_paths_and_supports_chained_navigation() {
        use super::{format_listed_path, list_remote_dir_page, list_remote_dir_with_path,
            stat_remote_file, download_file_resumable, upload_file_resumable, FileResponse};
        use std::net::SocketAddr;
        use std::sync::Arc;

        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("qlink-sandbox-vpath-{uniq}"));
        std::fs::create_dir_all(root.join("DCIM").join("Camera")).unwrap();
        std::fs::write(root.join("DCIM").join("Camera").join("img.jpg"), b"JPEG").unwrap();
        std::fs::write(root.join("readme.txt"), b"hello").unwrap();

        // Direct path resolution & virtual path formatting
        assert_eq!(resolve_host_path("/", Some(&root)).unwrap(), root);
        assert_eq!(resolve_host_path("", Some(&root)).unwrap(), root);
        assert_eq!(resolve_host_path("/DCIM", Some(&root)).unwrap(), root.join("DCIM"));
        assert_eq!(resolve_host_path("DCIM", Some(&root)).unwrap(), root.join("DCIM"));
        assert!(resolve_host_path("/DCIM/../../escape", Some(&root)).is_err());

        assert_eq!(format_listed_path(&root, Some(&root)), "/");
        assert_eq!(format_listed_path(&root.join("DCIM"), Some(&root)), "/DCIM");
        assert_eq!(
            format_listed_path(&root.join("DCIM").join("Camera"), Some(&root)),
            "/DCIM/Camera"
        );

        // End-to-end QUIC loopback verifying ListDir & ListDirPage return virtual paths
        // and allow chained navigation without double-prefixing the physical root.
        let server_id = qlink_net::identity::DeviceIdentity::generate();
        let client_id = qlink_net::identity::DeviceIdentity::generate();
        let server_cfg = server_id
            .quic_bulk_server_config_with_mtu_and_profile_and_cc(
                Some(client_id.public_key_bytes()),
                1200,
                None,
            )
            .unwrap();
        let client_cfg = client_id
            .quic_bulk_client_config_with_mtu(Some(server_id.public_key_bytes()), 1200)
            .unwrap();

        let server_ep =
            quinn::Endpoint::server(server_cfg, "127.0.0.1:0".parse::<SocketAddr>().unwrap())
                .unwrap();
        let server_addr = server_ep.local_addr().unwrap();
        let client_ep =
            quinn::Endpoint::client("127.0.0.1:0".parse::<SocketAddr>().unwrap()).unwrap();

        let accept_fut = async { server_ep.accept().await.unwrap().await.unwrap() };
        let connect_fut = async {
            client_ep
                .connect_with(client_cfg, server_addr, "qlink-peer")
                .unwrap()
                .await
                .unwrap()
        };
        let (server_conn, client_conn) = tokio::join!(accept_fut, connect_fut);

        let ctx = Arc::new(crate::ToolHostContext::default().with_file_root(root.clone()));
        let host_task = crate::spawn_host_tool_dispatcher(server_conn.clone(), ctx);

        // 1. ListDir root ("/" and "") -> virtual "/"
        let (p_root, entries_root) = list_remote_dir_with_path(&client_conn, "/").await.unwrap();
        assert_eq!(p_root, "/");
        assert!(entries_root.iter().any(|e| e.name == "DCIM" && e.is_dir));
        let (p_empty, _) = list_remote_dir_with_path(&client_conn, "").await.unwrap();
        assert_eq!(p_empty, "/");

        // 2. Chained join from returned virtual path: "/" + "DCIM" -> "/DCIM" -> "/DCIM/Camera"
        let next_dcim = format!("{}/DCIM", p_root.trim_end_matches('/'));
        let (p_dcim, entries_dcim) = list_remote_dir_with_path(&client_conn, &next_dcim)
            .await
            .unwrap();
        assert_eq!(p_dcim, "/DCIM");
        assert!(entries_dcim.iter().any(|e| e.name == "Camera" && e.is_dir));

        let next_cam = format!("{}/Camera", p_dcim.trim_end_matches('/'));
        let (p_cam, entries_cam) = list_remote_dir_with_path(&client_conn, &next_cam)
            .await
            .unwrap();
        assert_eq!(p_cam, "/DCIM/Camera");
        assert!(entries_cam.iter().any(|e| e.name == "img.jpg" && !e.is_dir));

        // 3. ListDirPage root & nested -> virtual paths + chained navigation
        let page_root = list_remote_dir_page(&client_conn, "/", 0, 100, "")
            .await
            .unwrap();
        assert_eq!(page_root.path, "/");
        assert_eq!(page_root.error_kind, "");

        let page_dcim = list_remote_dir_page(
            &client_conn,
            &format!("{}/DCIM", page_root.path.trim_end_matches('/')),
            0,
            100,
            "",
        )
        .await
        .unwrap();
        assert_eq!(page_dcim.path, "/DCIM");
        assert_eq!(page_dcim.error_kind, "");

        let page_cam = list_remote_dir_page(
            &client_conn,
            &format!("{}/Camera", page_dcim.path.trim_end_matches('/')),
            0,
            100,
            "",
        )
        .await
        .unwrap();
        assert_eq!(page_cam.path, "/DCIM/Camera");
        assert!(page_cam.entries.iter().any(|e| e.name == "img.jpg"));

        // 4. Traversal via ListDirPage must be rejected with permission_denied
        let page_esc = list_remote_dir_page(&client_conn, "/DCIM/../../etc", 0, 100, "")
            .await
            .unwrap();
        assert_eq!(page_esc.error_kind, "permission_denied");
        assert!(page_esc.entries.is_empty());

        // 5. All five actual protocol requests through the persistent scoped
        // dispatcher: stat prefix, new/replaced upload, resume, download/resume.
        let readme = b"hello";
        let stat = stat_remote_file(&client_conn, "/readme.txt", 3).await.unwrap();
        assert!(matches!(stat, FileResponse::StatInfo {exists:true,is_dir:false,size:5,prefix_blake3_hex:Some(h),..}
            if h == blake3::hash(&readme[..3]).to_hex().to_string()));
        let local_download = root.join("client-copy.bin");
        std::fs::write(&local_download, &readme[..2]).unwrap();
        let downloaded = download_file_resumable(&client_conn,"/readme.txt",&local_download,0,|_,_|{}).await.unwrap();
        assert_eq!(downloaded.resumed_from_offset,2);
        assert_eq!(std::fs::read(&local_download).unwrap(),readme);
        let local_upload = root.join("client-source.bin");
        let content = b"synthetic scoped file transfer";
        std::fs::write(&local_upload,content).unwrap();
        let remote = "/DCIM/new/owned.bin";
        let full = upload_file_resumable(&client_conn,&local_upload,remote,|_,_|{}).await.unwrap();
        assert_eq!(full.resumed_from_offset,0);
        let remote_file = root.join("DCIM/new/owned.bin");
        assert_eq!(std::fs::read(&remote_file).unwrap(),content);
        std::fs::write(&remote_file,b"mismatched original").unwrap();
        let replaced = upload_file_resumable(&client_conn,&local_upload,remote,|_,_|{}).await.unwrap();
        assert_eq!(replaced.resumed_from_offset,0);
        assert_eq!(std::fs::read(&remote_file).unwrap(),content);
        std::fs::write(&remote_file,&content[..6]).unwrap();
        let resumed = upload_file_resumable(&client_conn,&local_upload,remote,|_,_|{}).await.unwrap();
        assert_eq!(resumed.resumed_from_offset,6);
        assert_eq!(std::fs::read(&remote_file).unwrap(),content);
        assert!(download_file_resumable(&client_conn,"/",&local_download,0,|_,_|{}).await.is_err());
        assert!(upload_file_resumable(&client_conn,&local_upload,"/",|_,_|{}).await.is_err());

        host_task.abort();
        let _ = host_task.await;
        client_conn.close(0u32.into(), b"done");
        server_conn.close(0u32.into(), b"done");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pick_most_recent_user_profile_skips_system_accounts() {
        use super::pick_most_recent_user_profile;
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let users_root = std::env::temp_dir().join(format!("qlink-users-fallback-{uniq}"));
        for name in ["Public", "Default", "Default User", "All Users", "systemprofile", "Alice"] {
            std::fs::create_dir_all(users_root.join(name)).unwrap();
        }
        std::fs::write(users_root.join("Alice").join("NTUSER.DAT"), b"hive").unwrap();
        let picked = pick_most_recent_user_profile(&users_root).unwrap();
        assert_eq!(picked.file_name().unwrap().to_string_lossy(), "Alice");
        let _ = std::fs::remove_dir_all(&users_root);
    }

    #[test]
    fn paginate_dir_entries_slices_filters_and_preserves_skipped_count() {
        use super::{paginate_dir_entries, DirEntryInfo};
        let all: Vec<DirEntryInfo> = (0..1250)
            .map(|i| DirEntryInfo {
                name: format!("file_{i:04}.txt"),
                is_dir: false,
                size: i as u64,
                modified_unix_s: 1_700_000_000,
            })
            .collect();
        let p1 = paginate_dir_entries("C:\\Big".into(), all.clone(), 3, 0, 500, "");
        assert_eq!(p1.total_count, 1250);
        assert_eq!(p1.entries.len(), 500);
        assert_eq!(p1.next_cursor, 500);
        assert!(p1.has_more);
        assert_eq!(p1.skipped_count, 3);
        assert_eq!(p1.error_kind, "");

        let p2 = paginate_dir_entries("C:\\Big".into(), all.clone(), 3, p1.next_cursor, 500, "");
        assert_eq!(p2.entries.len(), 500);
        assert_eq!(p2.next_cursor, 1000);
        assert!(p2.has_more);

        let p3 = paginate_dir_entries("C:\\Big".into(), all.clone(), 3, p2.next_cursor, 500, "");
        assert_eq!(p3.entries.len(), 250);
        assert_eq!(p3.next_cursor, 1250);
        assert!(!p3.has_more);

        let q = paginate_dir_entries("C:\\Big".into(), all, 0, 0, 50, "file_099");
        assert_eq!(q.total_count, 10);
        assert!(!q.has_more);
    }

    #[test]
    fn native_enumerate_handles_empty_long_paths_locked_files_and_junctions() {
        use super::{enumerate_dir_sync, list_windows_drives, to_win_extended_path};
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("qlink-enum-test-{uniq}"));
        let empty = base.join("empty_dir");
        std::fs::create_dir_all(&empty).unwrap();

        // 1. Genuine empty directory must return Ok with 0 entries (not an error)
        let res_empty = enumerate_dir_sync(&empty).unwrap();
        assert!(res_empty.entries.is_empty());
        assert_eq!(res_empty.skipped_count, 0);

        // 2. Non-existent directory must classify as `not_found`
        let missing = base.join("does_not_exist");
        let err_missing = enumerate_dir_sync(&missing).unwrap_err();
        assert_eq!(err_missing.1, "not_found");

        // 3. Exclusively-locked file on Windows must still appear in listing with accurate size
        let locked_path = base.join("locked.crdownload");
        std::fs::write(&locked_path, b"LOCKED_PARTIAL_BYTES").unwrap();
        #[cfg(windows)]
        let _locked_handle = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0) // Exclusive lock!
                .open(&locked_path)
                .unwrap()
        };
        let listed = enumerate_dir_sync(&base).unwrap();
        let locked_entry = listed
            .entries
            .iter()
            .find(|e| e.name == "locked.crdownload")
            .expect("exclusively locked file must not be silently dropped");
        assert!(!locked_entry.is_dir);
        assert_eq!(locked_entry.size, 20);

        // 4. Deep >260-char path enumeration on Windows via `\\?\` extended prefix
        #[cfg(windows)]
        {
            let seg = "deep_folder_segment_0123456789_abcdef";
            let mut deep = base.clone();
            for _ in 0..8 {
                deep = deep.join(seg);
            }
            assert!(deep.to_string_lossy().len() > 260);
            let ext_deep = to_win_extended_path(&deep);
            std::fs::create_dir_all(&ext_deep).unwrap();
            std::fs::write(ext_deep.join("deep_file.bin"), b"1234567").unwrap();
            let deep_listed = enumerate_dir_sync(&deep).unwrap();
            assert_eq!(deep_listed.entries.len(), 1);
            assert_eq!(deep_listed.entries[0].name, "deep_file.bin");
            assert_eq!(deep_listed.entries[0].size, 7);

            // 5. NTFS Junction must be reported with `is_dir == true`
            let junc_target = base.join("junc_target");
            std::fs::create_dir_all(&junc_target).unwrap();
            let junc_link = base.join("junc_link");
            let status = std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &junc_link.to_string_lossy(),
                    &junc_target.to_string_lossy(),
                ])
                .output();
            if status.map(|o| o.status.success()).unwrap_or(false) {
                let listed2 = enumerate_dir_sync(&base).unwrap();
                let j_entry = listed2
                    .entries
                    .iter()
                    .find(|e| e.name == "junc_link")
                    .expect("NTFS junction must appear in listing");
                assert!(j_entry.is_dir, "NTFS junction must report is_dir = true");
            }

            // 6. Drive enumeration returns at least C:\ without hanging
            let drives = list_windows_drives();
            assert!(
                !drives.is_empty(),
                "GetLogicalDrives + GetDriveTypeW must return active drives"
            );
            let _ = std::fs::remove_dir_all(&to_win_extended_path(&base));
        }

        #[cfg(not(windows))]
        {
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn resolve_upload_dest_rejects_drive_prefix_and_traversal_in_relative_and_alias_paths() {
        assert!(resolve_host_path("C:escape.bin", None).is_err());
        assert!(resolve_host_path("DESKTOP/C:escape.bin", None).is_err());
        assert!(resolve_host_path("DESKTOP/../escape.bin", None).is_err());
        assert!(resolve_host_path("../escape.bin", None).is_err());
        assert!(resolve_host_path("foo\0bar.bin", None).is_err());
        assert!(resolve_host_path(".", None).is_err());

        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("qlink-upload-scope-{uniq}"));
        std::fs::create_dir_all(&root).unwrap();
        let ok = resolve_host_path("sub/test.txt", Some(&root))
            .expect("scoped relative upload should succeed");
        assert_eq!(ok, root.join("sub").join("test.txt"));
        assert!(resolve_host_path("C:escape.bin", Some(&root)).is_err());
        assert!(resolve_host_path("../../etc/passwd", Some(&root)).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
