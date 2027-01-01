//! Shared synchronous WinHTTP transport for the Windows host and desktop updater.
//! Requests always enter through GitHub Releases. A CDN is valid only after a
//! redirect from that request. Never log Location or other signed URL parameters.

use crate::update_trust::{
    check_release_bytes, official_windows_asset, release_channel, VerifiedUpdate, MANUAL_UPDATE,
    MAX_UPDATE_BYTES, MIN_UPDATE_BYTES, UPDATE_MANIFEST_URL,
};
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::fs;
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinHttp::*;

const MANIFEST_MAX: u64 = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const DEFAULT_READ_STALL_TIMEOUT: Duration = Duration::from_secs(30);
const CANCELLED: &str = "已取消更新";

fn cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}

fn split_https(url: &str) -> Option<(&str, &str)> {
    if url.len() > MAX_HEADER_BYTES / 2
        || !url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'#'))
    {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if path.len() < 2
        || path.starts_with("//")
        || path
            .split('?')
            .next()?
            .split('/')
            .any(|p| p == "." || p == "..")
    {
        return None;
    }
    Some((host, path))
}

fn redirect_allowed(origin: &str, location: &str) -> bool {
    match split_https(location) {
        Some(("github.com", path)) if origin == UPDATE_MANIFEST_URL => {
            let Some(version) = path
                .strip_prefix("/Bireo/Qlink/releases/download/v")
                .and_then(|s| s.strip_suffix("/update-manifest.json"))
            else {
                return false;
            };
            version.as_bytes().first().is_some_and(u8::is_ascii_digit)
                && release_channel(version).is_some()
        }
        Some(("github.com", _)) => location == origin,
        Some((
            "release-assets.githubusercontent.com"
            | "objects.githubusercontent.com"
            | "github-releases.githubusercontent.com",
            _,
        )) => true,
        _ => false,
    }
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: Created by exactly one successful WinHTTP open, never shared.
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

// Drop the request before its parent handles.
struct Response {
    request: Handle,
    _connection: Handle,
    _session: Handle,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

impl Response {
    fn open(host: &str, path: &str, manifest: bool) -> io::Result<Self> {
        let agent = wide("Qlink-Updater");
        let host = wide(host);
        let path = wide(path);
        let method = wide("GET");
        // SAFETY: All input strings are NUL-terminated and live through each synchronous
        // call. The Windows proxy and TLS defaults remain in effect. No callback or async I/O.
        unsafe {
            let session = Handle::new(WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            ))?;
            let timeout = if manifest { 12_000 } else { 30_000 };
            if WinHttpSetTimeouts(session.0, 6_000, 10_000, 12_000, timeout) == 0 {
                return Err(io::Error::last_os_error());
            }
            let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), 443, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                method.as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            for (option, value) in [
                (
                    WINHTTP_OPTION_REDIRECT_POLICY,
                    WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
                ),
                (WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES),
            ] {
                if WinHttpSetOption(request.0, option, (&value as *const u32).cast(), 4) == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) == 0
                || WinHttpReceiveResponse(request.0, null_mut()) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                request,
                _connection: connection,
                _session: session,
            })
        }
    }

    fn header(&self, query: u32) -> Option<String> {
        let mut buf = vec![0u16; MAX_HEADER_BYTES / 2];
        let mut size = MAX_HEADER_BYTES as u32;
        // SAFETY: WinHTTP receives the exact writable byte capacity. Successful
        // calls report the byte length excluding the terminating wide NUL.
        let ok = unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                query,
                null(),
                buf.as_mut_ptr().cast(),
                &mut size,
                null_mut(),
            )
        };
        if ok == 0 || size % 2 != 0 {
            return None;
        }
        String::from_utf16(buf.get(..size as usize / 2)?).ok()
    }
}

impl Read for Response {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let size = out.len().min(u32::MAX as usize) as u32;
        let mut count = 0;
        // SAFETY: Synchronous read into a live writable slice with a bounded length.
        if unsafe { WinHttpReadData(self.request.0, out.as_mut_ptr().cast(), size, &mut count) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(count as usize)
    }
}

struct Reply<R> {
    status: u16,
    location: Option<String>,
    length: Option<u64>,
    content_type: Option<String>,
    body: R,
}

fn request(host: &str, path: &str, manifest: bool) -> io::Result<Reply<Response>> {
    let body = Response::open(host, path, manifest)?;
    let status = body
        .header(WINHTTP_QUERY_STATUS_CODE)
        .and_then(|s| s.parse().ok())
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(Reply {
        status,
        location: body.header(WINHTTP_QUERY_LOCATION),
        length: body
            .header(WINHTTP_QUERY_CONTENT_LENGTH)
            .and_then(|s| s.parse().ok()),
        content_type: body.header(WINHTTP_QUERY_CONTENT_TYPE),
        body,
    })
}

