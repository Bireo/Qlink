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
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};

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
            unsafe {
                MoveFileExW(
                    PCWSTR(src_w.as_ptr()),
                    PCWSTR(dst_w.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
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
        let mut free_avail = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free_avail), None, None).is_ok()
        };
        if ok && free_avail < required_bytes {
            return Err(anyhow!(
                "insufficient disk space: need {required_bytes} bytes, available {free_avail} bytes"
            ));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (dir, required_bytes);
    }
    Ok(())
}

const CHUNK_SIZE: usize = 256 * 1024;
/// Maximum Host-side JSON request header size (64 KiB, QLK-051 Slowloris memory guard).
pub const MAX_REQUEST_JSON_HEADER_BYTES: usize = 64 * 1024;
/// Maximum Client-side JSON response size (supports large `DirList` replies).
const MAX_JSON_HEADER_BYTES: usize = 4 * 1024 * 1024;
/// Timeout for reading a Host-side request JSON header (QLK-051 Slowloris guard).
const REQUEST_HEADER_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Timeout for reading a Client-side response JSON header.
const RESPONSE_HEADER_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FileRequest {
    ListDir {
        path: String,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirEntryInfo {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix_s: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FileResponse {
    DirList {
        path: String,
        entries: Vec<DirEntryInfo>,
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

async fn read_json_frame_bounded<T: for<'de> Deserialize<'de>>(
    recv: &mut quinn::RecvStream,
    max_bytes: usize,
    timeout: std::time::Duration,
) -> Result<T> {
    tokio::time::timeout(timeout, async {
        let mut len_buf = [0u8; 4];
        recv.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len == 0 || len > max_bytes {
            return Err(anyhow!(
                "invalid file JSON header length: {len} (max {max_bytes})"
            ));
        }
        let mut buf = vec![0u8; len];
        recv.read_exact(&mut buf).await?;
        Ok(serde_json::from_slice(&buf)?)
    })
    .await
    .map_err(|_| anyhow!("timed out reading file JSON header ({timeout:?})"))?
}

async fn read_json_frame<T: for<'de> Deserialize<'de>>(recv: &mut quinn::RecvStream) -> Result<T> {
    read_json_frame_bounded(recv, MAX_JSON_HEADER_BYTES, RESPONSE_HEADER_READ_TIMEOUT).await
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

/// SEC-07: Verifies an already-opened file handle's canonical OS path remains strictly
/// inside `file_root`, eliminating NTFS Junction/Symlink TOCTOU races between check and open.
fn verify_opened_file_within_root(file: &std::fs::File, file_root: Option<&Path>) -> Result<()> {
    let Some(root) = file_root else {
        return Ok(());
    };
    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| anyhow!("file_root canonicalize failed: {e}"))?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetFinalPathNameByHandleW(
                h_file: *mut std::ffi::c_void,
                lpsz_file_path: *mut u16,
                cch_file_path: u32,
                dw_flags: u32,
            ) -> u32;
        }
        let handle = file.as_raw_handle();
        let mut buf = vec![0u16; 1024];
        let n = unsafe { GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, 0) };
        if n == 0 || (n as usize) >= buf.len() {
            return Err(anyhow!("failed to verify opened handle path"));
        }
        let final_path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n as usize]));
        if !final_path.starts_with(&canon_root) {
            return Err(anyhow!("opened file escaped file_root via reparse/junction (TOCTOU blocked)"));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (file, canon_root);
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(path: &Path) -> bool {
    // Use `file_type().is_symlink()` which checks IO_REPARSE_TAG_SYMLINK & IO_REPARSE_TAG_MOUNT_POINT
    // (blocking symlinks and NTFS junctions) WITHOUT falsely rejecting OneDrive Files On-Demand
    // cloud placeholders (`IO_REPARSE_TAG_CLOUD*`). Defense-in-depth canonicalize check also runs below.
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn is_reparse_point(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Resolves `requested` path, enforcing strict `root` containment when `file_root` is configured.
/// Hardened against `../`, `..\`, UNC (`\\host\share`), absolute paths, reserved Windows device names,
/// NTFS Alternate Data Streams (`:ads`), trailing dots/spaces, NUL bytes, and symlink/junction escapes.
/// Supports friendly mobile shortcuts (`""`, `"DESKTOP"`, `"DOWNLOADS"`, `"DOCUMENTS"`, `"~"`).
pub fn resolve_host_path(requested: &str, file_root: Option<&Path>) -> Result<PathBuf> {
    if requested.contains('\0') {
        return Err(anyhow!("invalid NUL byte in path rejected"));
    }
    let trimmed = requested.trim();
    if let Some(root) = file_root {
        if requested.ends_with(' ')
            || (trimmed != "."
                && !trimmed.ends_with("/.")
                && !trimmed.ends_with("\\.")
                && trimmed.ends_with('.'))
        {
            return Err(anyhow!("trailing space or dot in path rejected"));
        }
        // Reject UNC paths (`\\server\share` / `//server/share`)
        if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
            return Err(anyhow!("UNC path outside file_root rejected"));
        }
        // Reject URL-encoded traversal attempts (`%2e%2e`, `%2f`, `%5c`)
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
            return Err(anyhow!("encoded path traversal rejected"));
        }

        // Normalize mobile/desktop shortcut aliases (`DESKTOP`, `DOWNLOADS`, `DOCUMENTS`, `HOME`, `~`, `DRIVES`)
        // AND legitimate client round-trip absolute paths inside `root` (e.g. `DirList.path + "\\file.bin"`)
        // BEFORE checking for drive colons, while preserving strict containment inside `root` (SEC-07).
        let normalized_in_root: String = {
            let strip_root_prefix = |input: &str, base: &Path| -> Option<String> {
                let base_s = base.to_string_lossy();
                let base_norm = base_s
                    .trim_start_matches(r"\\?\")
                    .trim_end_matches(['\\', '/']);
                let in_norm = input.trim_start_matches(r"\\?\");
                if base_norm.is_empty() {
                    return None;
                }
                let matches_prefix = if cfg!(windows) {
                    in_norm.len() >= base_norm.len()
                        && in_norm.is_char_boundary(base_norm.len())
                        && in_norm[..base_norm.len()].eq_ignore_ascii_case(base_norm)
                } else {
                    in_norm.starts_with(base_norm)
                };
                if !matches_prefix {
                    return None;
                }
                let rest = &in_norm[base_norm.len()..];
                if rest.is_empty() {
                    Some(String::new())
                } else if let Some(after_sep) = rest.strip_prefix(['\\', '/']) {
                    Some(after_sep.to_string())
                } else {
                    None
                }
            };

            if let Some(rel_after_root) = strip_root_prefix(trimmed, root).or_else(|| {
                std::fs::canonicalize(root)
                    .ok()
                    .and_then(|cr| strip_root_prefix(trimmed, &cr))
            }) {
                rel_after_root
            } else {
                let upper = trimmed.to_ascii_uppercase();
                let is_shortcut = |s: &str| {
                    matches!(s, "DESKTOP" | "DOWNLOADS" | "DOCUMENTS" | "HOME" | "~" | "DRIVES")
                };
                if is_shortcut(&upper) {
                    String::new()
                } else if let Some(split_idx) = trimmed.find(['\\', '/']) {
                    let prefix_upper = trimmed[..split_idx].to_ascii_uppercase();
                    if is_shortcut(&prefix_upper) {
                        trimmed[split_idx + 1..].to_string()
                    } else {
                        trimmed.to_string()
                    }
                } else {
                    trimmed.to_string()
                }
            }
        };

        if normalized_in_root.contains(':') {
            return Err(anyhow!("NTFS ADS / drive colon inside file_root rejected"));
        }
        let mut rel = PathBuf::new();
        for comp in Path::new(&normalized_in_root).components() {
            match comp {
                Component::Normal(p) => {
                    let s = p.to_string_lossy();
                    if s.contains(':') {
                        return Err(anyhow!("NTFS alternate data stream rejected: {s}"));
                    }
                    if s.ends_with('.') || s.ends_with(' ') || s.chars().any(|c| c.is_control()) {
                        return Err(anyhow!("invalid trailing dot/space or control char rejected: {s}"));
                    }
                    if is_windows_reserved_name(&s) {
                        return Err(anyhow!("Windows reserved device filename rejected: {s}"));
                    }
                    rel.push(p);
                }
                Component::CurDir | Component::RootDir => {}
                Component::ParentDir => {
                    return Err(anyhow!("path traversal outside file_root rejected"));
                }
                Component::Prefix(_) => {
                    return Err(anyhow!("absolute drive/UNC prefix outside file_root rejected"));
                }
            }
        }
        let candidate = root.join(&rel);
        // Reject symlinks/junctions at every existing prefix along `root -> candidate`
        let mut cur = root.to_path_buf();
        for comp in rel.components() {
            if let Component::Normal(seg) = comp {
                cur.push(seg);
                if is_reparse_point(&cur) {
                    return Err(anyhow!("symlink/junction component inside file_root rejected"));
                }
            }
        }
        // Canonicalize root and deepest existing ancestor to defeat symlinks & NTFS junctions!
        if let Ok(canon_root) = std::fs::canonicalize(root) {
            let mut probe = candidate.as_path();
            loop {
                if probe.exists() {
                    let canon_probe = std::fs::canonicalize(probe)
                        .map_err(|e| anyhow!("path canonicalize failed: {e}"))?;
                    if !canon_probe.starts_with(&canon_root) {
                        return Err(anyhow!("symlink/junction escape outside file_root rejected"));
                    }
                    break;
                }
                match probe.parent() {
                    Some(p) if !p.as_os_str().is_empty() => probe = p,
                    _ => break,
                }
            }
        }
        return Ok(candidate);
    }

    let user_home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let resolve_alias_with_subpath = |base: PathBuf, sub: &str| -> Result<PathBuf> {
        let mut safe_rel = PathBuf::new();
        for comp in Path::new(sub).components() {
            match comp {
                Component::Normal(seg) => safe_rel.push(seg),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !safe_rel.pop() {
                        return Err(anyhow!("shortcut alias path traversal rejected"));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(anyhow!("absolute component inside shortcut alias rejected"));
                }
            }
        }
        Ok(if safe_rel.as_os_str().is_empty() {
            base
        } else {
            base.join(safe_rel)
        })
    };

    let upper = trimmed.to_ascii_uppercase();
    if let Some((alias, rest)) = upper
        .split_once('\\')
        .or_else(|| upper.split_once('/'))
        .map(|(a, _)| {
            let split_idx = trimmed.find(['\\', '/']).unwrap_or(trimmed.len());
            (a, &trimmed[split_idx + 1..])
        })
    {
        let base_opt = match alias {
            "DESKTOP" => {
                let d = user_home.join("Desktop");
                Some(if d.exists() { d } else { user_home.clone() })
            }
            "DOWNLOADS" => {
                let d = user_home.join("Downloads");
                Some(if d.exists() { d } else { user_home.clone() })
            }
            "DOCUMENTS" => {
                let d = user_home.join("Documents");
                Some(if d.exists() { d } else { user_home.clone() })
            }
            "~" | "HOME" => Some(user_home.clone()),
            _ => None,
        };
        if let Some(base) = base_opt {
            return resolve_alias_with_subpath(base, rest);
        }
    }

    match upper.as_str() {
        "" | "DESKTOP" => {
            let d = user_home.join("Desktop");
            Ok(if d.exists() { d } else { user_home })
        }
        "DOWNLOADS" => {
            let d = user_home.join("Downloads");
            Ok(if d.exists() { d } else { user_home })
        }
        "DOCUMENTS" => {
            let d = user_home.join("Documents");
            Ok(if d.exists() { d } else { user_home })
        }
        "~" | "HOME" => Ok(user_home),
        _ => {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                Ok(p)
            } else {
                // Relative filenames (e.g. mobile uploads when no remote folder was selected)
                // land safely in configured QLINK_DOWNLOAD_DIR or ~/Downloads/Qlink!
                let base = std::env::var_os("QLINK_DOWNLOAD_DIR")
                    .map(PathBuf::from)
                    .filter(|d| !d.as_os_str().is_empty())
                    .unwrap_or_else(|| user_home.join("Downloads").join("Qlink"));
                let _ = std::fs::create_dir_all(&base);
                let mut safe_rel = PathBuf::new();
                for comp in p.components() {
                    match comp {
                        Component::Normal(seg) => safe_rel.push(seg),
                        Component::CurDir => {}
                        Component::ParentDir => {
                            if !safe_rel.pop() {
                                return Err(anyhow!("relative upload path traversal rejected"));
                            }
                        }
                        Component::RootDir | Component::Prefix(_) => {}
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

fn list_windows_drives() -> Vec<DirEntryInfo> {
    let mut entries = Vec::new();
    #[cfg(windows)]
    {
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            if Path::new(&root).exists() {
                entries.push(DirEntryInfo {
                    name: root,
                    is_dir: true,
                    size: 0,
                    modified_unix_s: 0,
                });
            }
        }
    }
    #[cfg(not(windows))]
    {
        entries.push(DirEntryInfo {
            name: "/".to_string(),
            is_dir: true,
            size: 0,
            modified_unix_s: 0,
        });
    }
    entries
}

fn modified_unix_seconds(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn hash_file_prefix(path: &Path, max_bytes: u64) -> Result<String> {
    let mut f = fs::File::open(path).await?;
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
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    file_root: Option<&Path>,
    perms: Option<&crate::SessionToolPermissions>,
    bulk_pacer: Option<&crate::BulkPaceFn>,
) -> Result<()> {
    let req: FileRequest = read_json_frame_bounded(
        &mut recv,
        MAX_REQUEST_JSON_HEADER_BYTES,
        REQUEST_HEADER_READ_TIMEOUT,
    )
    .await?;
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
            if file_root.is_none() && path.trim().eq_ignore_ascii_case("DRIVES") {
                write_json_frame(
                    &mut send,
                    &FileResponse::DirList {
                        path: "DRIVES".to_string(),
                        entries: list_windows_drives(),
                    },
                )
                .await?;
                let _ = send.finish();
                return Ok(());
            }
            let target = match resolve_host_path(&path, file_root) {
                Ok(p) => p,
                Err(e) => return write_error_response(&mut send, &e.to_string()).await,
            };
            let mut rd = match fs::read_dir(&target).await {
                Ok(r) => r,
                Err(e) => return write_error_response(&mut send, &format!("read_dir failed: {e}")).await,
            };
            let mut entries = Vec::new();
            while let Ok(Some(entry)) = rd.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Ok(meta) = entry.metadata().await {
                    entries.push(DirEntryInfo {
                        name,
                        is_dir: meta.is_dir(),
                        size: if meta.is_dir() { 0 } else { meta.len() },
                        modified_unix_s: modified_unix_seconds(&meta),
                    });
                }
            }
            entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
            write_json_frame(
                &mut send,
                &FileResponse::DirList {
                    path: target.to_string_lossy().into_owned(),
                    entries,
                },
            )
            .await?;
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
            let target = match resolve_host_path(&path, file_root) {
                Ok(p) => p,
                Err(e) => return write_error_response(&mut send, &e.to_string()).await,
            };
            match fs::metadata(&target).await {
                Ok(meta) => {
                    let prefix_blake3_hex = if !meta.is_dir() && hash_prefix_bytes > 0 {
                        let n = hash_prefix_bytes.min(meta.len());
                        hash_file_prefix(&target, n).await.ok()
                    } else {
                        None
                    };
                    write_json_frame(
                        &mut send,
                        &FileResponse::StatInfo {
                            exists: true,
                            is_dir: meta.is_dir(),
                            size: if meta.is_dir() { 0 } else { meta.len() },
                            modified_unix_s: modified_unix_seconds(&meta),
                            prefix_blake3_hex,
                        },
                    )
                    .await?;
                }
                Err(_) => {
                    write_json_frame(
                        &mut send,
                        &FileResponse::StatInfo {
                            exists: false,
                            is_dir: false,
                            size: 0,
                            modified_unix_s: 0,
                            prefix_blake3_hex: None,
                        },
                    )
                    .await?;
                }
            }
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
            let target = match resolve_host_path(&remote_path, file_root) {
                Ok(p) => p,
                Err(e) => return write_error_response(&mut send, &e.to_string()).await,
            };
            let mut file = match fs::File::open(&target).await {
                Ok(f) => f,
                Err(e) => return write_error_response(&mut send, &format!("open failed: {e}")).await,
            };
            if let Ok(std_ref) = file.try_clone().await {
                let std_file = std_ref.into_std().await;
                if let Err(e) = verify_opened_file_within_root(&std_file, file_root) {
                    return write_error_response(&mut send, &e.to_string()).await;
                }
            }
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
                        // Never write a JSON error frame into an already-started raw binary payload!
                        let _ = send.reset(quinn::VarInt::from_u32(403));
                        return Err(anyhow!("download aborted: FILE_DOWNLOAD capability revoked"));
                    }
                }
                let want = (remaining as usize).min(buf.len());
                let n = file.read(&mut buf[..want]).await?;
                if n == 0 {
                    let _ = send.reset(quinn::VarInt::from_u32(409));
                    return Err(anyhow!("download aborted: source file truncated during transfer"));
                }
                hasher.update(&buf[..n]);
                if let Some(pacer) = bulk_pacer {
                    let delay = pacer(n);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
                tokio::time::timeout(Duration::from_secs(30), send.write_all(&buf[..n]))
                    .await
                    .map_err(|_| anyhow!("download chunk write stalled >30s"))??;
                remaining -= n as u64;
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
            let target = match resolve_host_path(&remote_path, file_root) {
                Ok(p) => p,
                Err(e) => return write_error_response(&mut send, &e.to_string()).await,
            };
            if let Some(parent) = target.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = fs::create_dir_all(parent).await;
                }
                if let Err(e) = preflight_disk_space(parent, data_bytes) {
                    return write_error_response(&mut send, &e.to_string()).await;
                }
            }
            // v2.0 atomic commit: full/fresh uploads (offset==0 && truncate_if_zero) write into a
            // sibling `.qlink-part-*` staging file and atomically rename ONLY after full transfer + fsync,
            // guaranteeing an interrupted or revoked upload NEVER destroys the existing target file!
            let use_staging = offset == 0 && truncate_if_zero;
            let write_path = if use_staging {
                make_staging_path(&target)
            } else {
                target.clone()
            };
            let mut opts = OpenOptions::new();
            opts.create(true).write(true).read(true);
            if use_staging {
                opts.truncate(true);
            }
            let mut file = match opts.open(&write_path).await {
                Ok(f) => f,
                Err(e) => return write_error_response(&mut send, &format!("open for write failed: {e}")).await,
            };
            if let Ok(std_ref) = file.try_clone().await {
                let std_file = std_ref.into_std().await;
                if let Err(e) = verify_opened_file_within_root(&std_file, file_root) {
                    drop(file);
                    if use_staging {
                        let _ = fs::remove_file(&write_path).await;
                    }
                    return write_error_response(&mut send, &e.to_string()).await;
                }
            }
            if offset > 0 {
                file.seek(SeekFrom::Start(offset)).await?;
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
                            let _ = fs::remove_file(&write_path).await;
                        }
                        return write_error_response(
                            &mut send,
                            "upload aborted: FILE_UPLOAD capability revoked",
                        )
                        .await;
                    }
                }
                let want = (remaining as usize).min(buf.len());
                let n = match tokio::time::timeout(Duration::from_secs(30), recv.read(&mut buf[..want])).await {
                    Ok(Ok(Some(n))) => n,
                    Ok(Ok(None)) => 0,
                    Ok(Err(e)) => {
                        drop(file);
                        if use_staging {
                            let _ = fs::remove_file(&write_path).await;
                        }
                        return Err(e.into());
                    }
                    Err(_) => {
                        drop(file);
                        if use_staging {
                            let _ = fs::remove_file(&write_path).await;
                        }
                        return Err(anyhow!("upload chunk read stalled >30s ({written}/{data_bytes} bytes)"));
                    }
                };
                if n == 0 {
                    drop(file);
                    if use_staging {
                        let _ = fs::remove_file(&write_path).await;
                    }
                    return write_error_response(
                        &mut send,
                        &format!("unexpected EOF during upload ({written}/{data_bytes} bytes)"),
                    )
                    .await;
                }
                if let Err(e) = file.write_all(&buf[..n]).await {
                    drop(file);
                    if use_staging {
                        let _ = fs::remove_file(&write_path).await;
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
                if let Err(e) = atomic_commit(&write_path, &target).await {
                    let _ = fs::remove_file(&write_path).await;
                    return write_error_response(&mut send, &format!("atomic commit failed: {e}")).await;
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

#[derive(Debug, Clone)]
pub struct TransferReport {
    pub resumed_from_offset: u64,
    pub transferred_bytes: u64,
    pub total_size: u64,
    pub chunk_blake3_hex: String,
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
    mut on_progress: F,
) -> Result<TransferReport>
where
    F: FnMut(u64, u64),
{
    let mut resume_offset = 0u64;
    if let Ok(local_meta) = fs::metadata(local_path).await {
        if local_meta.is_file() && local_meta.len() > 0 {
            let local_len = local_meta.len();
            if let Ok(FileResponse::StatInfo {
                exists: true,
                is_dir: false,
                size,
                prefix_blake3_hex: Some(remote_hash),
                ..
            }) = stat_remote_file(conn, remote_path, local_len).await
            {
                if local_len <= size {
                    let local_hash = hash_file_prefix(local_path, local_len).await?;
                    if local_hash == remote_hash {
                        resume_offset = local_len;
                    }
                }
            }
        }
    }

    let (mut send, mut recv) = open_file_stream(conn).await?;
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

    let (total_size, offset, data_bytes) = match read_json_frame::<FileResponse>(&mut recv).await? {
        FileResponse::DownloadStart {
            total_size,
            offset,
            data_bytes,
        } => (total_size, offset, data_bytes),
        FileResponse::Error { message } => return Err(anyhow!("remote download error: {message}")),
        other => return Err(anyhow!("unexpected download header: {other:?}")),
    };

    if let Some(parent) = local_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent).await;
        }
    }
    let use_staging = offset == 0;
    let write_path = if use_staging {
        make_staging_path(local_path)
    } else {
        local_path.to_path_buf()
    };
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if use_staging {
        opts.truncate(true);
    }
    let mut file = opts
        .open(&write_path)
        .await
        .with_context(|| format!("failed to open local target {}", write_path.display()))?;
    file.seek(SeekFrom::Start(offset)).await?;

    let mut hasher = blake3::Hasher::new();
    let mut remaining = data_bytes;
    let mut received = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = match tokio::time::timeout(Duration::from_secs(30), recv.read(&mut buf[..want])).await {
            Ok(Ok(Some(n))) => n,
            Ok(Ok(None)) => 0,
            Ok(Err(e)) => {
                drop(file);
                if use_staging {
                    let _ = fs::remove_file(&write_path).await;
                }
                return Err(e.into());
            }
            Err(_) => {
                drop(file);
                if use_staging {
                    let _ = fs::remove_file(&write_path).await;
                }
                return Err(anyhow!(
                    "download chunk read stalled >30s ({received}/{data_bytes} bytes)"
                ));
            }
        };
        if n == 0 {
            drop(file);
            if use_staging {
                let _ = fs::remove_file(&write_path).await;
            }
            return Err(anyhow!(
                "download truncated prematurely ({received}/{data_bytes} bytes)"
            ));
        }
        if let Err(e) = file.write_all(&buf[..n]).await {
            drop(file);
            if use_staging {
                let _ = fs::remove_file(&write_path).await;
            }
            return Err(e.into());
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
        received += n as u64;
        on_progress(offset + received, total_size);
    }
    file.flush().await?;
    drop(file);

    let local_hex = hasher.finalize().to_hex().to_string();
    match read_json_frame::<FileResponse>(&mut recv).await? {
        FileResponse::DownloadDone { blake3_hex } => {
            if blake3_hex != local_hex {
                if use_staging {
                    let _ = fs::remove_file(&write_path).await;
                }
                return Err(anyhow!(
                    "download BLAKE3 mismatch: remote={blake3_hex} local={local_hex}"
                ));
            }
            if use_staging {
                if let Err(e) = atomic_commit(&write_path, local_path).await {
                    let _ = fs::remove_file(&write_path).await;
                    return Err(e);
                }
            }
            Ok(TransferReport {
                resumed_from_offset: offset,
                transferred_bytes: received,
                total_size,
                chunk_blake3_hex: local_hex,
            })
        }
        FileResponse::Error { message } => {
            if use_staging {
                let _ = fs::remove_file(&write_path).await;
            }
            Err(anyhow!("remote download trailer error: {message}"))
        }
        other => {
            if use_staging {
                let _ = fs::remove_file(&write_path).await;
            }
            Err(anyhow!("unexpected download trailer: {other:?}"))
        }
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
    mut on_progress: F,
) -> Result<TransferReport>
where
    F: FnMut(u64, u64),
{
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
    }) = stat_remote_file(conn, remote_path, 0).await
    {
        if remote_len > 0 && remote_len <= total_size {
            if let Ok(FileResponse::StatInfo {
                prefix_blake3_hex: Some(remote_hash),
                ..
            }) = stat_remote_file(conn, remote_path, remote_len).await
            {
                let local_hash = hash_file_prefix(local_path, remote_len).await?;
                if local_hash == remote_hash {
                    resume_offset = remote_len;
                }
            }
        }
    }

    let data_bytes = total_size - resume_offset;
    file.seek(SeekFrom::Start(resume_offset)).await?;

    let (mut send, mut recv) = open_file_stream(conn).await?;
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

    match read_json_frame::<FileResponse>(&mut recv).await? {
        FileResponse::UploadReady { .. } => {}
        FileResponse::Error { message } => return Err(anyhow!("remote upload rejected: {message}")),
        other => return Err(anyhow!("unexpected upload ready response: {other:?}")),
    }

    let mut hasher = blake3::Hasher::new();
    let mut remaining = data_bytes;
    let mut sent = 0u64;
    let slice_size = if bulk_pacer.is_some() { 32 * 1024 } else { CHUNK_SIZE };
    let mut buf = vec![0u8; slice_size];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = file.read(&mut buf[..want]).await?;
        if n == 0 {
            break;
        }
        if let Some(pacer) = bulk_pacer {
            let delay = pacer(n);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
        tokio::time::timeout(Duration::from_secs(30), send.write_all(&buf[..n]))
            .await
            .map_err(|_| anyhow!("upload chunk write stalled >30s ({sent}/{data_bytes} bytes)"))??;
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

/// Plans `concurrency` (clamped 1..=4) contiguous `(offset, len)` byte ranges covering `total_size`.
pub fn plan_parallel_ranges(total_size: u64, concurrency: usize) -> Vec<(u64, u64)> {
    let lanes = concurrency.clamp(1, 4) as u64;
    if total_size == 0 {
        return Vec::new();
    }
    let chunk = total_size.div_ceil(lanes);
    let mut out = Vec::with_capacity(lanes as usize);
    let mut off = 0u64;
    while off < total_size {
        let len = (total_size - off).min(chunk);
        out.push((off, len));
        off = off.saturating_add(len);
    }
    out
}

/// M3 Parallel multi-stream download (`2..=4` concurrent QUIC bi-streams on `qlink-bulk/2`) with
/// per-range BLAKE3 verification, disk-space preflight, and atomic staging commit.
/// Automatically falls back to single-stream [`download_file_resumable`] for small files (< 2 MiB).
pub async fn download_file_parallel<F>(
    conn: &quinn::Connection,
    remote_path: &str,
    local_path: &Path,
    concurrency: usize,
    mut on_progress: F,
) -> Result<TransferReport>
where
    F: FnMut(u64, u64) + Send + 'static,
{
    let lanes = concurrency.clamp(1, 4);
    let stat = stat_remote_file(conn, remote_path, 0).await?;
    let total_size = match stat {
        FileResponse::StatInfo {
            exists: true,
            is_dir: false,
            size,
            ..
        } => size,
        FileResponse::StatInfo { is_dir: true, .. } => {
            return Err(anyhow!("remote path is a directory; use download_directory_recursive"));
        }
        _ => return Err(anyhow!("remote file not found: {remote_path}")),
    };
    const PARALLEL_MIN_BYTES: u64 = 2 * 1024 * 1024;
    if lanes <= 1 || total_size < PARALLEL_MIN_BYTES {
        return download_file_resumable(conn, remote_path, local_path, 0, on_progress).await;
    }
    if let Some(parent) = local_path.parent() {
        fs::create_dir_all(parent).await?;
        preflight_disk_space(parent, total_size)?;
    }

    let staging = make_staging_path(local_path);
    {
        let f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&staging)
            .await?;
        f.set_len(total_size).await?;
    }

    let ranges = plan_parallel_ranges(total_size, lanes);
    let done_bytes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut handles = Vec::with_capacity(ranges.len());
    for (offset, len) in ranges {
        let conn_c = conn.clone();
        let rpath = remote_path.to_string();
        let staging_c = staging.clone();
        let done_c = done_bytes.clone();
        handles.push(tokio::spawn(async move {
            let (mut send, mut recv) = open_file_stream(&conn_c).await?;
            write_json_frame(
                &mut send,
                &FileRequest::Download {
                    remote_path: rpath,
                    offset,
                    max_bytes: len,
                },
            )
            .await?;
            let _ = send.finish();

            let data_bytes = match read_json_frame::<FileResponse>(&mut recv).await? {
                FileResponse::DownloadStart { data_bytes, .. } => data_bytes,
                FileResponse::Error { message } => return Err(anyhow!(message)),
                other => return Err(anyhow!("unexpected parallel download start: {other:?}")),
            };
            let mut file = fs::OpenOptions::new().write(true).open(&staging_c).await?;
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            let mut hasher = blake3::Hasher::new();
            let mut buf = vec![0u8; CHUNK_SIZE];
            let mut rem = data_bytes;
            while rem > 0 {
                let want = (rem as usize).min(buf.len());
                let n = recv
                    .read(&mut buf[..want])
                    .await?
                    .ok_or_else(|| anyhow!("unexpected EOF in parallel download range @{offset}"))?;
                if n == 0 {
                    return Err(anyhow!("zero-byte read in parallel download range @{offset}"));
                }
                file.write_all(&buf[..n]).await?;
                hasher.update(&buf[..n]);
                rem -= n as u64;
                done_c.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
            }
            file.flush().await?;
            match read_json_frame::<FileResponse>(&mut recv).await? {
                FileResponse::DownloadDone { blake3_hex } => {
                    let local_hex = hasher.finalize().to_hex().to_string();
                    if !blake3_hex.eq_ignore_ascii_case(&local_hex) {
                        return Err(anyhow!(
                            "parallel range @{offset} BLAKE3 mismatch: remote={blake3_hex} local={local_hex}"
                        ));
                    }
                    Ok::<u64, anyhow::Error>(data_bytes)
                }
                FileResponse::Error { message } => Err(anyhow!(message)),
                other => Err(anyhow!("unexpected parallel download end: {other:?}")),
            }
        }));
    }

    let mut total_transferred = 0u64;
    let mut first_err: Option<anyhow::Error> = None;
    let mut remaining = handles.into_iter();
    while let Some(h) = remaining.next() {
        match h.await {
            Ok(Ok(n)) => {
                total_transferred = total_transferred.saturating_add(n);
                on_progress(
                    done_bytes.load(std::sync::atomic::Ordering::Relaxed),
                    total_size,
                );
            }
            Ok(Err(e)) => {
                first_err = Some(e);
                break;
            }
            Err(e) => {
                first_err = Some(anyhow!("parallel download worker panicked: {e}"));
                break;
            }
        }
    }
    if let Some(err) = first_err {
        for h in remaining {
            h.abort();
            let _ = h.await;
        }
        let _ = fs::remove_file(&staging).await;
        return Err(err);
    }

    let final_hash = hash_file_prefix(&staging, total_size).await?;
    atomic_commit(&staging, local_path).await?;
    on_progress(total_size, total_size);
    Ok(TransferReport {
        resumed_from_offset: 0,
        transferred_bytes: total_transferred,
        total_size,
        chunk_blake3_hex: final_hash,
    })
}

/// Summary report returned by recursive directory upload/download operations.
#[derive(Debug, Clone, Default)]
pub struct DirectoryTransferReport {
    pub files_transferred: u64,
    pub bytes_transferred: u64,
}

fn join_remote_path(base: &str, name: &str) -> String {
    let trimmed = base.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        name.to_string()
    } else if trimmed.contains('\\') && !trimmed.contains('/') {
        format!("{trimmed}\\{name}")
    } else {
        format!("{trimmed}/{name}")
    }
}

/// Recursively uploads all regular files under `local_dir` to `remote_dir` (max depth 32, symlinks skipped).
pub async fn upload_directory_recursive<F>(
    conn: &quinn::Connection,
    local_dir: &Path,
    remote_dir: &str,
    mut on_file: F,
) -> Result<DirectoryTransferReport>
where
    F: FnMut(&str, u64, u64),
{
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(local_dir.to_path_buf(), remote_dir.to_string(), 0)];
    let mut report = DirectoryTransferReport::default();
    while let Some((cur_local, cur_remote, depth)) = stack.pop() {
        if depth > 32 {
            continue;
        }
        let mut rd = fs::read_dir(&cur_local).await?;
        while let Some(ent) = rd.next_entry().await? {
            let ft = ent.file_type().await?;
            if ft.is_symlink() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            let next_remote = join_remote_path(&cur_remote, &name);
            if ft.is_dir() {
                stack.push((ent.path(), next_remote, depth + 1));
            } else if ft.is_file() {
                let rep = upload_file_resumable(conn, &ent.path(), &next_remote, |_, _| {}).await?;
                report.files_transferred += 1;
                report.bytes_transferred = report.bytes_transferred.saturating_add(rep.transferred_bytes);
                on_file(&next_remote, report.files_transferred, report.bytes_transferred);
            }
        }
    }
    Ok(report)
}

/// Recursively downloads all files under `remote_dir` into `local_dir` (using 2-lane parallel
/// download for large files; max depth 32).
pub async fn download_directory_recursive<F>(
    conn: &quinn::Connection,
    remote_dir: &str,
    local_dir: &Path,
    mut on_file: F,
) -> Result<DirectoryTransferReport>
where
    F: FnMut(&str, u64, u64),
{
    let mut stack: Vec<(String, PathBuf, usize)> = vec![(remote_dir.to_string(), local_dir.to_path_buf(), 0)];
    let mut report = DirectoryTransferReport::default();
    while let Some((cur_remote, cur_local, depth)) = stack.pop() {
        if depth > 32 {
            continue;
        }
        fs::create_dir_all(&cur_local).await?;
        let entries = list_remote_dir(conn, &cur_remote).await?;
        for ent in entries {
            if ent.name.is_empty()
                || ent.name == "."
                || ent.name == ".."
                || ent.name.contains('/')
                || ent.name.contains('\\')
            {
                continue;
            }
            let next_remote = join_remote_path(&cur_remote, &ent.name);
            let next_local = cur_local.join(&ent.name);
            if ent.is_dir {
                stack.push((next_remote, next_local, depth + 1));
            } else {
                let rep = download_file_parallel(conn, &next_remote, &next_local, 2, |_, _| {}).await?;
                report.files_transferred += 1;
                report.bytes_transferred = report.bytes_transferred.saturating_add(rep.transferred_bytes);
                on_file(&next_remote, report.files_transferred, report.bytes_transferred);
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::resolve_host_path;
    use std::path::Path;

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
        let root = Path::new("sandbox_root");
        assert_eq!(
            resolve_host_path("/sub/file.bin", Some(root)).unwrap(),
            root.join("sub").join("file.bin")
        );
        assert!(resolve_host_path("../../escape.txt", Some(root)).is_err());
        // SEC-07 Red-team: NTFS ADS, trailing dot/space, and reserved device names MUST fail closed
        assert!(resolve_host_path("note.txt:ads", Some(root)).is_err());
        assert!(resolve_host_path("secret.txt::$DATA", Some(root)).is_err());
        assert!(resolve_host_path("sub/trailing.", Some(root)).is_err());
        assert!(resolve_host_path("sub/trailing ", Some(root)).is_err());
        assert!(resolve_host_path("CON.txt", Some(root)).is_err());

        // Regression (Dec 8 P0): mobile/desktop shortcut aliases & DirList absolute path round-trip
        // under `--file-root` must resolve safely inside `root` while still rejecting escapes/ADS.
        assert_eq!(resolve_host_path("DESKTOP", Some(root)).unwrap(), root);
        assert_eq!(resolve_host_path("DOWNLOADS", Some(root)).unwrap(), root);
        assert_eq!(resolve_host_path("DRIVES", Some(root)).unwrap(), root);
        assert_eq!(
            resolve_host_path("DOWNLOADS\\sub\\payload.bin", Some(root)).unwrap(),
            root.join("sub").join("payload.bin")
        );
        assert!(resolve_host_path("DESKTOP\\..\\..\\outside.txt", Some(root)).is_err());
        let win_root = Path::new(r"C:\Users\十二\Downloads");
        assert_eq!(
            resolve_host_path(r"C:\Users\十二\Downloads", Some(win_root)).unwrap(),
            win_root
        );
        assert_eq!(
            resolve_host_path(r"C:\Users\十二\Downloads\qlink_at3_8m.bin", Some(win_root)).unwrap(),
            win_root.join("qlink_at3_8m.bin")
        );
        assert!(resolve_host_path(r"C:\Windows\System32\cmd.exe", Some(win_root)).is_err());
        assert!(resolve_host_path(r"C:\Users\十二\Downloads\evil.txt:ads", Some(win_root)).is_err());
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
    fn plan_parallel_ranges_covers_file_exactly() {
        let ranges = super::plan_parallel_ranges(10_000_003, 4);
        assert_eq!(ranges.len(), 4);
        assert_eq!(ranges[0].0, 0);
        let mut cursor = 0u64;
        for (off, len) in ranges {
            assert_eq!(off, cursor);
            assert!(len > 0);
            cursor += len;
        }
        assert_eq!(cursor, 10_000_003);
        assert!(super::plan_parallel_ranges(0, 4).is_empty());
    }
}
