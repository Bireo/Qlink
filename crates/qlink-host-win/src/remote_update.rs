//! Remote one-click Host self-updater triggered by an authorized controller (`HostActionKind::UpdateHost`).
//!
//! Hard Rule 1 compliance: ALWAYS fetches manifest and Windows installer from official
//! GitHub Releases (`https://github.com/Bireo/Qlink/...`) with automatic verified public HTTPS
//! mirror acceleration & failover. Never downloads from Aliyun or arbitrary third-party hosts,
//! and strictly verifies SHA-256 before launching the installer.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use qlink_net::update_trust::{self, ReleaseChannel, ReleasePlatform, ReleaseProof, VerifiedUpdate};

pub const UPDATE_MANIFEST_URL: &str =
    "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json";
const RELEASES_BASE_URL: &str = "https://github.com/Bireo/Qlink/releases/latest/download/";
const GITHUB_REPO_PREFIX: &str = "https://github.com/Bireo/Qlink/";

const GITHUB_MIRROR_PREFIXES: &[&str] = &[
    "https://edgeone.gh-proxy.org/",
    "https://gh-proxy.org/",
    "https://gh-proxy.com/",
    "https://hk.gh-proxy.org/",
    "https://ghproxy.net/",
];

const DIRECT_FAST_PROBE_MS: u64 = 450;
const RANGE_PROBE_TIMEOUT_MS: i32 = 2_500;
const RANGE_PROBE_BYTES: u64 = 65_536;
const SLOW_SPEED_GRACE_SECS: u64 = 6;
const SLOW_SPEED_WINDOW_SECS: u64 = 5;
const SLOW_SPEED_MIN_BYTES_PER_SEC: u64 = 150 * 1024; // 150 KiB/s

static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Canonical machine-level path storing the transactional result of the last headless self-update:
/// `%ProgramData%\Qlink\last-update-result.json`.
pub fn last_update_result_path() -> std::path::PathBuf {
    let base = std::env::var_os("ProgramData")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"));
    base.join("Qlink").join("last-update-result.json")
}

/// Reads and compacts a `last-update-result.json` file (returns `""` if missing, oversized, or invalid JSON).
pub fn read_last_update_result_from(path: &std::path::Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return String::new();
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > 8192 {
        return String::new();
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return String::new();
    };
    if !val.is_object() {
        return String::new();
    }
    serde_json::to_string(&val).unwrap_or_default()
}

/// Reads the compact JSON summary from `C:\ProgramData\Qlink\last-update-result.json` (if present).
pub fn read_last_update_result() -> String {
    read_last_update_result_from(&last_update_result_path())
}

/// Builds headless transactional update CLI arguments for the downloaded setup executable.
fn build_headless_update_args(
    install_dir: Option<&std::path::Path>,
    expected_version: &str,
    expected_sha256: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "--headless-update".to_string(),
        "--relaunch".to_string(),
    ];
    if let Some(dir) = install_dir {
        args.push("--install-dir".to_string());
        args.push(dir.to_string_lossy().to_string());
    }
    if !expected_version.trim().is_empty() {
        args.push("--expected-version".to_string());
        args.push(expected_version.trim().to_string());
    }
    if let Some(sha) = expected_sha256.map(str::trim).filter(|s| s.len() == 64) {
        args.push("--sha256".to_string());
        args.push(sha.to_string());
    }
    args
}

#[cfg(windows)]
fn is_current_process_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// Verifies that the current Host process has permission to update `install_dir` without hitting
/// a headless UAC dead-end (either `LOCAL SYSTEM`, elevated Admin, or user-writable portable dir).
#[cfg(windows)]
fn check_update_write_permission(install_dir: Option<&std::path::Path>) -> Result<(), String> {
    if crate::service_win::is_running_as_system() || is_current_process_elevated() {
        return Ok(());
    }
    let Some(dir) = install_dir else {
        return Err(
            "当前被控端未以系统服务(LOCAL SYSTEM)或管理员权限运行，无法静默更新；请先在被控端设置页安装并启用系统服务".into(),
        );
    };
    let probe = dir.join(format!(".qlink-update-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(_) => Err(format!(
            "当前被控端未以系统服务(LOCAL SYSTEM)或管理员权限运行，无权写入安装目录 ({})；请先在被控端设置页安装并启用系统服务后再远端更新",
            dir.display()
        )),
    }
}

/// Reads the real Qlink desktop app version embedded from `apps/desktop/package.json`
/// so Host update comparisons never use the workspace crate placeholder `0.1.0`.
pub fn current_app_version() -> &'static str {
    static VER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VER.get_or_init(|| {
        if let Ok(env_v) = std::env::var("QLINK_APP_VERSION") {
            let trimmed = env_v.trim().trim_start_matches(['v', 'V']);
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let pkg_json = include_str!("../../../apps/desktop/package.json");
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(pkg_json) {
            if let Some(s) = v.get("version").and_then(|x| x.as_str()) {
                let trimmed = s.trim().trim_start_matches(['v', 'V']);
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        "2.3.2".to_string()
    })
    .as_str()
}

/// Parses `"2.2.4"` / `"v2.2.4-dev1"` into `(major, minor, patch, is_prerelease)`.
fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, !p.is_empty()),
        None => (trimmed, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch, pre))
}

/// Returns `true` when `remote` is strictly newer than `current`.
pub fn is_newer_version(current: &str, remote: &str) -> bool {
    match (parse_semver(current), parse_semver(remote)) {
        (Some((cm, cn, cp, cpre)), Some((rm, rn, rp, rpre))) => {
            if (rm, rn, rp) != (cm, cn, cp) {
                (rm, rn, rp) > (cm, cn, cp)
            } else {
                // Release beats pre-release of the same triple.
                cpre && !rpre
            }
        }
        _ => false,
    }
}

fn is_safe_installer_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return false;
    }
    trimmed.ends_with(".exe")
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_allowed_github_url(url: &str) -> bool {
    url.starts_with(GITHUB_REPO_PREFIX)
        && !url.contains("..")
        && !url
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
}

fn is_allowed_download_route(url: &str) -> bool {
    if is_allowed_github_url(url) {
        return true;
    }
    for prefix in GITHUB_MIRROR_PREFIXES {
        if let Some(rest) = url.strip_prefix(prefix) {
            return is_allowed_github_url(rest);
        }
    }
    false
}

fn build_mirror_candidate_urls(canonical_github_url: &str) -> Vec<String> {
    if !is_allowed_github_url(canonical_github_url) {
        return Vec::new();
    }
    let mut urls = Vec::with_capacity(1 + GITHUB_MIRROR_PREFIXES.len());
    urls.push(canonical_github_url.to_string());
    for prefix in GITHUB_MIRROR_PREFIXES {
        urls.push(format!("{prefix}{canonical_github_url}"));
    }
    urls
}

