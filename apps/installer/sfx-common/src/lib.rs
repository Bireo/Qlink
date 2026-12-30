use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::Duration;

pub const SFX_MAGIC: &[u8; 8] = b"QLNKSFX1";
pub const SFX_FOOTER_LEN: u64 = 56;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SfxMeta {
    pub version: String,
    pub app_uncompressed_bytes: u64,
    pub app_sha256: String,
    pub is_uninstaller: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct SfxFooter {
    pub boot_offset: u64,
    pub boot_len: u64,
    pub app_offset: u64,
    pub app_len: u64,
    pub meta_offset: u64,
    pub meta_len: u64,
}

impl SfxFooter {
    pub fn to_bytes(&self) -> [u8; 56] {
        let mut buf = [0u8; 56];
        buf[0..8].copy_from_slice(&self.boot_offset.to_le_bytes());
        buf[8..16].copy_from_slice(&self.boot_len.to_le_bytes());
        buf[16..24].copy_from_slice(&self.app_offset.to_le_bytes());
        buf[24..32].copy_from_slice(&self.app_len.to_le_bytes());
        buf[32..40].copy_from_slice(&self.meta_offset.to_le_bytes());
        buf[40..48].copy_from_slice(&self.meta_len.to_le_bytes());
        buf[48..56].copy_from_slice(SFX_MAGIC);
        buf
    }

    pub fn from_bytes(buf: &[u8; 56]) -> Result<Self, String> {
        if &buf[48..56] != SFX_MAGIC {
            return Err("安装包格式校验失败（缺少 QLNKSFX1 签名）".into());
        }
        let read_u64 = |range: std::ops::Range<usize>| -> u64 {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&buf[range]);
            u64::from_le_bytes(arr)
        };
        Ok(Self {
            boot_offset: read_u64(0..8),
            boot_len: read_u64(8..16),
            app_offset: read_u64(16..24),
            app_len: read_u64(24..32),
            meta_offset: read_u64(32..40),
            meta_len: read_u64(40..48),
        })
    }
}

pub fn read_footer_and_meta(exe_path: &Path) -> Result<(SfxFooter, SfxMeta), String> {
    let mut f = File::open(exe_path).map_err(|e| format!("无法打开安装包文件: {e}"))?;
    let total_len = f
        .metadata()
        .map_err(|e| format!("读取安装包信息失败: {e}"))?
        .len();
    if total_len < SFX_FOOTER_LEN {
        return Err("安装包文件不完整".into());
    }
    f.seek(SeekFrom::End(-(SFX_FOOTER_LEN as i64)))
        .map_err(|e| format!("读取安装包尾标失败: {e}"))?;
    let mut raw = [0u8; 56];
    f.read_exact(&mut raw)
        .map_err(|e| format!("读取安装包尾标失败: {e}"))?;
    let footer = SfxFooter::from_bytes(&raw)?;

    let end_limit = total_len - SFX_FOOTER_LEN;
    for (off, len, label) in [
        (footer.boot_offset, footer.boot_len, "boot"),
        (footer.app_offset, footer.app_len, "app"),
        (footer.meta_offset, footer.meta_len, "meta"),
    ] {
        let end = off
            .checked_add(len)
            .ok_or_else(|| format!("安装包段偏移溢出 ({label})"))?;
        if end > end_limit {
            return Err(format!("安装包段长度越界 ({label})"));
        }
    }

    f.seek(SeekFrom::Start(footer.meta_offset))
        .map_err(|e| format!("读取安装包元数据失败: {e}"))?;
    let mut meta_buf = vec![0u8; footer.meta_len as usize];
    f.read_exact(&mut meta_buf)
        .map_err(|e| format!("读取安装包元数据失败: {e}"))?;
    let meta: SfxMeta =
        serde_json::from_slice(&meta_buf).map_err(|e| format!("解析安装包元数据失败: {e}"))?;
    Ok((footer, meta))
}

pub fn sanitize_tar_rel_path(raw: &Path) -> Result<PathBuf, String> {
    let mut clean = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("非法归档路径: {}", raw.display()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("空的归档路径".into());
    }
    Ok(clean)
}

fn create_file_with_retry(dest: &Path) -> io::Result<File> {
    let mut last_err = None;
    for attempt in 0..24 {
        match File::create(dest) {
            Ok(f) => return Ok(f),
            Err(e) => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(if attempt < 8 { 80 } else { 150 }));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("创建目标文件失败")))
}

