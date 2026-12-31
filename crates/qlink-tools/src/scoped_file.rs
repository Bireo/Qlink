// Restricted file transfer capability boundary. Only trusted configuration may bind a root;
// client names are validated single components and never reconstituted as ambient paths.
use super::{restricted_components, DirEntryInfo, EnumeratedDir};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};

static SCOPED_STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

fn denied(msg: &'static str) -> io::Error { io::Error::new(io::ErrorKind::PermissionDenied, msg) }
fn invalid(msg: &'static str) -> io::Error { io::Error::new(io::ErrorKind::InvalidInput, msg) }
fn is_internal_stage_component(name: &str) -> bool {
    // Reserve only the exact internal generated-name shape in restricted mode;
    // arbitrary filenames sharing its prefix remain ordinary authorized names.
    const PREFIX: &str = ".qlink-part-";
    let Some(prefix) = name.get(..PREFIX.len()) else { return false; };
    if !prefix.eq_ignore_ascii_case(PREFIX) { return false; }
    let mut parts = name[PREFIX.len()..].split('-');
    let (Some(pid),Some(time),Some(seq),None) = (parts.next(),parts.next(),parts.next(),parts.next()) else { return false; };
    !pid.is_empty() && pid.bytes().all(|c|c.is_ascii_digit())
        && !time.is_empty() && time.bytes().all(|c|c.is_ascii_hexdigit())
        && !seq.is_empty() && seq.bytes().all(|c|c.is_ascii_hexdigit())
}
fn components(request: &str) -> io::Result<Vec<String>> {
    let parts=restricted_components(request).map_err(|_| denied("restricted file path rejected"))?;
    if parts.iter().any(|part|is_internal_stage_component(part)) {
        return Err(denied("restricted internal staging object unavailable"));
    }
    Ok(parts)
}
fn virtual_path(parts: &[String]) -> String {
    if parts.is_empty() { "/".into() } else { format!("/{}", parts.join("/")) }
}
fn stage_name() -> String {
    let n = SCOPED_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!(".qlink-part-{}-{ts:x}-{n:x}", std::process::id())
}

/// A capability to the actual root object selected at configuration/authorization time.
/// Failed bindings remain explicitly denied; they can never become an unrestricted root.
#[derive(Clone)]
pub struct FileRootBinding {
    configured: PathBuf,
    root: Arc<Option<platform::Root>>,
    // Root clones share a directory enumeration cursor on some operating systems.
    list_lock: Arc<Mutex<()>>,
}
impl FileRootBinding {
    pub fn bind(configured: PathBuf) -> Self {
        let root = match platform::Root::bind(&configured) {
            Ok(r) => Some(r),
            Err(err) => {
                tracing::warn!(kind = ?err.kind(), "restricted file root binding failed; denying file requests");
                None
            }
        };
        Self { configured, root: Arc::new(root), list_lock: Arc::new(Mutex::new(())) }
    }
    pub fn path(&self) -> &Path { &self.configured }
    pub fn is_ready(&self) -> bool { self.root.is_some() }
    fn root(&self) -> io::Result<&platform::Root> {
        self.root.as_ref().as_ref().ok_or_else(|| denied("restricted file root unavailable"))
    }
    pub(crate) fn denied_binding(configured: PathBuf) -> Self {
        Self { configured, root: Arc::new(None), list_lock: Arc::new(Mutex::new(())) }
    }
    fn directories(&self, parts: &[String], create: bool, allowed: &impl Fn() -> bool) -> io::Result<Vec<File>> {
        let root = self.root()?;
        let mut dirs = Vec::with_capacity(parts.len());
        for name in parts {
            let parent = dirs.last().unwrap_or(root.file());
            let child = match platform::open_dir(parent, name) {
                Ok(dir) => dir,
                Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                    if !allowed() { return Err(denied("restricted upload capability revoked")); }
                    match platform::create_dir(parent, name) {
                        Ok(()) => {},
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
                        Err(e) => return Err(e),
                    }
                    // Reopen the exact one-component name without following any reparse.
                    platform::open_dir(parent, name)?
                }
                Err(e) => return Err(e),
            };
            dirs.push(child);
        }
        Ok(dirs)
    }
    pub(super) fn list(&self, request: &str) -> io::Result<(String, EnumeratedDir)> {
        let parts = components(request)?;
        let root = self.root()?;
        let _list = self.list_lock.lock().map_err(|_| denied("restricted directory unavailable"))?;
        let result = root.run(|| {
            let dirs = self.directories(&parts, false, &|| true)?;
            let dir = dirs.last().unwrap_or(root.file());
            platform::list(dir)
        })?;
        Ok((virtual_path(&parts), result))
    }
    pub(super) fn metadata_file(&self, request: &str, read: bool) -> io::Result<ScopedOpened> {
        self.open(request, read, false)
    }
    pub(super) fn download(&self, request: &str) -> io::Result<ScopedOpened> {
        self.open(request, true, true)
    }
    fn open(&self, request: &str, read: bool, must_regular: bool) -> io::Result<ScopedOpened> {
        let parts = components(request)?;
        let root = self.root()?;
        root.run(|| {
            let (leaf, parents) = match parts.split_last() {
                Some((leaf, parents)) => (Some(leaf.as_str()), parents),
                None => (None, &[][..]),
            };
            if must_regular && leaf.is_none() { return Err(invalid("file leaf required")); }
            let dirs = self.directories(parents, false, &|| true)?;
            let parent = dirs.last().unwrap_or(root.file());
            let file = match leaf {
                Some(name) => platform::open_file(parent, name, read, must_regular)?,
                None => root.file().try_clone()?,
            };
            Ok(ScopedOpened { file, _hold: HeldDirs { binding: self.clone(), dirs } })
        })
    }
    pub(super) fn upload(&self, request: &str, use_staging: bool, data_bytes: u64, allowed: impl Fn() -> bool)
        -> io::Result<(File, ScopedUpload)> {
        let parts = components(request)?;
        let (leaf, parents) = parts.split_last().ok_or_else(|| invalid("upload file leaf required"))?;
        let root = self.root()?;
        root.run(|| {
            let dirs = self.directories(parents, true, &allowed)?;
            let parent = dirs.last().unwrap_or(root.file());
            // Do not follow links or truncate an existing object just to check type.
            platform::check_target(parent, leaf)?;
            if let Some(available) = platform::free_bytes(parent) {
                if available < data_bytes {
                    return Err(io::Error::other("insufficient disk space"));
                }
            }
            if !allowed() { return Err(denied("restricted upload capability revoked")); }
            let (file, stage) = if use_staging {
                // A collision is never opened/truncated. Names are short regardless of target length.
                let mut stage = None;
                for _ in 0..16 {
                    if !allowed() { return Err(denied("restricted upload capability revoked")); }
                    match platform::Stage::create(parent, &stage_name()) {
                        Ok(s) => { stage = Some(s); break; }
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
                        Err(e) => return Err(e),
                    }
                }
                let stage = stage.ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "staging name unavailable"))?;
                let file = match stage.file().try_clone() {
                    Ok(f) => f,
                    Err(e) => {
                        let mut stage = stage;
                        let _ = stage.cleanup(parent);
                        return Err(e);
                    }
                };
                (file, Some(stage))
            } else {
                (platform::open_write(parent, leaf)?, None)
            };
            Ok((file, ScopedUpload {
                hold: HeldDirs { binding: self.clone(), dirs },
                target: leaf.clone(), stage,
            }))
        })
    }
}