fn rank_download_routes(
    canonical_github_url: &str,
    probe_results: &[(String, Option<Duration>)],
) -> Vec<String> {
    let candidates = build_mirror_candidate_urls(canonical_github_url);
    if candidates.is_empty() {
        return Vec::new();
    }
    let direct_url = &candidates[0];

    let direct_fast = probe_results.iter().any(|(u, d)| {
        u == direct_url && d.is_some_and(|elapsed| elapsed <= Duration::from_millis(DIRECT_FAST_PROBE_MS))
    });

    let mut ranked = Vec::with_capacity(candidates.len());
    let mut push_unique = |url: &str| {
        if is_allowed_download_route(url) && !ranked.iter().any(|existing| existing == url) {
            ranked.push(url.to_string());
        }
    };

    if direct_fast {
        push_unique(direct_url);
    }

    let mut ok_probes: Vec<(&str, Duration)> = probe_results
        .iter()
        .filter_map(|(u, d)| {
            let elapsed = (*d)?;
            if direct_fast && u == direct_url {
                return None;
            }
            if is_allowed_download_route(u) {
                Some((u.as_str(), elapsed))
            } else {
                None
            }
        })
        .collect();
    ok_probes.sort_by_key(|(_, elapsed)| *elapsed);
    for (url, _) in ok_probes {
        push_unique(url);
    }

    // Remaining mirrors in verified priority order, followed by Direct GitHub as guaranteed fallback.
    for mirror_url in candidates.iter().skip(1) {
        push_unique(mirror_url);
    }
    push_unique(direct_url);
    ranked
}

fn looks_like_html(bytes: &[u8]) -> bool {
    let trimmed = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &bytes[i..])
        .unwrap_or(&[]);
    let prefix_len = trimmed.len().min(64);
    let head = String::from_utf8_lossy(&trimmed[..prefix_len]).to_ascii_lowercase();
    head.starts_with("<!doctype html")
        || head.starts_with("<html")
        || head.starts_with("<head")
        || head.starts_with("<body")
        || head.starts_with("<title")
        || head.starts_with("<script")
}

#[cfg(windows)]
fn describe_route(url: &str) -> &str {
    if url.starts_with(GITHUB_REPO_PREFIX) {
        return "direct-github";
    }
    url.strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("unknown")
}

struct SlowSpeedMonitor {
    started_at: Instant,
    samples: VecDeque<(Instant, u64)>,
}

impl SlowSpeedMonitor {
    fn new(now: Instant) -> Self {
        let mut samples = VecDeque::with_capacity(32);
        samples.push_back((now, 0));
        Self {
            started_at: now,
            samples,
        }
    }

    /// Returns `Some(bytes_per_sec)` when elapsed >= 6s and recent 5s throughput < 150 KiB/s.
    fn record_and_check(&mut self, now: Instant, total_received: u64) -> Option<f64> {
        let should_push = self
            .samples
            .back()
            .map(|(t, _)| now.saturating_duration_since(*t) >= Duration::from_millis(200))
            .unwrap_or(true);
        if should_push {
            self.samples.push_back((now, total_received));
        }

        let window = Duration::from_secs(SLOW_SPEED_WINDOW_SECS);
        while self.samples.len() >= 2
            && now.saturating_duration_since(self.samples[1].0) >= window
        {
            self.samples.pop_front();
        }

        if now.saturating_duration_since(self.started_at) < Duration::from_secs(SLOW_SPEED_GRACE_SECS)
        {
            return None;
        }

        let (ref_time, ref_bytes) = *self.samples.front()?;
        let dt = now.saturating_duration_since(ref_time).as_secs_f64();
        if dt < 4.5 {
            return None;
        }
        let delta_bytes = total_received.saturating_sub(ref_bytes);
        let speed_bps = (delta_bytes as f64) / dt;
        if speed_bps < SLOW_SPEED_MIN_BYTES_PER_SEC as f64 {
            Some(speed_bps)
        } else {
            None
        }
    }
}

fn send_phase(tx: &mpsc::UnboundedSender<String>, phase: &str, pct: u32, detail: &str) {
    let clean_detail = detail.replace(['\r', '\n'], " ");
    let _ = tx.send(format!("host_update:{phase}:{pct}:{clean_detail}"));
}

#[derive(Debug)]
struct WindowsUpdateAsset {
    version: String,
    manifest_version: String,
    min_version: String,
    signature_hex: String,
    file_name: String,
    url: String,
    sha256: Option<String>,
    size: u64,
}

// The security comparison uses the embedded release version rather than an
// arbitrary runtime override or the UI's requested version.
fn trusted_current_release() -> String {
    let raw = serde_json::from_str::<serde_json::Value>(include_str!("../../../apps/desktop/package.json"))
        .ok().and_then(|v| v.get("version").and_then(|v| v.as_str()).map(str::to_owned))
        .unwrap_or_default();
    if cfg!(feature = "dev-telemetry") && !raw.contains("-dev") { format!("{raw}-dev") } else { raw }
}

fn release_proof<'a>(asset: &'a WindowsUpdateAsset, current: &'a str) -> ReleaseProof<'a> {
    ReleaseProof { platform: ReleasePlatform::Windows,
        channel: if cfg!(feature = "dev-telemetry") { ReleaseChannel::Dev } else { ReleaseChannel::Prod },
        current_version: current, manifest_version: &asset.manifest_version, min_version: &asset.min_version,
        file_name: &asset.file_name, source_url: &asset.url, sha256: asset.sha256.as_deref().unwrap_or(""),
        size: asset.size, signature_hex: &asset.signature_hex, release_root_hex: update_trust::embedded_release_root() }
}

fn parse_manifest(json_bytes: &[u8]) -> Result<WindowsUpdateAsset, String> {
    let root: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|e| format!("更新清单解析失败: {e}"))?;
    let manifest_version = root.get("version").and_then(|v| v.as_str()).unwrap_or("").trim().to_owned();
    let version = root
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_start_matches(['v', 'V']).to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "更新清单缺少版本号".to_string())?;

    let win = root
        .get("platforms")
        .and_then(|p| p.get("windows").or_else(|| p.get("windows-x86_64")))
        .or_else(|| root.get("windows"));

    let min_version = root.get("min_version").and_then(|v| v.as_str()).unwrap_or("").trim().to_owned();
    let signature_hex = win.and_then(|v| v.get("ed25519_sig")).and_then(|v| v.as_str())
        .or_else(|| root.get("ed25519_sig").and_then(|v| v.as_str())).unwrap_or("").trim().to_owned();
    let (file_name, url, sha256, size) = if let Some(obj) = win {
        let f = obj
            .get("fileName")
            .or_else(|| obj.get("file_name"))
            .or_else(|| obj.get("filename"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let u = obj
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let sha = obj
            .get("sha256")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() == 64);
        let sz = obj.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let derived_file = if !f.is_empty() {
            f.to_string()
        } else if let Some(last) = u.rsplit('/').next().filter(|s| !s.is_empty()) {
            last.to_string()
        } else {
            format!("Qlink_{version}_x64-setup.exe")
        };
        let derived_url = if !u.is_empty() {
            u.to_string()
        } else {
            format!("{RELEASES_BASE_URL}{derived_file}")
        };
        (derived_file, derived_url, sha, sz)
    } else {
        let f = format!("Qlink_{version}_x64-setup.exe");
        let u = format!("{RELEASES_BASE_URL}{f}");
        (f, u, None, 0)
    };

    if !is_safe_installer_name(&file_name) {
        return Err("更新清单中的安装包文件名无效".into());
    }
    if !is_allowed_github_url(&url) {
        return Err("拒绝从非官方 GitHub Releases 源下载更新包".into());
    }
    Ok(WindowsUpdateAsset {
        version,
        manifest_version,
        min_version,
        signature_hex,
        file_name,
        url,
        sha256,
        size,
    })
}