fn follow<R>(
    origin: &str,
    cancel: &AtomicBool,
    mut get: impl FnMut(&str, &str, bool) -> io::Result<Reply<R>>,
) -> Result<Reply<R>, String> {
    let mut url = origin.to_owned();
    let mut retried = false;
    let mut redirects = 0;
    loop {
        cancelled(cancel)?;
        let (host, path) = split_https(&url).ok_or(MANUAL_UPDATE)?;
        if redirects == 0 && host != "github.com" {
            return Err(MANUAL_UPDATE.into());
        }
        let reply = get(host, path, origin == UPDATE_MANIFEST_URL);
        cancelled(cancel)?;
        if !retried
            && (reply.is_err()
                || matches!(&reply, Ok(r) if matches!(r.status, 408 | 500 | 502..=504)))
        {
            // Refresh an expiring CDN URL by restarting at GitHub. Do not retry
            // partial bodies, publisher validation failures or rate limits.
            drop(reply);
            retried = true;
            redirects = 0;
            url = origin.to_owned();
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let reply = reply.map_err(|_| "无法连接 GitHub 更新源，请检查网络后重试")?;
        match reply.status {
            200 => return Ok(reply),
            301 | 302 | 303 | 307 | 308 if redirects < MAX_REDIRECTS => {
                let mut next = reply.location.ok_or(MANUAL_UPDATE)?;
                if next.starts_with("/Bireo/Qlink/releases/") && host == "github.com" {
                    next.insert_str(0, "https://github.com");
                }
                if next == url || !redirect_allowed(origin, &next) {
                    return Err(MANUAL_UPDATE.into());
                }
                redirects += 1;
                url = next;
            }
            code => return Err(format!("GitHub 更新请求失败 (HTTP {code})")),
        }
    }
}

fn manifest_text<R: Read>(reply: Reply<R>) -> Result<String, String> {
    if reply.length.is_some_and(|n| n == 0 || n > MANIFEST_MAX) {
        return Err(MANUAL_UPDATE.into());
    }
    let mut buf = Vec::new();
    reply
        .body
        .take(MANIFEST_MAX + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "读取更新清单失败")?;
    let size = buf.len() as u64;
    if size == 0 || size > MANIFEST_MAX || reply.length.is_some_and(|n| n != size) {
        return Err(MANUAL_UPDATE.into());
    }
    let body = String::from_utf8(buf).map_err(|_| MANUAL_UPDATE)?;
    if !body.trim_start().starts_with('{') {
        return Err(MANUAL_UPDATE.into());
    }
    Ok(body)
}

pub fn fetch_manifest() -> Result<String, String> {
    manifest_text(follow(
        UPDATE_MANIFEST_URL,
        &AtomicBool::new(false),
        request,
    )?)
}

fn stream_installer<R: Read>(
    reply: Reply<R>,
    writer: &mut impl Write,
    proof: &VerifiedUpdate,
    cancel: &AtomicBool,
    report: impl FnMut(u64, u64),
) -> Result<u64, String> {
    stream_installer_with_stall_timeout(
        reply,
        writer,
        proof,
        cancel,
        DEFAULT_READ_STALL_TIMEOUT,
        report,
    )
}

fn stream_installer_with_stall_timeout<R: Read>(
    mut reply: Reply<R>,
    writer: &mut impl Write,
    proof: &VerifiedUpdate,
    cancel: &AtomicBool,
    stall_timeout: Duration,
    mut report: impl FnMut(u64, u64),
) -> Result<u64, String> {
    if !(MIN_UPDATE_BYTES..=MAX_UPDATE_BYTES).contains(&proof.size)
        || reply.length.is_some_and(|n| n != proof.size)
        || reply.content_type.as_deref().is_some_and(|ct| {
            let lower = ct.to_ascii_lowercase();
            lower.starts_with("text/") || lower.contains("json") || lower.contains("html")
        })
    {
        return Err(MANUAL_UPDATE.into());
    }
    let mut digest = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut received = 0u64;
    let mut last = (Instant::now(), 0u64);
    let mut last_progress = Instant::now();
    let mut speed = 0;
    loop {
        cancelled(cancel)?;
        if last_progress.elapsed() > stall_timeout {
            return Err("下载超时或连接停滞，请重试".into());
        }
        let n = reply.body.read(&mut buf).map_err(|e| {
            if e.raw_os_error() == Some(12002) {
                "下载超时，请检查网络后重试"
            } else {
                "下载中断，请重试"
            }
        })?;
        cancelled(cancel)?;
        if last_progress.elapsed() > stall_timeout {
            return Err("下载超时或连接停滞，请重试".into());
        }
        if n == 0 {
            break;
        }
        last_progress = Instant::now();
        if n as u64 > proof.size - received {
            return Err(MANUAL_UPDATE.into());
        }
        // Validate even if the PE signature arrives split across small reads.
        for (actual, expected) in buf[..n]
            .iter()
            .zip(b"MZ".iter().skip(received.min(2) as usize))
        {
            if actual != expected {
                return Err(MANUAL_UPDATE.into());
            }
        }
        writer
            .write_all(&buf[..n])
            .map_err(|_| "写入更新包失败，请检查可用空间")?;
        digest.update(&buf[..n]);
        received += n as u64;
        let elapsed = last.0.elapsed();
        if elapsed >= Duration::from_millis(200) {
            speed = ((received - last.1) as f64 / elapsed.as_secs_f64()) as u64;
            report(received, speed);
            last = (Instant::now(), received);
        }
    }
    check_release_bytes(proof, received, &hex::encode(digest.finalize()))?;
    writer.flush().map_err(|_| "保存更新包失败")?;
    cancelled(cancel)?;
    report(received, speed);
    Ok(received)
}

/// Commit a previously authorized complete image only after size and digest
/// verification. Callers reopen it read-only and recheck before execution.
pub fn download_installer(
    proof: &VerifiedUpdate,
    destination: &Path,
    cancel: &AtomicBool,
    report: impl FnMut(u64, u64),
) -> Result<u64, String> {
    if !official_windows_asset(&proof.version, &proof.file_name, &proof.canonical_url)
        || destination.file_name().and_then(|name| name.to_str()) != Some(proof.file_name.as_str())
        || !proof
            .canonical_url
            .starts_with("https://github.com/Bireo/Qlink/releases/download/v")
    {
        return Err(MANUAL_UPDATE.into());
    }
    let reply = follow(&proof.canonical_url, cancel, request)?;
    let staging = destination.with_extension(format!("{:016x}.part", rand::random::<u64>()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&staging)
        .map_err(|_| "无法创建临时更新包")?;
    let result = stream_installer(reply, &mut file, proof, cancel, report).and_then(|n| {
        file.sync_all()
            .map(|_| n)
            .map_err(|_| "保存更新包失败".to_owned())
    });
    drop(file);
    let result = result.and_then(|n| {
        cancelled(cancel)?;
        fs::rename(&staging, destination)
            .map_err(|_| "无法保存更新包，请关闭正在运行的安装程序")?;
        Ok(n)
    });
    if result.is_err() {
        let _ = fs::remove_file(staging);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, location: Option<&str>, body: &[u8]) -> Reply<io::Cursor<Vec<u8>>> {
        Reply {
            status,
            location: location.map(str::to_owned),
            length: None,
            content_type: None,
            body: io::Cursor::new(body.to_vec()),
        }
    }

    fn proof(bytes: &[u8]) -> VerifiedUpdate {
        VerifiedUpdate {
            version: "2.4.0".into(),
            file_name: "Qlink_2.4.0_x64-setup.exe".into(),
            canonical_url:
                "https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink_2.4.0_x64-setup.exe"
                    .into(),
            sha256: hex::encode(Sha256::digest(bytes)),
            size: bytes.len() as u64,
        }
    }

    fn image() -> Vec<u8> {
        let mut bytes = vec![0; MIN_UPDATE_BYTES as usize];
        bytes[..2].copy_from_slice(b"MZ");
        bytes
    }

    #[test]
    fn manifest_follows_release_tag_then_github_cdn_with_query() {
        let mut seen = vec![];
        let r = follow(UPDATE_MANIFEST_URL, &AtomicBool::new(false), |host, path, manifest| {
            assert!(manifest);
            seen.push((host.to_owned(), path.to_owned()));
            Ok(match seen.len() {
                1 => reply(302, Some("/Bireo/Qlink/releases/download/v2.3.4/update-manifest.json"), &[]),
                2 => reply(307, Some("https://release-assets.githubusercontent.com/github-production-release-asset/a?format=json"), &[]),
                3 => reply(200, None, b"{}"),
                _ => panic!("extra request"),
            })
        }).unwrap();
        assert_eq!(seen[0].0, "github.com");
        assert_eq!(seen[2].1, "/github-production-release-asset/a?format=json");
        assert_eq!(manifest_text(r).unwrap(), "{}");
    }

    #[test]
    fn rejects_unapproved_hops_before_a_second_request() {
        for url in [
            "https://example.org/next",
            "http://release-assets.githubusercontent.com/asset",
            "https://github.com/Bireo/Other/releases/download/v2.3.4/update-manifest.json",
            "https://github.com/Bireo/Qlink/releases/download/v2.3.4/another.json",
            "https://github.com/Bireo/Qlink/releases/download/v2.3.4/update-manifest.json?extra=1",
            "https://release-assets.githubusercontent.com:8443/asset",
            "https://objects.githubusercontent.com/../asset",
        ] {
            let mut calls = 0;
            let r = follow(UPDATE_MANIFEST_URL, &AtomicBool::new(false), |_, _, _| {
                calls += 1;
                Ok(reply(302, Some(url), &[]))
            });
            assert!(r.is_err());
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn no_partial_response_and_no_cdn_origin() {
        let flag = AtomicBool::new(false);
        let cdn = "https://objects.githubusercontent.com/asset";
        assert!(follow(cdn, &flag, |_, _, _| Ok(reply(200, None, b"{}"))).is_err());
        assert!(follow(UPDATE_MANIFEST_URL, &flag, |_, _, _| Ok(reply(
            206, None, b"{}"
        )))
        .is_err());
        let mut count = 0;
        assert!(follow(UPDATE_MANIFEST_URL, &flag, |_, _, _| {
            count += 1;
            Ok(reply(302, Some(&format!("{cdn}{count}")), &[]))
        })
        .is_err());
        assert_eq!(count, MAX_REDIRECTS + 1);
    }

    #[test]
    fn transient_retry_restarts_only_at_github() {
        let mut calls = 0;
        let r = follow(
            UPDATE_MANIFEST_URL,
            &AtomicBool::new(false),
            |host, _, _| {
                calls += 1;
                Ok(match calls {
                    1 => reply(
                        302,
                        Some("https://objects.githubusercontent.com/asset"),
                        &[],
                    ),
                    2 => reply(503, None, &[]),
                    3 => {
                        assert_eq!(host, "github.com");
                        reply(200, None, b"{}")
                    }
                    _ => panic!("extra retry"),
                })
            },
        )
        .unwrap();
        assert_eq!(manifest_text(r).unwrap(), "{}");
        assert_eq!(calls, 3);
    }

    #[test]
    fn manifest_is_bounded_without_a_length_header_and_must_be_complete() {
        let large = vec![b'{'; (MANIFEST_MAX + 1) as usize];
        assert!(manifest_text(reply(200, None, &large)).is_err());
        let mut short = reply(200, None, b"{}");
        short.length = Some(3);
        assert!(manifest_text(short).is_err());
        assert!(manifest_text(reply(200, None, b"<html>")).is_err());
    }

    #[test]
    fn complete_image_digest_is_verified_before_success() {
        let bytes = image();
        let proof = proof(&bytes);
        let mut got = Vec::new();
        let mut progress = 0;
        stream_installer(
            reply(200, None, &bytes),
            &mut got,
            &proof,
            &AtomicBool::new(false),
            |n, _| progress = n,
        )
        .unwrap();
        assert_eq!(got, bytes);
        assert_eq!(progress, proof.size);
    }

    #[test]
    fn cancel_truncation_oversize_and_wrong_content_never_commit() {
        let mut bytes = image();
        let proof = proof(&bytes);
        let mut wrong = reply(200, None, &bytes);
        wrong.content_type = Some("text/html".into());
        let flag = AtomicBool::new(false);
        let reject = |r| stream_installer(r, &mut io::sink(), &proof, &flag, |_, _| {}).is_err();
        assert!(reject(wrong));
        let mut short_header = reply(200, None, &bytes);
        short_header.length = Some(proof.size - 1);
        assert!(reject(short_header));
        assert!(reject(reply(200, None, &bytes[0..bytes.len() - 1])));
        bytes.push(0);
        assert!(reject(reply(200, None, &bytes)));
        bytes.pop();
        flag.store(true, Ordering::Release);
        assert!(reject(reply(200, None, &bytes)));
        flag.store(false, Ordering::Release);
        bytes[86] = 1;
        assert!(reject(reply(200, None, &bytes)));
    }

    #[test]
    fn stalled_stream_times_out_cleanly() {
        struct SlowReader;
        impl Read for SlowReader {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_millis(25));
                out[0] = b'M';
                Ok(1)
            }
        }
        let bytes = image();
        let p = proof(&bytes);
        let cancel = AtomicBool::new(false);
        let r = Reply {
            status: 200,
            location: None,
            length: Some(p.size),
            content_type: None,
            body: SlowReader,
        };
        let err = stream_installer_with_stall_timeout(
            r,
            &mut io::sink(),
            &p,
            &cancel,
            Duration::from_millis(5),
            |_, _| {},
        )
        .unwrap_err();
        assert!(err.contains("超时") || err.contains("停滞"));
    }
}