pub fn extract_tar_gz_section<F>(
    exe_path: &Path,
    offset: u64,
    len: u64,
    expected_sha256: Option<&str>,
    dest_dir: &Path,
    total_uncompressed_hint: u64,
    mut on_progress: F,
) -> Result<Vec<String>, String>
where
    F: FnMut(u64, u64, &str),
{
    if len == 0 {
        return Err("安装包未包含应用程序数据".into());
    }
    let mut f = File::open(exe_path).map_err(|e| format!("无法打开安装包: {e}"))?;
    f.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("定位数据段失败: {e}"))?;
    let mut compressed = vec![0u8; len as usize];
    f.read_exact(&mut compressed)
        .map_err(|e| format!("读取压缩数据失败: {e}"))?;

    if let Some(exp) = expected_sha256.map(str::trim).filter(|s| s.len() == 64) {
        let actual = hex::encode(Sha256::digest(&compressed));
        if !actual.eq_ignore_ascii_case(exp) {
            return Err("安装包内部数据 SHA-256 校验失败，文件可能已损坏".into());
        }
    }

    fs::create_dir_all(dest_dir).map_err(|e| format!("创建目标目录失败: {e}"))?;
    let decoder = GzDecoder::new(&compressed[..]);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| format!("解析压缩归档失败: {e}"))?;

    let mut extracted_bytes: u64 = 0;
    let mut files = Vec::new();
    let mut buf = [0u8; 64 * 1024];

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("读取归档条目失败: {e}"))?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|e| format!("读取归档路径失败: {e}"))?
            .into_owned();
        let rel = sanitize_tar_rel_path(&raw_path)?;
        let out_path = dest_dir.join(&rel);

        if entry_type.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| format!("创建目录失败: {e}"))?;
            continue;
        }
        if !entry_type.is_file() {
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建子目录失败: {e}"))?;
        }
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let mut out_file = create_file_with_retry(&out_path)
            .map_err(|e| format!("写入文件 {} 失败（可能被占用）: {e}", rel_str))?;

        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("解压文件 {} 失败: {e}", rel_str))?;
            if n == 0 {
                break;
            }
            out_file
                .write_all(&buf[..n])
                .map_err(|e| format!("写入文件 {} 失败: {e}", rel_str))?;
            extracted_bytes = extracted_bytes.saturating_add(n as u64);
            on_progress(extracted_bytes, total_uncompressed_hint.max(extracted_bytes), &rel_str);
        }
        out_file
            .flush()
            .map_err(|e| format!("刷新文件 {} 失败: {e}", rel_str))?;
        files.push(rel_str);
    }

    Ok(files)
}

/// Builds a lightweight standalone `uninstall.exe` directly from a full setup exe by keeping
/// `[stub + boot.tar.gz]` and writing a minimal `is_uninstaller: true` metadata footer.
pub fn write_uninstaller_from_setup(
    setup_exe_path: &Path,
    dest_uninstaller_path: &Path,
) -> Result<(), String> {
    let (footer, meta) = read_footer_and_meta(setup_exe_path)?;
    let prefix_len = footer
        .boot_offset
        .checked_add(footer.boot_len)
        .ok_or_else(|| "安装包偏移无效".to_string())?;

    let mut src = File::open(setup_exe_path).map_err(|e| format!("打开安装包失败: {e}"))?;
    let mut dst = create_file_with_retry(dest_uninstaller_path)
        .map_err(|e| format!("创建卸载程序失败: {e}"))?;

    let mut remaining = prefix_len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        src.read_exact(&mut buf[..want])
            .map_err(|e| format!("复制卸载程序内核失败: {e}"))?;
        dst.write_all(&buf[..want])
            .map_err(|e| format!("写入卸载程序内核失败: {e}"))?;
        remaining -= want as u64;
    }

    let uninst_meta = SfxMeta {
        version: meta.version,
        app_uncompressed_bytes: 0,
        app_sha256: String::new(),
        is_uninstaller: true,
    };
    let meta_bytes =
        serde_json::to_vec(&uninst_meta).map_err(|e| format!("序列化卸载元数据失败: {e}"))?;
    let meta_offset = prefix_len;
    dst.write_all(&meta_bytes)
        .map_err(|e| format!("写入卸载元数据失败: {e}"))?;

    let uninst_footer = SfxFooter {
        boot_offset: footer.boot_offset,
        boot_len: footer.boot_len,
        app_offset: prefix_len,
        app_len: 0,
        meta_offset,
        meta_len: meta_bytes.len() as u64,
    };
    dst.write_all(&uninst_footer.to_bytes())
        .map_err(|e| format!("写入卸载程序尾标失败: {e}"))?;
    dst.flush()
        .map_err(|e| format!("刷新卸载程序失败: {e}"))?;
    Ok(())
}

/// Packs `(archive_rel_path, source_file_path)` pairs into a `.tar.gz` byte vector and returns
/// `(compressed_bytes, uncompressed_total_bytes, sha256_hex)`.
pub fn pack_files_to_tar_gz(items: &[(String, PathBuf)]) -> Result<(Vec<u8>, u64, String), String> {
    let encoder = GzEncoder::new(Vec::new(), Compression::best());
    let mut builder = tar::Builder::new(encoder);
    let mut total_uncompressed = 0u64;

    for (rel, src_path) in items {
        let meta = fs::metadata(src_path)
            .map_err(|e| format!("找不到待打包文件 {}: {e}", src_path.display()))?;
        total_uncompressed = total_uncompressed.saturating_add(meta.len());
        let mut f = File::open(src_path)
            .map_err(|e| format!("打开待打包文件 {} 失败: {e}", src_path.display()))?;
        builder
            .append_file(rel, &mut f)
            .map_err(|e| format!("归档文件 {rel} 失败: {e}"))?;
    }

    let encoder = builder
        .into_inner()
        .map_err(|e| format!("完成 tar 归档失败: {e}"))?;
    let compressed = encoder
        .finish()
        .map_err(|e| format!("完成 gzip 压缩失败: {e}"))?;
    let sha256 = hex::encode(Sha256::digest(&compressed));
    Ok((compressed, total_uncompressed, sha256))
}

/// Computes lowercase hex SHA-256 of a file on disk in streaming 64 KiB chunks.
pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("打开校验文件失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取校验文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