/// Starts a background remote host update if one is not already running.
/// Emits structured `host_update:<phase>:<pct>:<detail>` messages to `status_tx`.
pub fn spawn_remote_update(status_tx: mpsc::UnboundedSender<String>, force: bool) {
    if UPDATE_IN_PROGRESS
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        send_phase(&status_tx, "downloading", 10, "被控端正在更新中");
        return;
    }

    tokio::task::spawn_blocking(move || {
        let res = run_remote_update_sync(&status_tx, force);
        if let Err(err) = res {
            tracing::warn!(error = %err, "Remote host update failed");
            send_phase(&status_tx, "error", 0, &err);
            UPDATE_IN_PROGRESS.store(false, Ordering::Release);
        }
        // On success, keep UPDATE_IN_PROGRESS = true while the installer stops & restarts us.
    });
}

#[cfg(windows)]
fn fetch_manifest_with_mirrors(current: &str) -> Result<WindowsUpdateAsset, String> {
    use std::sync::{mpsc as std_mpsc, Arc};

    if update_trust::embedded_release_root().is_none() {
        return Err(update_trust::MANUAL_UPDATE.to_string());
    }
    let candidates = build_mirror_candidate_urls(UPDATE_MANIFEST_URL);
    if candidates.is_empty() {
        return Err("无效的官方更新清单地址".into());
    }

    let (tx, rx) = std_mpsc::channel::<(String, Result<WindowsUpdateAsset, String>)>();
    let cancel = Arc::new(AtomicBool::new(false));
    let total_racers = candidates.len();

    for url in candidates {
        let tx = tx.clone();
        let cancel = Arc::clone(&cancel);
        let current = current.to_owned();
        std::thread::spawn(move || {
            let result = winhttp_get_bytes(&url, 256 * 1024, 6_000, Some(Arc::clone(&cancel)))
                .and_then(|bytes| parse_manifest(&bytes))
                .and_then(|asset| {
                    update_trust::verify_release_metadata(release_proof(&asset, &current))?;
                    Ok(asset)
                });
            let _ = tx.send((url, result));
        });
    }
    drop(tx);

    let mut last_err = "所有更新清单源均不可达".to_string();
    let deadline = Instant::now() + Duration::from_secs(12);
    for _ in 0..total_racers {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            cancel.store(true, Ordering::Release);
            return Err("获取更新清单超时，请检查网络连接".into());
        };
        match rx.recv_timeout(remaining) {
            Ok((winner_url, Ok(asset))) => {
                cancel.store(true, Ordering::Release);
                tracing::info!(
                    route = %describe_route(&winner_url),
                    version = %asset.version,
                    "Remote host update manifest race won"
                );
                return Ok(asset);
            }
            Ok((failed_url, Err(err))) => {
                tracing::debug!(
                    route = %describe_route(&failed_url),
                    error = %err,
                    "Manifest candidate failed"
                );
                last_err = err;
            }
            Err(_) => {
                cancel.store(true, Ordering::Release);
                return Err("获取更新清单超时，请检查网络连接".into());
            }
        }
    }

    Err(last_err)
}

#[cfg(windows)]
fn download_asset_with_smart_mirrors(
    asset: &WindowsUpdateAsset,
    target: &std::path::Path,
    status_tx: &mpsc::UnboundedSender<String>,
) -> Result<(u64, String), String> {
    use sha2::{Digest as _, Sha256};
    use std::io::Write;
    use std::sync::mpsc as std_mpsc;

    if !is_allowed_github_url(&asset.url) {
        return Err("拒绝从非官方 GitHub Releases 源下载更新包".into());
    }

    let candidates = build_mirror_candidate_urls(&asset.url);
    let probe_count = candidates.len().min(4); // Direct GitHub + top 3 mirrors
    let (tx, rx) = std_mpsc::channel::<(String, Option<Duration>)>();
    for url in candidates.iter().take(probe_count).cloned() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let elapsed = winhttp_probe_range(&url, RANGE_PROBE_TIMEOUT_MS).ok();
            let _ = tx.send((url, elapsed));
        });
    }
    drop(tx);

    let probe_deadline = Instant::now() + Duration::from_millis(RANGE_PROBE_TIMEOUT_MS as u64 + 150);
    let mut probe_results: Vec<(String, Option<Duration>)> = Vec::with_capacity(probe_count);
    while probe_results.len() < probe_count {
        let Some(remaining) = probe_deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(remaining) {
            Ok(item) => probe_results.push(item),
            Err(_) => break,
        }
    }

    let routes = rank_download_routes(&asset.url, &probe_results);
    tracing::info!(
        routes = ?routes.iter().map(|u| describe_route(u)).collect::<Vec<_>>(),
        "Selected smart mirror download route order"
    );

    let mut last_err = "下载更新包失败".to_string();
    for (idx, route_url) in routes.iter().enumerate() {
        let has_fallback = idx + 1 < routes.len();
        let route_label = describe_route(route_url);
        tracing::info!(
            route = route_label,
            attempt = idx + 1,
            total_routes = routes.len(),
            has_fallback,
            "Downloading host update installer"
        );

        let mut file =
            std::fs::File::create(target).map_err(|e| format!("创建临时安装包失败: {e}"))?;
        let mut hasher = Sha256::new();
        let mut last_pct: u32 = 5;

        let dl_res = winhttp_download_stream(
            route_url,
            asset.size,
            has_fallback,
            |chunk, received, total| {
                if received > asset.size { return Err(update_trust::MANUAL_UPDATE.to_string()); }
                if let Err(e) = file.write_all(chunk) {
                    return Err(format!("写入更新包失败: {e}"));
                }
                hasher.update(chunk);
                if total > 0 {
                    let pct = 5 + ((received.saturating_mul(84)) / total).min(84) as u32;
                    if pct >= last_pct + 2 || pct == 89 {
                        last_pct = pct;
                        send_phase(status_tx, "downloading", pct, &asset.version);
                    }
                }
                Ok(())
            },
        );
        let _ = file.flush();
        drop(file);

        match dl_res {
            Ok(total_downloaded) => {
                if total_downloaded != asset.size {
                    let _ = std::fs::remove_file(target);
                    last_err = "下载的安装包不完整，请重试".into();
                    tracing::warn!(
                        route = route_label,
                        bytes = total_downloaded,
                        "Downloaded installer too small, trying next route"
                    );
                    continue;
                }
                let actual_sha = hex::encode(hasher.finalize());
                {
                    if !asset.sha256.as_deref().is_some_and(|exp| actual_sha.eq_ignore_ascii_case(exp)) {
                        let _ = std::fs::remove_file(target);
                        last_err = "安装包 SHA-256 校验失败，已中止更新".into();
                        tracing::warn!(
                            route = route_label,
                            has_fallback,
                            "Downloaded installer SHA-256 mismatch"
                        );
                        if has_fallback {
                            continue;
                        }
                        return Err(last_err);
                    }
                }
                tracing::info!(
                    route = route_label,
                    bytes = total_downloaded,
                    "Host update installer downloaded"
                );
                return Ok((total_downloaded, actual_sha));
            }
            Err(err) => {
                let _ = std::fs::remove_file(target);
                tracing::warn!(
                    route = route_label,
                    error = %err,
                    has_fallback,
                    "Host update download route failed, switching route"
                );
                last_err = err;
            }
        }
    }

    let _ = std::fs::remove_file(target);
    Err(last_err)
}