struct HeldDirs {
    binding: FileRootBinding,
    dirs: Vec<File>,
}
impl HeldDirs {
    fn parent(&self) -> io::Result<&File> {
        let root = self.binding.root()?;
        Ok(self.dirs.last().unwrap_or(root.file()))
    }
}
pub(super) struct ScopedOpened {
    pub file: File,
    _hold: HeldDirs,
}
impl ScopedOpened {
    pub fn into_async(self) -> (tokio::fs::File, impl Send) {
        (tokio::fs::File::from_std(self.file), self._hold)
    }
}
pub(super) struct ScopedUpload {
    hold: HeldDirs,
    target: String,
    stage: Option<platform::Stage>,
}
impl ScopedUpload {
    /// Source identity is the original stage handle (Windows) or protected staged dirfd (Unix).
    pub fn commit(&mut self, allowed: impl Fn() -> bool) -> io::Result<()> {
        let root = self.hold.binding.root()?;
        let parent = self.hold.parent()?;
        let stage = self.stage.as_mut().ok_or_else(|| invalid("no staging file"))?;
        root.run(|| {
            platform::check_target(parent, &self.target)?;
            if !allowed() { return Err(denied("restricted upload capability revoked")); }
            stage.commit(parent, &self.target)
        })
    }
}
impl Drop for ScopedUpload {
    fn drop(&mut self) {
        if let Some(mut stage) = self.stage.take() {
            if let (Ok(root), Ok(parent)) = (self.hold.binding.root(), self.hold.parent()) {
                // Cleanup is name-free on Win; on Unix only the private dirfd's leaf and
                // nonrecursive verified empty staging-directory entry can be removed.
                if let Err(err) = root.run(|| stage.cleanup(parent)) {
                    tracing::warn!(kind=?err.kind(), "restricted upload staging cleanup failed; original target retained or committed");
                }
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::{fs::OpenOptionsExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}};
    use windows::Win32::Foundation::{BOOLEAN, HANDLE};
    use windows::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandleEx, GetFileType, SetFileInformationByHandle,
        FileAttributeTagInfo, FileStandardInfo, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
        FileDispositionInfo, FILE_ATTRIBUTE_TAG_INFO, FILE_STANDARD_INFO,
        FILE_ID_BOTH_DIR_INFO, FILE_DISPOSITION_INFO, FILE_TYPE_DISK,
    };

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const DELETE: u32 = 0x0001_0000;
    const FILE_READ_DATA: u32 = 0x1;
    const FILE_WRITE_DATA: u32 = 0x2;
    const FILE_APPEND_DATA: u32 = 0x4;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const DIR_ACCESS: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const SHARE_READ_WRITE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE; // no FILE_SHARE_DELETE
    const FILE_OPEN: u32 = 1;
    const FILE_CREATE: u32 = 2;
    const FILE_OPEN_IF: u32 = 3;
    const FILE_DIRECTORY_FILE: u32 = 1;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    const OBJ_DONT_REPARSE: u32 = 0x1000;

    #[repr(C)]
    struct UnicodeString { length: u16, maximum_length: u16, buffer: *mut u16 }
    #[repr(C)]
    struct ObjectAttributes {
        length: u32, root_directory: *mut c_void, object_name: *mut UnicodeString,
        attributes: u32, security_descriptor: *mut c_void, security_qos: *mut c_void,
    }
    #[repr(C)]
    struct IoStatusBlock { status: isize, information: usize }
    #[repr(C)]
    struct NativeRenameInfo {
        replace_if_exists: u8, root_directory: *mut c_void, file_name_length: u32, file_name: [u16;1],
    }
    #[repr(C)]
    struct FsFullSizeInfo { total: i64, caller_available: i64, actual_available: i64, sectors_per_unit: u32, bytes_per_sector: u32 }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtCreateFile(out: *mut *mut c_void, access: u32, oa: *mut ObjectAttributes,
            iosb: *mut IoStatusBlock, allocation_size: *const i64, attributes: u32, share: u32,
            disposition: u32, options: u32, ea: *const c_void, ea_len: u32) -> i32;
        fn RtlNtStatusToDosError(status: i32) -> u32;
        fn NtSetInformationFile(handle:*mut c_void, iosb:*mut IoStatusBlock,
            input:*mut c_void, length:u32, class:u32) -> i32;
        fn NtQueryVolumeInformationFile(handle: *mut c_void, iosb: *mut IoStatusBlock,
            output: *mut c_void, length: u32, class: u32) -> i32;
    }

    fn win_err(e: windows::core::Error) -> io::Error {
        let code = e.code().0 as u32;
        if code >> 16 == 0x8007 { io::Error::from_raw_os_error((code & 0xffff) as i32) }
        else { io::Error::other(e.to_string()) }
    }
    fn h(file: &File) -> HANDLE { HANDLE(file.as_raw_handle()) }