#[cfg(windows)]
fn updater_spawn_flag_attempts() -> [u32; 3] {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    [
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB,
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
        CREATE_NEW_PROCESS_GROUP,
    ]
}

#[cfg(windows)]
fn spawn_detached_updater(
    target: &std::path::Path,
    launch_args: &[String],
) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const ERROR_ELEVATION_REQUIRED: i32 = 740;

    let mut last_err = None;
    for flags in updater_spawn_flag_attempts() {
        let mut cmd = Command::new(target);
        cmd.args(launch_args)
            .creation_flags(flags)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(e) => {
                if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) {
                    return Err(e);
                }
                tracing::debug!(
                    flags = format_args!("0x{flags:08x}"),
                    error = %e,
                    "Detached updater spawn attempt failed; trying fallback creation flags"
                );
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("spawn detached updater failed")))
}

#[cfg(windows)]
fn hold_verified_installer(path: &std::path::Path, proof: &VerifiedUpdate) -> Result<std::fs::File, String> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use sha2::{Digest, Sha256};
    let mut file = std::fs::OpenOptions::new().read(true).share_mode(1).open(path)
        .map_err(|_| update_trust::MANUAL_UPDATE.to_string())?;
    let size = file.metadata().map_err(|_| update_trust::MANUAL_UPDATE.to_string())?.len();
    if size != proof.size { return Err(update_trust::MANUAL_UPDATE.to_string()); }
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buf).map_err(|_| update_trust::MANUAL_UPDATE.to_string())?;
        if count == 0 { break; }
        hash.update(&buf[..count]);
    }
    update_trust::check_release_bytes(proof, size, &hex::encode(hash.finalize()))?;
    Ok(file)
}

#[cfg(windows)]
fn run_remote_update_sync(
    status_tx: &mpsc::UnboundedSender<String>,
    force: bool,
) -> Result<(), String> {

    let trusted_current = trusted_current_release();
    let cur_ver = trusted_current.as_str();
    send_phase(status_tx, "checking", 2, cur_ver);
    let mut asset = fetch_manifest_with_mirrors(cur_ver)?;
    tracing::info!(
        current = cur_ver,
        remote = %asset.version,
        file = %asset.file_name,
        force,
        "Remote host update manifest fetched"
    );

    // Force is not a release authorization or a downgrade/reinstall bypass.
    if !update_trust::release_is_strictly_newer(cur_ver, &asset.version) {
        send_phase(status_tx, "up_to_date", 100, cur_ver);
        UPDATE_IN_PROGRESS.store(false, Ordering::Release);
        return Ok(());
    }
    let proof = update_trust::authorize_release(release_proof(&asset, cur_ver))?;
    asset.url = proof.canonical_url.clone();
    asset.sha256 = Some(proof.sha256.clone());
    asset.size = proof.size;
    // Do not touch the installation directory until proof has been accepted.
    let install_dir = resolve_qlink_install_dir();
    check_update_write_permission(install_dir.as_deref())?;

    let updates_dir = std::env::temp_dir().join("qlink-updates");
    let _ = std::fs::create_dir_all(&updates_dir);
    let target = updates_dir.join(&asset.file_name);

    send_phase(status_tx, "downloading", 5, &asset.version);
    let (total_downloaded, actual_sha) =
        download_asset_with_smart_mirrors(&asset, &target, status_tx)?;

    send_phase(status_tx, "verifying", 92, &asset.version);
    update_trust::check_release_bytes(&proof, total_downloaded, &actual_sha)?;
    let _installer_guard = hold_verified_installer(&target, &proof)?;
    update_trust::verify_signed_windows_image(&target)?;

    send_phase(status_tx, "installing", 96, &asset.version);
    // `qlink-host-win.exe` is typically located in `<install_dir>\bin\qlink-host-win.exe`.
    // Resolve the actual directory containing `Qlink.exe` so we never install into `...\bin\`.
    let launch_args = build_headless_update_args(
        install_dir.as_deref(),
        &asset.version,
        Some(proof.sha256.as_str()),
    );

    // Spawn the headless transactional updater FIRST, detached from qlink-host-win's process
    // tree/job so stopping the host service never kills the updater, and verify it stays alive
    // (or exits 0) for 300ms BEFORE emitting `host_update:restarting:98`.
    match spawn_detached_updater(&target, &launch_args) {
        Ok(mut child) => {
            std::thread::sleep(Duration::from_millis(300));
            match child.try_wait() {
                Ok(Some(status)) if !status.success() => {
                    return Err(format!(
                        "更新安装程序启动后立即异常退出 (exit={:?})",
                        status.code()
                    ));
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "Failed to poll updater child status after spawn");
                }
            }
        }
        Err(e) => {
            if e.raw_os_error() == Some(740) && !crate::service_win::is_running_as_system() {
                shell_execute_runas(&target, &launch_args)?;
            } else {
                return Err(format!("启动更新安装程序失败: {e}"));
            }
        }
    }

    send_phase(status_tx, "restarting", 98, &asset.version);
    // Give QUIC control stream a moment to flush `restarting` before setup stops Qlink processes.
    std::thread::sleep(Duration::from_millis(350));
    if !crate::service_win::is_running_as_system() {
        // Non-service elevated/portable host is not stopped by `sc stop QlinkHostService`;
        // exit promptly after returning so the detached updater can replace `bin\qlink-host-win.exe`.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(800));
            std::process::exit(0);
        });
    }
    Ok(())
}

#[cfg(windows)]
fn resolve_qlink_install_dir() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let parent = exe.parent()?;
    if parent.join("Qlink.exe").exists() {
        return Some(parent.to_path_buf());
    }
    if let Some(grand) = parent.parent() {
        if grand.join("Qlink.exe").exists()
            || parent
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("bin"))
        {
            return Some(grand.to_path_buf());
        }
    }
    None
}

#[cfg(not(windows))]
fn run_remote_update_sync(
    _status_tx: &mpsc::UnboundedSender<String>,
    _force: bool,
) -> Result<(), String> {
    UPDATE_IN_PROGRESS.store(false, Ordering::Release);
    Err("当前平台暂不支持远端一键更新".into())
}

#[cfg(windows)]
fn shell_execute_runas(exe: &std::path::Path, args: &[String]) -> Result<(), String> {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }
    let quote_arg = |a: &str| -> String {
        if !a.is_empty() && !a.bytes().any(|b| b == b' ' || b == b'\t' || b == b'"') {
            return a.to_string();
        }
        let mut out = String::from("\"");
        let mut bs = 0usize;
        for ch in a.chars() {
            match ch {
                '\\' => bs += 1,
                '"' => {
                    out.extend(std::iter::repeat('\\').take(bs * 2 + 1));
                    out.push('"');
                    bs = 0;
                }
                _ => {
                    out.extend(std::iter::repeat('\\').take(bs));
                    bs = 0;
                    out.push(ch);
                }
            }
        }
        out.extend(std::iter::repeat('\\').take(bs * 2));
        out.push('"');
        out
    };
    let verb_w: Vec<u16> = OsStr::new("runas").encode_wide().chain(Some(0)).collect();
    let file_w: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let params = args
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let params_w: Vec<u16> = OsStr::new(&params).encode_wide().chain(Some(0)).collect();
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            file_w.as_ptr(),
            params_w.as_ptr(),
            std::ptr::null(),
            1,
        )
    };
    if rc <= 32 {
        return Err(format!("需要管理员权限启动更新程序 (code {rc})"));
    }
    Ok(())
}

#[cfg(windows)]
struct WinHttpRequestOptions {
    resolve_timeout_ms: i32,
    connect_timeout_ms: i32,
    send_timeout_ms: i32,
    receive_timeout_ms: i32,
    range_header: Option<&'static str>,
    stop_after_bytes: Option<u64>,
    has_fallback: bool,
    overall_deadline: Option<Instant>,
    cancel: Option<std::sync::Arc<AtomicBool>>,
}