    fn verify(file: &File, directory: Option<bool>) -> io::Result<()> {
        if unsafe { GetFileType(h(file)) } != FILE_TYPE_DISK {
            return Err(denied("restricted path is not a disk file"));
        }
        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        let mut standard = FILE_STANDARD_INFO::default();
        unsafe {
            GetFileInformationByHandleEx(h(file), FileAttributeTagInfo, (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(), std::mem::size_of_val(&tag) as u32).map_err(win_err)?;
            GetFileInformationByHandleEx(h(file), FileStandardInfo, (&mut standard as *mut FILE_STANDARD_INFO).cast(), std::mem::size_of_val(&standard) as u32).map_err(win_err)?;
        }
        if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || tag.ReparseTag != 0 {
            return Err(denied("restricted reparse point rejected"));
        }
        // A regular object with other hard links may also be named outside the
        // authorized tree. We cannot prove all names, so deny it in scoped mode.
        if standard.Directory.0 == 0 && standard.NumberOfLinks != 1 {
            return Err(denied("restricted multiply linked file rejected"));
        }
        if standard.DeletePending.0 != 0 || directory.is_some_and(|want| want != (standard.Directory.0 != 0)) {
            return Err(denied("restricted unexpected file type"));
        }
        Ok(())
    }

    fn relative(parent: &File, name: &str, access: u32, share: u32,
        disposition: u32, options: u32, directory: Option<bool>) -> io::Result<File> {
        // All client names pass restricted_components; enforce single literal component here too.
        if name.is_empty() || name == "." || name == ".." || name.contains(['\\', '/', ':', '\0']) {
            return Err(invalid("restricted invalid relative component"));
        }
        verify(parent, Some(true))?;
        let mut wide: Vec<u16> = name.encode_utf16().collect();
        let length = u16::try_from(wide.len().checked_mul(2).ok_or_else(|| invalid("name too long"))?)
            .map_err(|_| invalid("name too long"))?;
        wide.push(0);
        let mut string = UnicodeString { length, maximum_length: length, buffer: wide.as_mut_ptr() };
        let mut oa = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: parent.as_raw_handle(),
            object_name: &mut string, attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            security_descriptor: std::ptr::null_mut(), security_qos: std::ptr::null_mut(),
        };
        let mut iosb = IoStatusBlock { status: 0, information: 0 };
        let mut raw = std::ptr::null_mut();
        let status = unsafe { NtCreateFile(&mut raw, access | SYNCHRONIZE, &mut oa, &mut iosb,
            std::ptr::null(), 0, share, disposition, options | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(), 0) };
        if status < 0 || status == 0x103 || raw.is_null() || raw == (-1isize as *mut c_void) || (iosb.status as i32) < 0 {
            let bad = if status < 0 { status } else if (iosb.status as i32) < 0 { iosb.status as i32 } else { 0xc0000001u32 as i32 };
            if !raw.is_null() && raw != (-1isize as *mut c_void) {
                // A synchronous call ordinarily returns no handle on failure; still own any returned handle.
                unsafe { drop(File::from_raw_handle(raw)); }
            }
            if bad as u32 == 0xc000050b { return Err(denied("restricted reparse point rejected")); }
            return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(bad) } as i32));
        }
        let file = unsafe { File::from_raw_handle(raw) };
        verify(&file, directory)?;
        Ok(file)
    }

    struct Principal { console: Option<(u32, OwnedHandle)> }
    impl Principal {
        fn run<T>(&self, op: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
            if let Some((session, token)) = &self.console {
                if super::super::win_native::console_session_id() != *session {
                    return Err(denied("restricted root user session changed"));
                }
                unsafe { ImpersonateLoggedOnUser(HANDLE(token.as_raw_handle())).map_err(win_err)?; }
                struct Revert;
                impl Drop for Revert {
                    fn drop(&mut self) {
                        if unsafe { RevertToSelf() }.is_err() {
                            tracing::error!("failed to revert restricted file operation principal");
                        }
                    }
                }
                let _revert = Revert;
                op()
            } else { op() }
        }
    }
    pub struct Root { file: File, principal: Principal }
    impl Root {
        pub fn bind(path: &Path) -> io::Result<Self> {
            if !super::super::win_native::is_unmapped_in_current_context(path) {
                match bind_path(path) {
                    Ok(file) => return Ok(Self { file, principal: Principal { console: None } }),
                    Err(err) if !super::super::win_native::is_not_found_or_path_err(&err) => return Err(err),
                    Err(_) => {}
                }
            }
            let token = super::super::win_native::persistent_console_token()
                .ok_or_else(|| denied("restricted root unavailable under authorized user"))?;
            let principal = Principal { console: Some(token) };
            let file = principal.run(|| bind_path(path))?;
            Ok(Self { file, principal })
        }
        pub fn file(&self) -> &File { &self.file }
        pub fn run<T>(&self, op: impl FnOnce() -> io::Result<T>) -> io::Result<T> { self.principal.run(op) }
    }
    fn bind_path(configured: &Path) -> io::Result<File> {
        // Only the administrator/user-selected root is ambient. Resolve aliases at bind time,
        // then open via a volume/share root plus one literal no-reparse component at a time.
        use std::path::Component;
        let canonical = std::fs::canonicalize(configured)?;
        let mut iter = canonical.components();
        let prefix = match iter.next() { Some(Component::Prefix(p)) => p.as_os_str(), _ => return Err(invalid("restricted absolute root required")) };
        if !matches!(iter.next(), Some(Component::RootDir)) { return Err(invalid("restricted absolute root required")); }
        let mut volume = PathBuf::from(prefix);
        volume.push("\\");
        let mut directory = std::fs::OpenOptions::new()
            .access_mode(DIR_ACCESS)
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            .open(volume)?;
        verify(&directory, Some(true))?;
        // Keep traversed parents during the bind, then retain the selected capability itself.
        let mut anchors = Vec::new();
        for c in iter {
            let Component::Normal(name) = c else { return Err(invalid("restricted invalid root component")); };
            let name = name.to_str().ok_or_else(|| invalid("restricted invalid root name"))?;
            let next = open_dir(&directory, name)?;
            anchors.push(directory);
            directory = next;
        }
        Ok(directory)
    }
    pub fn open_dir(parent: &File, name: &str) -> io::Result<File> {
        relative(parent, name, DIR_ACCESS, SHARE_READ_WRITE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, Some(true))
    }
    pub fn create_dir(parent: &File, name: &str) -> io::Result<()> {
        // FILE_CREATE never opens an existing object. Do not rely on the unlisted
        // FILE_DIRECTORY_FILE|FILE_OPEN_REPARSE_POINT option combination.
        relative(parent, name, DIR_ACCESS, SHARE_READ_WRITE, FILE_CREATE, FILE_DIRECTORY_FILE, Some(true)).map(drop)
    }
    pub fn open_file(parent: &File, name: &str, read: bool, regular: bool) -> io::Result<File> {
        let access = FILE_READ_ATTRIBUTES | if read { FILE_READ_DATA } else { 0 };
        relative(parent, name, access, SHARE_READ_WRITE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, if regular { Some(false) } else { None })
    }
    pub fn check_target(parent: &File, name: &str) -> io::Result<()> {
        match open_file(parent, name, false, true) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
    pub fn open_write(parent: &File, name: &str) -> io::Result<File> {
        // FILE_OPEN_IF does not truncate an existing object; verify before writes.
        relative(parent, name, FILE_READ_DATA|FILE_WRITE_DATA|FILE_APPEND_DATA|FILE_READ_ATTRIBUTES|FILE_WRITE_ATTRIBUTES,
            FILE_SHARE_READ, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT, Some(false))
    }
    pub fn free_bytes(parent: &File) -> Option<u64> {
        let mut info = FsFullSizeInfo { total:0, caller_available:0, actual_available:0, sectors_per_unit:0, bytes_per_sector:0 };
        let mut iosb = IoStatusBlock { status:0, information:0 };
        let status = unsafe { NtQueryVolumeInformationFile(parent.as_raw_handle(), &mut iosb, (&mut info as *mut FsFullSizeInfo).cast(), std::mem::size_of_val(&info) as u32, 7) };
        if status != 0 || (iosb.status as i32) < 0 || info.caller_available < 0 { return None; }
        Some((info.caller_available as u64).saturating_mul(info.sectors_per_unit as u64).saturating_mul(info.bytes_per_sector as u64))
    }
    pub fn list(dir: &File) -> io::Result<EnumeratedDir> {
        verify(dir, Some(true))?;
        let mut entries = Vec::new();
        let mut skipped = 0u32;
        let mut buf = vec![0u64; 8192];
        let total = buf.len() * std::mem::size_of::<u64>();
        let head = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
        let mut first = true;
        loop {
            buf.fill(0);
            let class = if first { FileIdBothDirectoryRestartInfo } else { FileIdBothDirectoryInfo };
            first = false;
            if let Err(e) = unsafe { GetFileInformationByHandleEx(h(dir), class, buf.as_mut_ptr().cast(), total as u32) } {
                let e = win_err(e);
                if matches!(e.raw_os_error(), Some(2|18)) { break; }
                return Err(e);
            }
            let base = buf.as_ptr().cast::<u8>();
            let mut offset = 0usize;
            loop {
                if offset.checked_add(std::mem::size_of::<FILE_ID_BOTH_DIR_INFO>()).is_none_or(|n| n > total) {
                    return Err(invalid("invalid directory information"));
                }
                let info = unsafe { std::ptr::read_unaligned(base.add(offset).cast::<FILE_ID_BOTH_DIR_INFO>()) };
                let bytes = info.FileNameLength as usize;
                let end = offset.checked_add(head).and_then(|n| n.checked_add(bytes)).ok_or_else(|| invalid("invalid directory entry"))?;
                if bytes == 0 || bytes % 2 != 0 || end > total { return Err(invalid("invalid directory entry length")); }
                let wide = unsafe { std::slice::from_raw_parts(base.add(offset + head).cast::<u16>(), bytes/2) };
                match String::from_utf16(wide) {
                    Ok(name) if name == "." || name == ".." => {},
                    Ok(name) if info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
                        && super::components(&name).is_ok_and(|p| p.len()==1 && p[0]==name) => {
                        let is_dir = info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                        // Directory records do not contain hardlink count. Validate regular
                        // leaves without reading their payload and take metadata from the same
                        // verified handle; inaccessible/replaced objects are omitted.
                        if is_dir {
                            entries.push(DirEntryInfo { name, is_dir, size: 0,
                                modified_unix_s: (info.LastWriteTime.max(0) as u64).saturating_sub(116444736000000000) / 10000000 });
                        } else {
                            match open_file(dir, &name, false, true).and_then(|f| f.metadata()) {
                                Ok(meta) => entries.push(DirEntryInfo { name, is_dir, size:meta.len(),
                                    modified_unix_s:meta.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d|d.as_secs()) }),
                                Err(_) => skipped=skipped.saturating_add(1),
                            }
                        }
                    }
                    _ => skipped = skipped.saturating_add(1),
                }
                let step = info.NextEntryOffset as usize;
                if step == 0 { break; }
                if step % 8 != 0 || step < head+bytes || offset.checked_add(step).is_none_or(|n| n >= total) { return Err(invalid("invalid directory entry offset")); }
                offset += step;
            }
        }
        super::super::sort_dir_entries(&mut entries);
        Ok(EnumeratedDir { entries, skipped_count: skipped })
    }
    pub struct Stage { file: File, committed: bool }
    impl Stage {
        pub fn create(parent: &File, name: &str) -> io::Result<Self> {
            let file = relative(parent, name, DELETE|FILE_READ_DATA|FILE_WRITE_DATA|FILE_APPEND_DATA|FILE_READ_ATTRIBUTES|FILE_WRITE_ATTRIBUTES,
                FILE_SHARE_READ, FILE_CREATE, FILE_OPEN_REPARSE_POINT, Some(false))?;
            Ok(Self { file, committed:false })
        }
        pub fn file(&self) -> &File { &self.file }
        pub fn commit(&mut self, parent: &File, target: &str) -> io::Result<()> {
            verify(parent, Some(true))?;
            verify(&self.file, Some(false))?;
            let name: Vec<u16> = target.encode_utf16().collect();
            let name_bytes = name.len().checked_mul(2).ok_or_else(|| invalid("rename name too long"))?;
            // Stage was created in this held parent. FileRenameInformation with a
            // simple leaf and NULL RootDirectory is a native SAME-directory rename;
            // no ambient path or second parent resolution exists. On this Windows
            // build the Win32 SetFileInformationByHandle wrapper rejected a non-null
            // RootDirectory (ERROR_INVALID_PARAMETER), so use the native API directly.
            let len = (std::mem::offset_of!(NativeRenameInfo, file_name)+name_bytes).max(std::mem::size_of::<NativeRenameInfo>());
            let mut buf = vec![0usize; len.div_ceil(std::mem::size_of::<usize>())];
            let p = buf.as_mut_ptr().cast::<NativeRenameInfo>();
            let mut iosb=IoStatusBlock {status:0,information:0};
            let status=unsafe {
                (*p).replace_if_exists = 1;
                (*p).root_directory = std::ptr::null_mut();
                (*p).file_name_length = u32::try_from(name_bytes).map_err(|_| invalid("rename name too long"))?;
                std::ptr::copy_nonoverlapping(name.as_ptr(), std::ptr::addr_of_mut!((*p).file_name).cast::<u16>(), name.len());
                NtSetInformationFile(self.file.as_raw_handle(),&mut iosb,p.cast(),len as u32,10)
            };
            if status != 0 || (iosb.status as i32)<0 {
                let bad=if status<0 {status} else if (iosb.status as i32)<0 {iosb.status as i32} else {0xc0000001u32 as i32};
                return Err(io::Error::from_raw_os_error(unsafe{RtlNtStatusToDosError(bad)} as i32));
            }
            self.committed = true;
            Ok(())
        }
        pub fn cleanup(&mut self, _parent: &File) -> io::Result<()> {
            if self.committed { return Ok(()); }
            let info = FILE_DISPOSITION_INFO { DeleteFile: BOOLEAN(1) };
            unsafe { SetFileInformationByHandle(h(&self.file), FileDispositionInfo, (&info as *const FILE_DISPOSITION_INFO).cast(), std::mem::size_of_val(&info) as u32) }.map_err(win_err)
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::os::unix::{fs::{MetadataExt, OpenOptionsExt}, io::{AsRawFd, FromRawFd, IntoRawFd}};

    fn leaf(name: &str) -> io::Result<CString> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
            return Err(invalid("restricted invalid relative component"));
        }
        CString::new(name).map_err(|_| invalid("restricted invalid relative component"))
    }
    fn open_at(parent: &File, name: &CStr, flags: libc::c_int, mode: libc::mode_t) -> io::Result<File> {
        // Linux openat2 strengthens kernel resolution; on platforms without it use
        // exactly one component per O_NOFOLLOW openat (no slash/absolute/parent names).
        #[cfg(target_os = "linux")]
        {
            #[repr(C)]
            struct OpenHow { flags:u64, mode:u64, resolve:u64 }
            let how = OpenHow {
                flags: flags as u64,
                mode: mode as u64,
                // RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS
                resolve: 0x08 | 0x04 | 0x02,
            };
            let fd = unsafe { libc::syscall(libc::SYS_openat2, parent.as_raw_fd(), name.as_ptr(), &how, std::mem::size_of::<OpenHow>()) };
            if fd >= 0 { return Ok(unsafe { File::from_raw_fd(fd as libc::c_int) }); }
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ENOSYS) { return Err(e); }
        }
        // Explicit C variadic integer promotion; Darwin mode_t is narrower than int.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags, mode as libc::c_uint) };
        if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(fd) }) }
    }
    fn ensure_type(file: File, directory: Option<bool>) -> io::Result<File> {
        let meta = file.metadata()?;
        if !meta.is_file() && !meta.is_dir() { return Err(denied("restricted special file rejected")); }
        if meta.is_file() && meta.nlink() != 1 { return Err(denied("restricted multiply linked file rejected")); }
        if directory.is_some_and(|want| want != meta.is_dir()) { return Err(denied("restricted unexpected file type")); }
        Ok(file)
    }

    pub struct Root { file: File }
    impl Root {
        pub fn bind(configured: &Path) -> io::Result<Self> {
            // The configuration path was explicitly selected by the local authority;
            // it is not a remote request. One kernel open binds the actual directory
            // object at that moment, including allowed configuration aliases, without
            // a separate check/reopen interval or demanding read/list access to every
            // ancestor of a platform app sandbox. All subsequent client paths are
            // separately checked, single-component, relative, and no-follow.
            let root = std::fs::OpenOptions::new().read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC).open(configured)?;
            Ok(Self { file: ensure_type(root, Some(true))? })
        }
        pub fn file(&self) -> &File { &self.file }
        pub fn run<T>(&self, op: impl FnOnce() -> io::Result<T>) -> io::Result<T> { op() }
    }

    pub fn open_dir(parent: &File, name: &str) -> io::Result<File> {
        ensure_type(open_at(parent, &leaf(name)?, libc::O_RDONLY|libc::O_DIRECTORY|libc::O_NOFOLLOW|libc::O_CLOEXEC, 0)?, Some(true))
    }
    pub fn create_dir(parent: &File, name: &str) -> io::Result<()> {
        let name = leaf(name)?;
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o777) } == 0 { Ok(()) }
        else { Err(io::Error::last_os_error()) }
    }
    fn stat_at(parent: &File, name: &CStr) -> io::Result<libc::stat> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
        if unsafe { libc::fstatat(parent.as_raw_fd(), name.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            Err(io::Error::last_os_error())
        } else { Ok(unsafe { st.assume_init() }) }
    }
    fn is_regular(st: &libc::stat) -> bool { st.st_mode & libc::S_IFMT == libc::S_IFREG }
    fn is_dir(st: &libc::stat) -> bool { st.st_mode & libc::S_IFMT == libc::S_IFDIR }
    fn precheck(parent: &File, name: &CStr, regular: bool, allow_missing: bool) -> io::Result<()> {
        match stat_at(parent, name) {
            Ok(st) if (is_regular(&st) && st.st_nlink == 1) || (!regular && is_dir(&st)) => Ok(()),
            Ok(_) => Err(denied("restricted special file or link rejected")),
            Err(e) if allow_missing && e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
    pub fn open_file(parent: &File, name: &str, read: bool, regular: bool) -> io::Result<File> {
        let name = leaf(name)?;
        precheck(parent, &name, regular, false)?;
        let mut flags = libc::O_RDONLY | libc::O_NONBLOCK;
        if !read {
            #[cfg(any(target_os="linux",target_os="android"))]
            { flags = libc::O_PATH; }
            #[cfg(any(target_os="macos",target_os="ios"))]
            { flags = libc::O_EVTONLY; }
        }
        flags |= libc::O_NOFOLLOW|libc::O_CLOEXEC;
        ensure_type(open_at(parent, &name, flags, 0)?, if regular { Some(false) } else { None })
    }
    pub fn check_target(parent: &File, name: &str) -> io::Result<()> {
        precheck(parent, &leaf(name)?, true, true)
    }
    pub fn open_write(parent: &File, name: &str) -> io::Result<File> {
        let name = leaf(name)?;
        precheck(parent, &name, true, true)?;
        // Never truncate before the returned object is verified.
        ensure_type(open_at(parent, &name, libc::O_RDWR|libc::O_CREAT|libc::O_NOFOLLOW|libc::O_CLOEXEC|libc::O_NONBLOCK, 0o666)?, Some(false))
    }
    pub fn free_bytes(parent: &File) -> Option<u64> {
        let mut v = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
        if unsafe { libc::fstatvfs(parent.as_raw_fd(), v.as_mut_ptr()) } != 0 { return None; }
        let v = unsafe { v.assume_init() };
        Some((v.f_bavail as u64).saturating_mul(v.f_frsize as u64))
    }
    fn reset_errno() {
        #[cfg(target_os="linux")] unsafe { *libc::__errno_location() = 0; }
        #[cfg(target_os="android")] unsafe { *libc::__errno() = 0; }
        #[cfg(any(target_os="macos",target_os="ios"))] unsafe { *libc::__error() = 0; }
    }
    struct DirStream(*mut libc::DIR);
    impl Drop for DirStream {
        fn drop(&mut self) { unsafe { libc::closedir(self.0); } }
    }
    pub fn list(dir: &File) -> io::Result<EnumeratedDir> {
        // Open a fresh directory stream on the retained object. dup/fdopendir shares
        // offset with root; list_lock in FileRootBinding serializes and rewinddir resets it.
        let fd = dir.try_clone()?.into_raw_fd();
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let err=io::Error::last_os_error(); unsafe { libc::close(fd); } return Err(err);
        }
        let stream = DirStream(stream);
        unsafe { libc::rewinddir(stream.0); }
        let mut entries = Vec::new();
        let mut skipped = 0u32;
        loop {
            reset_errno();
            let ent = unsafe { libc::readdir(stream.0) };
            if ent.is_null() {
                let e = io::Error::last_os_error();
                if e.raw_os_error().unwrap_or(0) != 0 { return Err(e); }
                break;
            }
            let name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            let n = match name.to_str() {
                Ok(".")|Ok("..") => continue,
                Ok(n) if super::components(n).is_ok_and(|p| p.len()==1 && p[0]==n) => n,
                _ => { skipped=skipped.saturating_add(1); continue; }
            };
            match stat_at(dir, name) {
                Ok(st) if (is_regular(&st) && st.st_nlink == 1) || is_dir(&st) => {
                    let d = is_dir(&st);
                    entries.push(DirEntryInfo { name:n.to_string(), is_dir:d, size:if d {0} else {st.st_size.max(0) as u64}, modified_unix_s:st.st_mtime.max(0) as u64 });
                }
                _ => skipped=skipped.saturating_add(1),
            }
        }
        super::super::sort_dir_entries(&mut entries);
        Ok(EnumeratedDir { entries, skipped_count:skipped })
    }

    fn same_object(file: &File, parent: &File, name: &CStr, directory: bool) -> io::Result<bool> {
        let m = file.metadata()?;
        let s = stat_at(parent, name)?;
        Ok(m.dev() == s.st_dev as u64 && m.ino() == s.st_ino as u64
            && if directory {is_dir(&s)} else {is_regular(&s) && s.st_nlink == 1 && m.nlink() == 1})
    }
    fn unlink_at(parent: &File, name: &CStr, flags: libc::c_int) -> io::Result<()> {
        if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } == 0 {Ok(())}
        else { Err(io::Error::last_os_error()) }
    }

    /// POSIX has no general rename-by-source-file-handle primitive. Place the staged
    /// regular file in an exclusive 0700 directory, retaining that directory's FD.
    /// A different-UID process with access to the original parent cannot substitute
    /// the source leaf. Same-UID/admin mutation is outside a pathname sandbox's guarantees.
    pub struct Stage { dir: File, file: File, name: CString, committed: bool }
    impl Stage {
        pub fn create(parent: &File, name: &str) -> io::Result<Self> {
            let name = leaf(name)?;
            if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 { return Err(io::Error::last_os_error()); }
            // Do not delete a possibly replaced name if opening this new directory fails.
            let dir = ensure_type(open_at(parent, &name, libc::O_RDONLY|libc::O_DIRECTORY|libc::O_NOFOLLOW|libc::O_CLOEXEC, 0)?, Some(true))?;
            let meta = dir.metadata()?;
            if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
                return Err(denied("restricted staging directory permissions invalid"));
            }
            let payload = c"payload";
            let file = match open_at(&dir, payload, libc::O_RDWR|libc::O_CREAT|libc::O_EXCL|libc::O_NOFOLLOW|libc::O_CLOEXEC, 0o666)
                .and_then(|f| ensure_type(f,Some(false))) {
                Ok(f) => f,
                Err(e) => {
                    if same_object(&dir,parent,&name,true).unwrap_or(false) {
                        let _=unlink_at(parent,&name,libc::AT_REMOVEDIR);
                    }
                    return Err(e);
                }
            };
            Ok(Self { dir, file, name, committed:false })
        }
        pub fn file(&self) -> &File { &self.file }
        pub fn commit(&mut self, parent: &File, target: &str) -> io::Result<()> {
            if !same_object(&self.file,&self.dir,c"payload",false)? {
                return Err(denied("restricted staging identity changed"));
            }
            let target = leaf(target)?;
            if unsafe { libc::renameat(self.dir.as_raw_fd(), c"payload".as_ptr(), parent.as_raw_fd(), target.as_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            self.committed = true;
            // Parent sync follows successful atomic rename. Failure cannot undo the
            // completed replacement; do not falsely claim it was never committed.
            if let Err(e)=parent.sync_all(){tracing::warn!(kind=?e.kind(),"restricted committed file parent sync unavailable");}
            Ok(())
        }
        pub fn cleanup(&mut self, parent: &File) -> io::Result<()> {
            if !self.committed {
                if same_object(&self.file,&self.dir,c"payload",false)? {
                    unlink_at(&self.dir,c"payload",0)?;
                } else { return Err(denied("restricted staging identity changed")); }
            }
            // Non-recursive only, and never follow a new link at the old stage name.
            if same_object(&self.dir,parent,&self.name,true).unwrap_or(false) {
                unlink_at(parent,&self.name,libc::AT_REMOVEDIR)?;
            }
            Ok(())
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    struct Fixture { base: PathBuf, root: PathBuf, outside: PathBuf }
    impl Fixture {
        fn new() -> Self {
            let base=std::env::temp_dir().join(format!("qlink-scoped-test-{}",stage_name()));
            let root=base.join("authorized-root");
            let outside=base.join("outside-synthetic-only");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("marker.txt"),b"OUTSIDE_SYNTHETIC_UNCHANGED").unwrap();
            // Keep the tiny synthetic fixtures rather than recursively removing a test junction.
            Self {base,root,outside}
        }
        fn binding(&self) -> FileRootBinding {
            let b=FileRootBinding::bind(self.root.clone());
            assert!(b.is_ready(),"actual root capability not bound: {:?}",platform::Root::bind(&self.root).err());
            b
        }
        fn unchanged_outside(&self) {
            assert_eq!(std::fs::read(self.outside.join("marker.txt")).unwrap(),b"OUTSIDE_SYNTHETIC_UNCHANGED");
            assert_eq!(std::fs::read_dir(&self.outside).unwrap().count(),1,"no external staging/create/remove");
        }
    }
    #[cfg(windows)]
    fn link_dir(link: &Path, target: &Path) {
        // Fixture paths are generated locally in temp_dir, no user-supplied shell syntax.
        let o=std::process::Command::new("cmd").args(["/C","mklink","/J"])
            .arg(link).arg(target).output().unwrap();
        assert!(o.status.success(),"actual NTFS fixture junction creation failed");
    }
    #[cfg(unix)]
    fn link_dir(link: &Path, target: &Path) { std::os::unix::fs::symlink(target,link).unwrap(); }

    fn read_scoped(binding: &FileRootBinding, path: &str) -> Vec<u8> {
        let mut f=binding.download(path).unwrap();
        let mut v=Vec::new();
        f.file.read_to_end(&mut v).unwrap();
        v
    }

    #[test]
    fn restricted_root_leaf_rules_and_denied_binding() {
        let f=Fixture::new();
        let b=f.binding();
        std::fs::write(f.root.join("合法.txt"),b"OK").unwrap();
        for path in ["","/","\\",".","/./"] {
            let (display,listing)=b.list(path).unwrap();
            assert_eq!(display,"/");
            assert!(listing.entries.iter().any(|e| e.name=="合法.txt"));
            assert!(b.metadata_file(path,false).unwrap().file.metadata().unwrap().is_dir());
            assert!(b.download(path).is_err());
            assert!(b.upload(path,true,20,||true).is_err());
            assert!(b.upload(path,false,20,||true).is_err());
        }
        for path in ["../marker.txt","..\\marker.txt","//host/share","\\\\host\\share","C:","C:\\foo","sub/C:/file","sub/file:ads","%2e%2e/file","CON","NUL.txt","sub/../file","\0"] {
            assert!(b.list(path).is_err(),"{path:?}");
            assert!(b.metadata_file(path,false).is_err(),"{path:?}");
            assert!(b.download(path).is_err(),"{path:?}");
            assert!(b.upload(path,true,20,||true).is_err(),"{path:?}");
        }
        let missing=FileRootBinding::bind(f.root.join("not-present"));
        assert!(!missing.is_ready());
        assert!(missing.list("/").is_err());
        assert!(missing.download("合法.txt").is_err());
        assert!(missing.upload("new",true,1,||true).is_err());
        f.unchanged_outside();
        assert_eq!(std::fs::read_dir(&f.base).unwrap().count(),2,"root upload cannot create a sibling stage");
        assert_eq!(read_scoped(&b,"合法.txt"),b"OK");
    }

    #[test]
    fn root_configuration_binding_never_silently_retargets() {
        let f=Fixture::new();
        std::fs::write(f.root.join("marker.txt"),b"INSIDE_ROOT").unwrap();
        let b=f.binding();
        let moved=f.base.join("moved-authorized-root");
        #[cfg(windows)]
        {
            assert!(std::fs::rename(&f.root,&moved).is_err(),"bound directory must not share delete");
            assert_eq!(read_scoped(&b,"marker.txt"),b"INSIDE_ROOT");
        }
        #[cfg(unix)]
        {
            std::fs::rename(&f.root,&moved).unwrap();
            link_dir(&f.root,&f.outside);
            assert_eq!(read_scoped(&b,"marker.txt"),b"INSIDE_ROOT");
        }
        f.unchanged_outside();
    }

    #[test]
    fn trusted_root_alias_binds_selected_directory_once() {
        let f=Fixture::new();
        std::fs::write(f.root.join("marker.txt"),b"INSIDE_SELECTED").unwrap();
        let alias=f.base.join("local-approved-root-alias");
        link_dir(&alias,&f.root);
        let b=FileRootBinding::bind(alias.clone());
        assert!(b.is_ready());
        assert_eq!(read_scoped(&b,"marker.txt"),b"INSIDE_SELECTED");
        std::fs::rename(&alias,f.base.join("previous-local-root-alias")).unwrap();
        link_dir(&alias,&f.outside);
        assert_eq!(read_scoped(&b,"marker.txt"),b"INSIDE_SELECTED");
        let denied=FileRootBinding::bind(f.root.join("marker.txt"));
        assert!(!denied.is_ready(),"a regular file is never a root directory capability");
        f.unchanged_outside();
    }

    #[test]
    fn reparse_replacement_before_operation_denies_all_restricted_io() {
        let f=Fixture::new();
        let child=f.root.join("child");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(child.join("marker.txt"),b"INSIDE").unwrap();
        let b=f.binding();
        assert_eq!(read_scoped(&b,"child/marker.txt"),b"INSIDE");
        std::fs::rename(&child,f.root.join("child-original")).unwrap();
        link_dir(&child,&f.outside);
        assert!(b.list("child").is_err(),"list must not enumerate outside");
        assert!(b.metadata_file("child/marker.txt",false).is_err(),"stat must not read outside metadata");
        assert!(b.metadata_file("child/marker.txt",true).is_err(),"stat prefix must not read outside");
        assert!(b.download("child/marker.txt").is_err());
        assert!(b.upload("child/marker.txt",true,6,||true).is_err(),"fresh upload/rename cannot cross");
        assert!(b.upload("child/marker.txt",false,6,||true).is_err(),"resume cannot cross");
        assert!(b.upload("child/new-dir/marker.txt",true,6,||true).is_err(),"mkdir cannot cross");
        let (_,listing)=b.list("/").unwrap();
        assert!(!listing.entries.iter().any(|e| e.name=="child"));
        assert!(listing.skipped_count>0);
        assert_eq!(std::fs::read(f.root.join("child-original/marker.txt")).unwrap(),b"INSIDE");
        f.unchanged_outside();
    }

    #[test]
    fn held_parent_and_open_file_identity_do_not_reopen_paths() {
        let f=Fixture::new();
        let child=f.root.join("child");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(child.join("marker.txt"),b"ORIGINAL_INSIDE").unwrap();
        let b=f.binding();
        let dirs=b.directories(&["child".to_string()],false,&||true).unwrap();
        let parent=dirs.last().unwrap();
        let mut opened=b.metadata_file("child/marker.txt",true).unwrap();
        #[cfg(windows)]
        {
            assert!(std::fs::rename(&child,f.root.join("moved-child")).is_err());
            assert!(std::fs::rename(child.join("marker.txt"),child.join("other.txt")).is_err());
        }
        #[cfg(unix)]
        {
            std::fs::rename(&child,f.root.join("moved-child")).unwrap();
            link_dir(&child,&f.outside);
            std::fs::rename(f.root.join("moved-child/marker.txt"),f.root.join("moved-child/previous.txt")).unwrap();
            std::fs::write(f.root.join("moved-child/marker.txt"),b"NEW_INSIDE").unwrap();
        }
        let mut data=Vec::new();
        opened.file.read_to_end(&mut data).unwrap();
        assert_eq!(data,b"ORIGINAL_INSIDE","same handle for stat prefix/read");
        let mut from_parent=platform::open_file(parent,"marker.txt",true,true).unwrap();
        let mut data=Vec::new();
        from_parent.read_to_end(&mut data).unwrap();
        #[cfg(windows)] assert_eq!(data,b"ORIGINAL_INSIDE");
        #[cfg(unix)] assert_eq!(data,b"NEW_INSIDE");
        f.unchanged_outside();
    }

    #[test]
    fn stage_commit_and_cleanup_preserve_original_and_resume() {
        let f=Fixture::new();
        let b=f.binding();
        let target=f.root.join("target.txt");
        std::fs::write(&target,b"OLD_ORIGINAL").unwrap();
        {
            let (mut file,mut upload)=b.upload("target.txt",true,9,||true).unwrap();
            file.write_all(b"NEW_BYTES").unwrap(); file.sync_all().unwrap(); drop(file);
            assert!(upload.commit(||false).is_err(),"revocation must block rename");
        }
        assert_eq!(std::fs::read(&target).unwrap(),b"OLD_ORIGINAL");
        {
            let (mut file,_upload)=b.upload("target.txt",true,7,||true).unwrap();
            file.write_all(b"PARTIAL").unwrap(); drop(file); // cancellation/EOF, no commit
        }
        assert_eq!(std::fs::read(&target).unwrap(),b"OLD_ORIGINAL");
        {
            let (mut file,mut upload)=b.upload("target.txt",true,9,||true).unwrap();
            file.write_all(b"NEW_BYTES").unwrap(); file.sync_all().unwrap(); drop(file);
            upload.commit(||true).unwrap();
        }
        assert_eq!(std::fs::read(&target).unwrap(),b"NEW_BYTES");
        {
            let (mut file,_upload)=b.upload("target.txt",false,2,||true).unwrap();
            file.seek(SeekFrom::Start(4)).unwrap();
            file.write_all(b"XX").unwrap(); file.sync_all().unwrap();
        }
        assert_eq!(read_scoped(&b,"target.txt"),b"NEW_XXTES");
        let stage_count=std::fs::read_dir(&f.root).unwrap().filter(|e|e.as_ref().unwrap().file_name().to_string_lossy().starts_with(".qlink-part-")).count();
        assert_eq!(stage_count,0,"verified stage cleanup");
        f.unchanged_outside();
    }

    #[test]
    fn stage_name_collision_and_revoked_mkdir_do_not_touch_files() {
        let f=Fixture::new();
        let b=f.binding();
        std::fs::write(f.root.join("same-stage"),b"DO_NOT_TRUNCATE").unwrap();
        let root=b.root().unwrap();
        assert!(platform::Stage::create(root.file(),"same-stage").is_err());
        assert_eq!(std::fs::read(f.root.join("same-stage")).unwrap(),b"DO_NOT_TRUNCATE");
        assert!(b.upload("missing/new.txt",true,1,||false).is_err());
        assert!(!f.root.join("missing").exists(),"revoked permission cannot create missing parent");
        f.unchanged_outside();
    }

    #[test]
    fn long_unicode_nested_paths_and_file_metadata_roundtrip() {
        let f=Fixture::new();
        let b=f.binding();
        let parts=(0..16).map(|i|format!("long-directory-{:02}-中文",i)).collect::<Vec<_>>();
        let rel=parts.join("/");
        assert!(rel.len()>260);
        let path=format!("{rel}/测试文件.bin");
        {
            let (mut file,mut upload)=b.upload(&path,true,4,||true).unwrap();
            file.write_all(b"DATA").unwrap(); file.sync_all().unwrap(); drop(file);
            upload.commit(||true).unwrap();
        }
        assert_eq!(read_scoped(&b,&path),b"DATA");
        let (virtual_path,listed)=b.list(&rel).unwrap();
        assert_eq!(virtual_path,format!("/{rel}"));
        assert_eq!(listed.entries.len(),1);
        assert_eq!(listed.entries[0].name,"测试文件.bin");
        let opened=b.metadata_file(&path,false).unwrap();
        assert_eq!(opened.file.metadata().unwrap().len(),4);
        f.unchanged_outside();
    }

    #[test]
    fn internal_stage_is_private_during_parallel_requests() {
        let f=Fixture::new();
        let b=f.binding();
        let (mut data,mut upload)=b.upload("target.bin",true,4,||true).unwrap();
        data.write_all(b"DATA").unwrap(); data.sync_all().unwrap();
        let stage=std::fs::read_dir(&f.root).unwrap().map(|e|e.unwrap().file_name().to_string_lossy().to_string())
            .find(|n|is_internal_stage_component(n)).expect("actual stage object exists until commit");
        let parallel=b.clone();
        assert!(!parallel.list("/").unwrap().1.entries.iter().any(|e|e.name==stage));
        for path in [stage.clone(),stage.to_ascii_uppercase(),format!("{stage}/payload")] {
            assert!(parallel.list(&path).is_err());
            assert!(parallel.metadata_file(&path,false).is_err());
            assert!(parallel.download(&path).is_err());
            assert!(parallel.upload(&path,true,1,||true).is_err());
            assert!(parallel.upload(&path,false,1,||true).is_err());
        }
        std::fs::write(f.root.join(".qlink-part-report.txt"),b"ordinary").unwrap();
        assert_eq!(read_scoped(&parallel,".qlink-part-report.txt"),b"ordinary");
        drop(data);
        upload.commit(||true).unwrap();
        drop(upload); // production commit worker releases stage/parent handles before reply
        assert_eq!(read_scoped(&parallel,"target.bin"),b"DATA");
        f.unchanged_outside();
    }

    #[test]
    fn hardlinked_external_inode_cannot_be_listed_read_or_written() {
        let f=Fixture::new();
        let b=f.binding();
        std::fs::hard_link(f.outside.join("marker.txt"),f.root.join("alias.txt")).unwrap();
        let (_,listing)=b.list("/").unwrap();
        assert!(!listing.entries.iter().any(|e|e.name=="alias.txt"));
        assert!(listing.skipped_count>0);
        assert!(b.metadata_file("alias.txt",false).is_err());
        assert!(b.metadata_file("alias.txt",true).is_err());
        assert!(b.download("alias.txt").is_err());
        assert!(b.upload("alias.txt",true,2,||true).is_err());
        assert!(b.upload("alias.txt",false,2,||true).is_err());
        f.unchanged_outside();
    }

    #[test]
    fn persistent_context_failed_or_mismatched_binding_does_not_fall_back() {
        let f=Fixture::new();
        let mut ctx=crate::ToolHostContext::default();
        assert!(ctx.file_scope_for_request().is_none());
        ctx.file_root=Some(f.root.clone());
        assert!(!ctx.file_scope_for_request().unwrap().is_ready(),"path alone is never authorization");
        let mut ctx=crate::ToolHostContext::default().with_file_root(f.root.clone());
        assert!(ctx.file_scope_for_request().unwrap().is_ready());
        ctx.file_root=Some(f.outside.clone());
        assert!(!ctx.file_scope_for_request().unwrap().is_ready());
        let ctx=crate::ToolHostContext::default().with_file_root(f.root.join("absent"));
        assert!(!ctx.file_scope_for_request().unwrap().is_ready());
    }
}