#[cfg(windows)]
fn winhttp_get_bytes(
    url: &str,
    max_bytes: usize,
    timeout_ms: i32,
    cancel: Option<std::sync::Arc<AtomicBool>>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let opts = WinHttpRequestOptions {
        resolve_timeout_ms: timeout_ms,
        connect_timeout_ms: timeout_ms,
        send_timeout_ms: timeout_ms,
        receive_timeout_ms: timeout_ms,
        range_header: None,
        stop_after_bytes: None,
        has_fallback: false,
        overall_deadline: Some(Instant::now() + Duration::from_millis(timeout_ms as u64 + 1_500)),
        cancel,
    };
    winhttp_download_stream_with_options(url, 0, opts, |chunk, _, _| {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err("更新清单体积异常".into());
        }
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

#[cfg(windows)]
fn winhttp_probe_range(url: &str, timeout_ms: i32) -> Result<Duration, String> {
    let started = Instant::now();
    let opts = WinHttpRequestOptions {
        resolve_timeout_ms: timeout_ms,
        connect_timeout_ms: timeout_ms,
        send_timeout_ms: timeout_ms,
        receive_timeout_ms: timeout_ms,
        range_header: Some("Range: bytes=0-65535\r\n"),
        stop_after_bytes: Some(RANGE_PROBE_BYTES),
        has_fallback: false,
        overall_deadline: Some(started + Duration::from_millis(timeout_ms as u64)),
        cancel: None,
    };
    let received = winhttp_download_stream_with_options(url, RANGE_PROBE_BYTES, opts, |_, _, _| Ok(()))?;
    if received == 0 {
        return Err("探测响应为空".into());
    }
    Ok(started.elapsed())
}

#[cfg(windows)]
fn winhttp_download_stream<F>(
    url: &str,
    expected_size: u64,
    has_fallback: bool,
    on_chunk: F,
) -> Result<u64, String>
where
    F: FnMut(&[u8], u64, u64) -> Result<(), String>,
{
    let opts = if has_fallback {
        WinHttpRequestOptions {
            resolve_timeout_ms: 5_000,
            connect_timeout_ms: 6_000,
            send_timeout_ms: 10_000,
            receive_timeout_ms: 8_000,
            range_header: None,
            stop_after_bytes: None,
            has_fallback: true,
            overall_deadline: None,
            cancel: None,
        }
    } else {
        WinHttpRequestOptions {
            resolve_timeout_ms: 10_000,
            connect_timeout_ms: 15_000,
            send_timeout_ms: 30_000,
            receive_timeout_ms: 60_000,
            range_header: None,
            stop_after_bytes: None,
            has_fallback: false,
            overall_deadline: None,
            cancel: None,
        }
    };
    winhttp_download_stream_with_options(url, expected_size, opts, on_chunk)
}

#[cfg(windows)]
fn winhttp_download_stream_with_options<F>(
    url: &str,
    expected_size: u64,
    opts: WinHttpRequestOptions,
    mut on_chunk: F,
) -> Result<u64, String>
where
    F: FnMut(&[u8], u64, u64) -> Result<(), String>,
{
    use std::ffi::c_void;

    if !is_allowed_download_route(url) {
        return Err("拒绝访问未授权的更新下载路由".into());
    }
    if opts
        .cancel
        .as_ref()
        .is_some_and(|c| c.load(Ordering::Acquire))
    {
        return Err("请求已取消".into());
    }

    #[repr(C)]
    struct UrlComponentsW {
        dw_struct_size: u32,
        lpsz_scheme: *mut u16,
        dw_scheme_length: u32,
        n_scheme: i32,
        lpsz_host_name: *mut u16,
        dw_host_name_length: u32,
        n_port: u16,
        lpsz_user_name: *mut u16,
        dw_user_name_length: u32,
        lpsz_password: *mut u16,
        dw_password_length: u32,
        lpsz_url_path: *mut u16,
        dw_url_path_length: u32,
        lpsz_extra_info: *mut u16,
        dw_extra_info_length: u32,
    }

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(
            agent: *const u16,
            access_type: u32,
            proxy: *const u16,
            proxy_bypass: *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSetTimeouts(
            handle: *mut c_void,
            resolve_timeout: i32,
            connect_timeout: i32,
            send_timeout: i32,
            receive_timeout: i32,
        ) -> i32;
        fn WinHttpCrackUrl(
            url: *const u16,
            url_len: u32,
            flags: u32,
            components: *mut UrlComponentsW,
        ) -> i32;
        fn WinHttpConnect(
            session: *mut c_void,
            server_name: *const u16,
            server_port: u16,
            reserved: u32,
        ) -> *mut c_void;
        fn WinHttpOpenRequest(
            connect: *mut c_void,
            verb: *const u16,
            object_name: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept_types: *const *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSendRequest(
            request: *mut c_void,
            headers: *const u16,
            headers_len: u32,
            optional: *const c_void,
            optional_len: u32,
            total_len: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: *mut c_void,
            info_level: u32,
            name: *const u16,
            buffer: *mut c_void,
            buffer_len: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            request: *mut c_void,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
    }

    struct WinHttpGuard(*mut c_void);
    impl Drop for WinHttpGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const INTERNET_SCHEME_HTTPS: i32 = 2;
    const WINHTTP_QUERY_CONTENT_TYPE: u32 = 1;
    const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    let url_w: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let mut host_buf = vec![0u16; 512];
    let mut path_buf = vec![0u16; 2048];
    let mut extra_buf = vec![0u16; 2048];
    let mut comps = UrlComponentsW {
        dw_struct_size: std::mem::size_of::<UrlComponentsW>() as u32,
        lpsz_scheme: std::ptr::null_mut(),
        dw_scheme_length: 0,
        n_scheme: 0,
        lpsz_host_name: host_buf.as_mut_ptr(),
        dw_host_name_length: host_buf.len() as u32,
        n_port: 0,
        lpsz_user_name: std::ptr::null_mut(),
        dw_user_name_length: 0,
        lpsz_password: std::ptr::null_mut(),
        dw_password_length: 0,
        lpsz_url_path: path_buf.as_mut_ptr(),
        dw_url_path_length: path_buf.len() as u32,
        lpsz_extra_info: extra_buf.as_mut_ptr(),
        dw_extra_info_length: extra_buf.len() as u32,
    };
    if unsafe { WinHttpCrackUrl(url_w.as_ptr(), 0, 0, &mut comps) } == 0 {
        return Err("无效的更新下载地址".into());
    }
    if comps.n_scheme != INTERNET_SCHEME_HTTPS {
        return Err("拒绝非 HTTPS 更新下载连接".into());
    }
    let host_w: Vec<u16> = host_buf[..comps.dw_host_name_length as usize]
        .iter()
        .copied()
        .chain(std::iter::once(0))
        .collect();
    let mut object_w: Vec<u16> = path_buf[..comps.dw_url_path_length as usize].to_vec();
    if comps.dw_extra_info_length > 0 {
        object_w.extend_from_slice(&extra_buf[..comps.dw_extra_info_length as usize]);
    }
    if object_w.is_empty() {
        object_w.push(b'/' as u16);
    }
    object_w.push(0);

    let agent_w: Vec<u16> = "Qlink-Host-Updater/2.3\0".encode_utf16().collect();
    let mut h_session = unsafe {
        WinHttpOpen(
            agent_w.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    if h_session.is_null() {
        h_session = unsafe {
            WinHttpOpen(
                agent_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
    }
    if h_session.is_null() {
        return Err("初始化系统网络组件失败".into());
    }
    let _session_guard = WinHttpGuard(h_session);
    unsafe {
        WinHttpSetTimeouts(
            h_session,
            opts.resolve_timeout_ms,
            opts.connect_timeout_ms,
            opts.send_timeout_ms,
            opts.receive_timeout_ms,
        );
    }

    let h_conn = unsafe { WinHttpConnect(h_session, host_w.as_ptr(), comps.n_port, 0) };
    if h_conn.is_null() {
        return Err("无法连接 GitHub 更新服务器".into());
    }
    let _conn_guard = WinHttpGuard(h_conn);

    let verb_w: Vec<u16> = "GET\0".encode_utf16().collect();
    let h_req = unsafe {
        WinHttpOpenRequest(
            h_conn,
            verb_w.as_ptr(),
            object_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if h_req.is_null() {
        return Err("创建下载请求失败".into());
    }
    let _req_guard = WinHttpGuard(h_req);

    let range_w: Option<Vec<u16>> = opts
        .range_header
        .map(|h| h.encode_utf16().chain(std::iter::once(0)).collect());
    let (hdr_ptr, hdr_len) = match &range_w {
        Some(w) => (w.as_ptr(), (w.len() - 1) as u32),
        None => (std::ptr::null(), 0),
    };

    if unsafe {
        WinHttpSendRequest(
            h_req,
            hdr_ptr,
            hdr_len,
            std::ptr::null(),
            0,
            0,
            0,
        )
    } == 0
    {
        return Err(format!(
            "连接更新源失败 ({})",
            std::io::Error::last_os_error()
        ));
    }
    if opts
        .cancel
        .as_ref()
        .is_some_and(|c| c.load(Ordering::Acquire))
    {
        return Err("请求已取消".into());
    }
    if unsafe { WinHttpReceiveResponse(h_req, std::ptr::null_mut()) } == 0 {
        return Err(format!(
            "等待更新服务器响应超时 ({})",
            std::io::Error::last_os_error()
        ));
    }

    let mut status_code: u32 = 0;
    let mut status_sz: u32 = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut status_code as *mut u32 as *mut c_void,
            &mut status_sz,
            std::ptr::null_mut(),
        );
    }
    if status_code != 200 && status_code != 206 {
        return Err(format!("下载更新失败 (HTTP {status_code})"));
    }

    let mut ct_buf = [0u16; 128];
    let mut ct_sz = (ct_buf.len() * 2) as u32;
    if unsafe {
        WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_CONTENT_TYPE,
            std::ptr::null(),
            ct_buf.as_mut_ptr() as *mut c_void,
            &mut ct_sz,
            std::ptr::null_mut(),
        )
    } != 0
    {
        let n = (ct_sz as usize / 2).min(ct_buf.len());
        let ct = String::from_utf16_lossy(&ct_buf[..n])
            .trim_matches('\0')
            .to_ascii_lowercase();
        if ct.contains("text/html") {
            return Err("更新源返回了 HTML 错误页，已拒绝".into());
        }
    }

    let mut cl_buf = [0u16; 64];
    let mut cl_sz = (cl_buf.len() * 2) as u32;
    let header_len = if unsafe {
        WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_CONTENT_LENGTH,
            std::ptr::null(),
            cl_buf.as_mut_ptr() as *mut c_void,
            &mut cl_sz,
            std::ptr::null_mut(),
        )
    } != 0
    {
        let n = (cl_sz as usize / 2).min(cl_buf.len());
        String::from_utf16_lossy(&cl_buf[..n])
            .trim_matches('\0')
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
    } else {
        0
    };
    let total = if header_len > 0 { header_len } else { expected_size };

    let mut buf = vec![0u8; 64 * 1024];
    let mut received: u64 = 0;
    let mut slow_monitor = opts.has_fallback.then(|| SlowSpeedMonitor::new(Instant::now()));

    loop {
        if let Some(deadline) = opts.overall_deadline {
            if Instant::now() > deadline {
                return Err("更新请求超时".into());
            }
        }
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire))
        {
            return Err("请求已取消".into());
        }

        let mut bytes_read: u32 = 0;
        let ok = unsafe {
            WinHttpReadData(
                h_req,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut bytes_read,
            )
        };
        if ok == 0 {
            return Err(format!(
                "下载中断 ({})",
                std::io::Error::last_os_error()
            ));
        }
        if bytes_read == 0 {
            break;
        }
        let chunk = &buf[..bytes_read as usize];
        if received == 0 && looks_like_html(chunk) {
            return Err("更新源响应内容为 HTML 错误页，已拒绝".into());
        }
        received = received.saturating_add(bytes_read as u64);
        on_chunk(chunk, received, total)?;

        if let Some(limit) = opts.stop_after_bytes {
            if received >= limit {
                break;
            }
        }
        if let Some(ref mut monitor) = slow_monitor {
            if let Some(bps) = monitor.record_and_check(Instant::now(), received) {
                return Err(format!(
                    "当前路由下载过慢 ({:.1} KiB/s)，自动切换备用路由",
                    bps / 1024.0
                ));
            }
        }
    }
    Ok(received)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_update_manifest_host_gate_preserves_valid_and_rejects_missing_proof() {
        // Public half/signature of an offline synthetic fixture, not production trust.
        let root = "62a611b472d89b0e5fc93c069b9f700b4c552d55bc0e87b56008ef17b6b2bebe";
        let sig = "a10741123780d5b85ab0a69de9db8c84f5b4666714f3580ac95da6f120eaab9b40f39fd7b4bb4e2440ace75667ad94e6de7b820d08bda5fbe2f7b07c2c114d01";
        let mut doc = serde_json::json!({"version":"2.4.0","min_version":"2.0.0","platforms":{"windows":{
            "fileName":"Qlink_2.4.0_x64-setup.exe","url":"https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink_2.4.0_x64-setup.exe",
            "sha256":"a".repeat(64),"size":123456,"ed25519_sig":sig}}});
        let asset = parse_manifest(&serde_json::to_vec(&doc).unwrap()).unwrap();
        let mut authorized = release_proof(&asset, "2.3.2");
        authorized.channel = ReleaseChannel::Prod;
        authorized.release_root_hex = Some(root);
        let verified = update_trust::authorize_release(authorized).unwrap();
        assert_eq!(verified.size,123456);
        let mut blocked = release_proof(&asset, "2.4.0");
        blocked.channel = ReleaseChannel::Prod;
        blocked.release_root_hex = Some(root);
        assert!(update_trust::authorize_release(blocked).is_err());
        doc["platforms"]["windows"].as_object_mut().unwrap().remove("sha256");
        let legacy = parse_manifest(&serde_json::to_vec(&doc).unwrap()).unwrap();
        let mut blocked = release_proof(&legacy, "2.3.2");
        blocked.channel = ReleaseChannel::Prod;
        blocked.release_root_hex = Some(root);
        assert!(update_trust::authorize_release(blocked).is_err());
    }

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("2.2.3", "2.2.4"));
        assert!(is_newer_version("2.2.3", "v2.3.0"));
        assert!(is_newer_version("2.2.3-dev1", "2.2.3"));
        assert!(!is_newer_version("2.2.3", "2.2.3"));
        assert!(!is_newer_version("2.2.4", "2.2.3"));
        assert!(!is_newer_version("2.2.3", "2.2.3-dev2"));
    }

    #[test]
    fn manifest_enforces_github_url_and_safe_filename() {
        let ok_json = br#"{
            "version": "2.2.4",
            "platforms": {
                "windows": {
                    "fileName": "Qlink_2.2.4_x64-setup.exe",
                    "url": "https://github.com/Bireo/Qlink/releases/download/v2.2.4/Qlink_2.2.4_x64-setup.exe",
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "size": 12345678
                }
            }
        }"#;
        let parsed = parse_manifest(ok_json).expect("valid manifest");
        assert_eq!(parsed.version, "2.2.4");
        assert_eq!(parsed.file_name, "Qlink_2.2.4_x64-setup.exe");

        let bad_json = br#"{
            "version": "2.2.4",
            "platforms": {
                "windows": {
                    "fileName": "Qlink_2.2.4_x64-setup.exe",
                    "url": "https://8.156.41.13/downloads/Qlink_2.2.4_x64-setup.exe"
                }
            }
        }"#;
        assert!(parse_manifest(bad_json).is_err());

        let traversal = br#"{
            "version": "2.2.4",
            "platforms": {
                "windows": {
                    "fileName": "..\\evil.exe",
                    "url": "https://github.com/Bireo/Qlink/releases/download/v2.2.4/evil.exe"
                }
            }
        }"#;
        assert!(parse_manifest(traversal).is_err());
    }

    #[test]
    fn embedded_version_matches_package_json() {
        let v = current_app_version();
        assert!(parse_semver(v).is_some(), "invalid embedded version: {v}");
        assert_ne!(v, "0.1.0");
    }

    #[test]
    fn mirror_candidate_urls_expand_and_reject_invalid() {
        let canonical =
            "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe";
        let candidates = build_mirror_candidate_urls(canonical);
        assert_eq!(candidates.len(), 1 + GITHUB_MIRROR_PREFIXES.len());
        assert_eq!(candidates[0], canonical);
        for (i, prefix) in GITHUB_MIRROR_PREFIXES.iter().enumerate() {
            assert_eq!(candidates[i + 1], format!("{prefix}{canonical}"));
            assert!(is_allowed_download_route(&candidates[i + 1]));
        }

        assert!(build_mirror_candidate_urls(
            "https://8.156.41.13/downloads/Qlink_2.3.0_x64-setup.exe"
        )
        .is_empty());
        assert!(build_mirror_candidate_urls(
            "https://github.com/Evil/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe"
        )
        .is_empty());
        assert!(build_mirror_candidate_urls(
            "https://edgeone.gh-proxy.org/https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe"
        )
        .is_empty());
    }

    #[test]
    fn download_route_allowlist_enforces_github_and_verified_mirrors_only() {
        let canonical =
            "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe";
        assert!(is_allowed_download_route(canonical));
        assert!(is_allowed_download_route(&format!(
            "https://edgeone.gh-proxy.org/{canonical}"
        )));
        assert!(is_allowed_download_route(&format!(
            "https://ghproxy.net/{canonical}"
        )));

        // Reject Aliyun, spoofed mirrors, non-Qlink repos, HTTP downgrade, double-wrap, traversal.
        let rejected = [
            "https://8.156.41.13/downloads/Qlink_2.3.0_x64-setup.exe",
            "https://qlinkapp.top/downloads/Qlink_2.3.0_x64-setup.exe",
            "https://evil.gh-proxy.org/https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe",
            "https://gh-proxy.org/https://8.156.41.13/downloads/Qlink_2.3.0_x64-setup.exe",
            "https://gh-proxy.org/https://github.com/Other/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe",
            "https://gh-proxy.org/https://objects.githubusercontent.com/attacker/payload.exe",
            "https://edgeone.gh-proxy.org/https://gh-proxy.org/https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe",
            "http://gh-proxy.org/https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe",
            "https://github.com/Bireo/Qlink/../../Other/Repo/setup.exe",
            "https://gh-proxy.org/https://github.com/Bireo/Qlink/../../Other/Repo/setup.exe",
        ];
        for bad in rejected {
            assert!(
                !is_allowed_download_route(bad),
                "expected route to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn manifest_rejects_mirror_and_non_canonical_urls() {
        let mirror_manifest = br#"{
            "version": "2.3.0",
            "platforms": {
                "windows": {
                    "fileName": "Qlink_2.3.0_x64-setup.exe",
                    "url": "https://edgeone.gh-proxy.org/https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe"
                }
            }
        }"#;
        assert!(parse_manifest(mirror_manifest).is_err());

        let non_repo_cdn = br#"{
            "version": "2.3.0",
            "platforms": {
                "windows": {
                    "fileName": "Qlink_2.3.0_x64-setup.exe",
                    "url": "https://objects.githubusercontent.com/attacker/Qlink_2.3.0_x64-setup.exe"
                }
            }
        }"#;
        assert!(parse_manifest(non_repo_cdn).is_err());

        let html_error_page = b"<!DOCTYPE html><html><body>502 Bad Gateway</body></html>";
        assert!(parse_manifest(html_error_page).is_err());
    }

    #[test]
    fn route_ranking_prefers_fast_direct_or_fastest_mirror_with_direct_fallback() {
        let canonical =
            "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink_2.3.0_x64-setup.exe";
        let m0 = format!("{}{canonical}", GITHUB_MIRROR_PREFIXES[0]);
        let m1 = format!("{}{canonical}", GITHUB_MIRROR_PREFIXES[1]);
        let m2 = format!("{}{canonical}", GITHUB_MIRROR_PREFIXES[2]);

        // Direct <= 450ms -> Direct is #1 even if a mirror is faster.
        let fast_direct = rank_download_routes(
            canonical,
            &[
                (canonical.to_string(), Some(Duration::from_millis(320))),
                (m0.clone(), Some(Duration::from_millis(120))),
                (m1.clone(), Some(Duration::from_millis(260))),
                (m2.clone(), None),
            ],
        );
        assert_eq!(fast_direct[0], canonical);
        assert_eq!(fast_direct[1], m0);
        assert_eq!(fast_direct[2], m1);
        assert_eq!(fast_direct.len(), 1 + GITHUB_MIRROR_PREFIXES.len());

        // Direct blocked / slow -> fastest mirror first, Direct guaranteed as fallback.
        let blocked_direct = rank_download_routes(
            canonical,
            &[
                (canonical.to_string(), None),
                (m0.clone(), Some(Duration::from_millis(410))),
                (m1.clone(), Some(Duration::from_millis(150))),
                (m2.clone(), Some(Duration::from_millis(620))),
            ],
        );
        assert_eq!(blocked_direct[0], m1);
        assert_eq!(blocked_direct[1], m0);
        assert_eq!(blocked_direct[2], m2);
        assert_eq!(blocked_direct.last().map(String::as_str), Some(canonical));
        assert_eq!(blocked_direct.len(), 1 + GITHUB_MIRROR_PREFIXES.len());
    }

    #[test]
    fn slow_speed_monitor_respects_grace_window_and_threshold() {
        let t0 = Instant::now();
        let mut mon = SlowSpeedMonitor::new(t0);

        // Under 6s grace period -> never aborts even if slow.
        for sec in 1..=5 {
            assert!(mon
                .record_and_check(t0 + Duration::from_secs(sec), sec * 20 * 1024)
                .is_none());
        }
        // At 6s, recent 5s speed is 20 KiB/s (< 150 KiB/s) -> aborts.
        let slow = mon.record_and_check(t0 + Duration::from_secs(6), 6 * 20 * 1024);
        assert!(slow.is_some());

        // Fast stream (>= 200 KiB/s) -> never aborts.
        let mut fast_mon = SlowSpeedMonitor::new(t0);
        for sec in 1..=8 {
            assert!(fast_mon
                .record_and_check(t0 + Duration::from_secs(sec), sec * 250 * 1024)
                .is_none());
        }
    }

    #[test]
    fn html_detection_rejects_error_pages_and_allows_pe_or_json() {
        assert!(looks_like_html(b"<!DOCTYPE html><html><body>502</body></html>"));
        assert!(looks_like_html(b"  \r\n<html><head><title>Blocked</title></head>"));
        assert!(!looks_like_html(b"MZ\x90\x00\x03\x00\x00\x00"));
        assert!(!looks_like_html(b"{\"version\":\"2.3.0\"}"));
    }

    #[test]
    fn c2_last_update_result_read_compacts_valid_json_and_ignores_invalid() {
        let dir = std::env::temp_dir().join(format!("qlink-upd-res-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let missing = dir.join("missing.json");
        assert_eq!(read_last_update_result_from(&missing), "");

        let valid = dir.join("last-update-result.json");
        std::fs::write(&valid, "{\n  \"ok\": true,\n  \"version\": \"2.3.2\",\n  \"ts\": 1735523952\n}").unwrap();
        let compact = read_last_update_result_from(&valid);
        assert!(compact.contains("\"ok\":true"));
        assert!(compact.contains("\"version\":\"2.3.2\""));
        assert!(!compact.contains('\n'));

        let bad = dir.join("bad.json");
        std::fs::write(&bad, "not-json").unwrap();
        assert_eq!(read_last_update_result_from(&bad), "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn c2_build_headless_update_args_includes_required_flags() {
        let sha = "a".repeat(64);
        let dir = std::path::PathBuf::from(r"C:\Program Files\Qlink");
        let args = build_headless_update_args(Some(&dir), "2.3.2", Some(&sha));
        assert!(args.contains(&"--headless-update".to_string()));
        assert!(args.contains(&"--relaunch".to_string()));
        assert!(args.windows(2).any(|w| w == ["--install-dir", r"C:\Program Files\Qlink"]));
        assert!(args.windows(2).any(|w| w == ["--expected-version", "2.3.2"]));
        assert!(args.windows(2).any(|w| w == ["--sha256", sha.as_str()]));
    }

    #[cfg(windows)]
    #[test]
    fn detached_updater_spawn_flags_order_and_exclusivity() {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let attempts = updater_spawn_flag_attempts();
        assert_eq!(
            attempts[0],
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB
        );
        assert_eq!(attempts[1], DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        assert_eq!(attempts[2], CREATE_NEW_PROCESS_GROUP);
        // DETACHED_PROCESS must never be combined with CREATE_NO_WINDOW on Win32.
        for f in attempts {
            assert_eq!(f & CREATE_NO_WINDOW, 0);
        }
    }
}
