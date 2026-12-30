mod win_sys;

use qlink_sfx_common::{
    extract_tar_gz_section, read_footer_and_meta, sha256_file_hex, write_uninstaller_from_setup,
};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupMode {
    Install,
    Update,
    Uninstall,
}

#[derive(Clone, Debug)]
struct ParsedArgs {
    mode: SetupMode,
    payload_exe: PathBuf,
    cleanup_marker: Option<PathBuf>,
    install_dir: Option<PathBuf>,
    wait_pid: Option<u32>,
    theme: Option<String>,
    pos_x: Option<i32>,
    pos_y: Option<i32>,
    relaunch: bool,
    elevated_auto_start: bool,
    desktop_shortcut: bool,
    autostart: bool,
    launch_after: bool,
    keep_data: bool,
    legacy_silent: bool,
    handed_off_from_app: bool,
    headless_update: bool,
    expected_version: Option<String>,
    expected_sha256: Option<String>,
}

fn parse_cli_args_from(raw: &[String], default_payload_exe: PathBuf) -> ParsedArgs {
    let mut mode = SetupMode::Install;
    let mut payload_exe = default_payload_exe;
    let mut cleanup_marker = None;
    let mut install_dir = None;
    let mut wait_pid = None;
    let mut theme = None;
    let mut pos_x = None;
    let mut pos_y = None;
    let mut relaunch = false;
    let mut elevated_auto_start = false;
    let mut desktop_shortcut = true;
    let mut autostart = false;
    let mut launch_after = true;
    let mut keep_data = true;
    let mut legacy_silent = false;
    let mut handed_off_from_app = false;
    let mut headless_update = false;
    let mut expected_version = None;
    let mut expected_sha256 = None;

    let mut i = 0;
    while i < raw.len() {
        let arg = raw[i].as_str();
        match arg {
            "/S" | "/s" | "--silent" => {
                mode = SetupMode::Update;
                legacy_silent = true;
                relaunch = true;
            }
            "--headless-update" => {
                mode = SetupMode::Update;
                headless_update = true;
                relaunch = true;
            }
            "--update" => {
                mode = SetupMode::Update;
                relaunch = true;
                handed_off_from_app = true;
            }
            "--uninstall" => {
                mode = SetupMode::Uninstall;
            }
            "--elevated-install" => {
                elevated_auto_start = true;
            }
            "--elevated-uninstall" => {
                mode = SetupMode::Uninstall;
                elevated_auto_start = true;
            }
            "--relaunch" => {
                relaunch = true;
            }
            "--expected-version" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        expected_version = Some(trimmed.to_string());
                    }
                }
            }
            "--sha256" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        expected_sha256 = Some(trimmed.to_ascii_lowercase());
                    }
                }
            }
            "--payload-exe" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    payload_exe = PathBuf::from(v);
                }
            }
            "--cleanup-marker" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    cleanup_marker = Some(PathBuf::from(v));
                }
            }
            "--install-dir" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    install_dir = Some(PathBuf::from(v));
                }
            }
            "--wait-pid" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    wait_pid = v.parse::<u32>().ok();
                }
            }
            "--theme" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    let lower = v.trim().to_ascii_lowercase();
                    if lower == "dark" || lower == "light" {
                        theme = Some(lower);
                    }
                }
            }
            "--x" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    pos_x = v.parse::<i32>().ok();
                }
            }
            "--y" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    pos_y = v.parse::<i32>().ok();
                }
            }
            "--desktop-shortcut" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    desktop_shortcut = v != "0" && !v.eq_ignore_ascii_case("false");
                }
            }
            "--autostart" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    autostart = v == "1" || v.eq_ignore_ascii_case("true");
                }
            }
            "--launch-after" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    launch_after = v != "0" && !v.eq_ignore_ascii_case("false");
                }
            }
            "--keep-data" => {
                i += 1;
                if let Some(v) = raw.get(i) {
                    keep_data = v != "0" && !v.eq_ignore_ascii_case("false");
                }
            }
            _ => {}
        }
        i += 1;
    }

    ParsedArgs {
        mode,
        payload_exe,
        cleanup_marker,
        install_dir,
        wait_pid,
        theme,
        pos_x,
        pos_y,
        relaunch,
        elevated_auto_start,
        desktop_shortcut,
        autostart,
        launch_after,
        keep_data,
        legacy_silent,
        handed_off_from_app,
        headless_update,
        expected_version,
        expected_sha256,
    }
}

fn parse_cli_args() -> ParsedArgs {
    let raw: Vec<String> = env::args().skip(1).collect();
    let default_exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("Qlink-setup.exe"));
    parse_cli_args_from(&raw, default_exe)
}

fn is_cross_device_move_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        err.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
    }
    #[cfg(not(windows))]
    {
        err.raw_os_error() == Some(18) // EXDEV
    }
}

fn move_path_with_copy_fallback(src: &Path, dst: &Path) -> Result<(), String> {
    let rename_err = match fs::rename(src, dst) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if !is_cross_device_move_error(&rename_err) {
        return Err(format!(
            "重命名 {} -> {} 失败: {rename_err}",
            src.display(),
            dst.display()
        ));
    }
    if src.is_dir() {
        copy_dir_recursive(src, dst)?;
        if let Err(e) = fs::remove_dir_all(src) {
            let _ = fs::remove_dir_all(dst);
            return Err(format!("跨卷移动后移除源目录 {} 失败: {e}", src.display()));
        }
        if src.exists() {
            let _ = fs::remove_dir_all(dst);
            return Err(format!("跨卷移动后源目录仍存在: {}", src.display()));
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目标目录失败: {e}"))?;
        }
        fs::copy(src, dst).map_err(|e| format!("复制 {} 失败: {e}", dst.display()))?;
        if let Err(e) = fs::remove_file(src) {
            let _ = fs::remove_file(dst);
            return Err(format!("跨卷移动后移除源文件 {} 失败: {e}", src.display()));
        }
        if src.exists() {
            let _ = fs::remove_file(dst);
            return Err(format!("跨卷移动后源文件仍存在: {}", src.display()));
        }
        Ok(())
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("创建目录 {} 失败: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("读取目录 {} 失败: {e}", src.display()))? {
        let entry = entry.map_err(|e| format!("枚举目录项失败: {e}"))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| format!("复制文件 {} 失败: {e}", to.display()))?;
        }
    }
    Ok(())
}

/// Atomically swaps staged update entries into `target_dir` using `.update-bak`, rolling back every
/// swapped entry automatically if any file fails to move (e.g., sharing violation or ACL error).
fn swap_staged_update(target_dir: &Path, staging_dir: &Path) -> Result<(), String> {
    let bak_dir = target_dir.join(".update-bak");
    let _ = fs::remove_dir_all(&bak_dir);
    fs::create_dir_all(&bak_dir).map_err(|e| format!("创建回滚备份目录失败: {e}"))?;

    let mut staged_names = Vec::new();
    for entry in fs::read_dir(staging_dir).map_err(|e| format!("读取暂存目录失败: {e}"))? {
        let entry = entry.map_err(|e| format!("读取暂存项失败: {e}"))?;
        staged_names.push(entry.file_name());
    }
    if staged_names.is_empty() {
        let _ = fs::remove_dir_all(&bak_dir);
        return Err("更新暂存目录为空，已中止替换".into());
    }

    let mut swapped: Vec<(std::ffi::OsString, bool)> = Vec::new();
    let mut swap_err: Option<String> = None;

    for name in staged_names {
        let staged_item = staging_dir.join(&name);
        let dst_item = target_dir.join(&name);
        let bak_item = bak_dir.join(&name);
        let had_prev = dst_item.exists();

        // Same-volume backup MUST be an atomic rename; never fall back to copy + best-effort
        // delete, which would half-delete locked directories and corrupt the installation.
        if had_prev {
            if let Err(e) = fs::rename(&dst_item, &bak_item) {
                swap_err = Some(format!("备份旧文件 {:?} 失败: {e}", name));
                break;
            }
            if dst_item.exists() {
                swap_err = Some(format!("备份旧文件 {:?} 后原路径仍存在", name));
                break;
            }
        }
        if let Err(e) = move_path_with_copy_fallback(&staged_item, &dst_item) {
            if dst_item.is_dir() {
                let _ = fs::remove_dir_all(&dst_item);
            } else if dst_item.exists() {
                let _ = fs::remove_file(&dst_item);
            }
            if had_prev && bak_item.exists() {
                let _ = fs::rename(&bak_item, &dst_item);
            }
            swap_err = Some(format!("写入新文件 {:?} 失败: {e}", name));
            break;
        }
        swapped.push((name, had_prev));
    }

    if let Some(err) = swap_err {
        for (name, had_prev) in swapped.into_iter().rev() {
            let dst_item = target_dir.join(&name);
            let bak_item = bak_dir.join(&name);
            if dst_item.is_dir() {
                let _ = fs::remove_dir_all(&dst_item);
            } else if dst_item.exists() {
                let _ = fs::remove_file(&dst_item);
            }
            if had_prev && bak_item.exists() {
                let _ = fs::rename(&bak_item, &dst_item);
            }
        }
        let _ = fs::remove_dir_all(&bak_dir);
        return Err(err);
    }

    let _ = fs::remove_dir_all(&bak_dir);
    Ok(())
}

/// 100% pure-Rust headless transactional self-updater (ZERO WebView2, Session 0 `LOCAL SYSTEM` safe).
/// Stages & verifies payload BEFORE stopping Qlink, swaps atomically with `.update-bak` rollback,
/// records `last-update-result.json`, starts `QlinkHostService`, and relaunches `Qlink.exe` in Session 1+.
fn run_headless_update(args: &ParsedArgs) -> i32 {
    let target_dir = args
        .install_dir
        .clone()
        .or_else(|| win_sys::detect_existing_install().map(|e| e.install_dir))
        .unwrap_or_else(win_sys::default_install_dir);

    let fallback_ver = args
        .expected_version
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());

    let outcome: Result<String, String> = (|| {
        if let Some(ref want_sha) = args.expected_sha256 {
            if want_sha.len() == 64 {
                let actual_sha = sha256_file_hex(&args.payload_exe)?;
                if !actual_sha.eq_ignore_ascii_case(want_sha) {
                    return Err(format!(
                        "安装包 SHA-256 校验失败 (expected {want_sha}, actual {actual_sha})"
                    ));
                }
            }
        }
        let (footer, meta) = read_footer_and_meta(&args.payload_exe)?;
        if footer.app_len == 0 {
            return Err("安装包未包含应用数据段".into());
        }
        let version = if !meta.version.trim().is_empty() {
            meta.version.clone()
        } else {
            fallback_ver.clone()
        };

        // Step 1: Stage & verify payload BEFORE stopping any running Qlink service/process!
        fs::create_dir_all(&target_dir)
            .map_err(|e| format!("无法创建安装目录 {}: {e}", target_dir.display()))?;
        let staging_dir = target_dir.join(".staging-update");
        let _ = fs::remove_dir_all(&staging_dir);
        fs::create_dir_all(&staging_dir)
            .map_err(|e| format!("创建更新暂存目录失败: {e}"))?;

        let extract_res = extract_tar_gz_section(
            &args.payload_exe,
            footer.app_offset,
            footer.app_len,
            if meta.app_sha256.len() == 64 {
                Some(meta.app_sha256.as_str())
            } else {
                None
            },
            &staging_dir,
            meta.app_uncompressed_bytes,
            |_, _, _| {},
        );
        if let Err(e) = extract_res {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(format!("校验或解压更新包失败: {e}"));
        }

        // Step 2 & 3: Gracefully close user-session Qlink.exe (cleans tray icon) & stop QlinkHostService.
        if let Some(pid) = args.wait_pid {
            win_sys::wait_for_pid_exit(pid, 6000);
        }
        win_sys::stop_qlink_processes();
        std::thread::sleep(std::time::Duration::from_millis(240));
        win_sys::repair_install_dir_acls(&target_dir);

        // Step 4: Atomic transactional swap with automatic rollback on failure.
        if let Err(swap_err) = swap_staged_update(&target_dir, &staging_dir) {
            let _ = fs::remove_dir_all(&staging_dir);
            // Rollback succeeded -> bring old service back online so the machine stays reachable!
            let _ = win_sys::install_host_service(&target_dir);
            return Err(swap_err);
        }
        let _ = fs::remove_dir_all(&staging_dir);

        // Step 5: Refresh uninstaller, registry metadata, ACLs, and start SYSTEM QlinkHostService.
        let main_exe = target_dir.join("Qlink.exe");
        let uninstaller_exe = target_dir.join("uninstall.exe");
        let _ = write_uninstaller_from_setup(&args.payload_exe, &uninstaller_exe);
        win_sys::repair_install_dir_acls(&target_dir);
        let all_users = win_sys::is_process_elevated() && win_sys::is_system_program_dir(&target_dir);
        let est_kb = ((meta.app_uncompressed_bytes / 1024).max(2048)) as u32;
        win_sys::write_uninstall_registry(
            all_users,
            &target_dir,
            &version,
            est_kb,
            &main_exe,
            &uninstaller_exe,
        );
        let _ = win_sys::install_host_service(&target_dir);
        win_sys::refresh_shell_icons();

        // Step 6: Relaunch Qlink.exe minimized in the active interactive user session (never as SYSTEM).
        if args.relaunch && main_exe.exists() {
            let _ = win_sys::launch_installed_qlink(&main_exe, true);
        }
        Ok(version)
    })();

    match outcome {
        Ok(ver) => {
            win_sys::write_last_update_result(true, &ver, "ok");
            0
        }
        Err(err) => {
            eprintln!("[qlink-setup] headless update failed: {err}");
            win_sys::write_last_update_result(false, &fallback_ver, &err);
            1
        }
    }
}

struct SetupState {
    args: ParsedArgs,
    version: String,
    required_bytes: u64,
    resolved_dark: bool,
    existing_install_dir: Option<PathBuf>,
    existing_version: Option<String>,
    busy: Mutex<bool>,
    installed_exe: Mutex<Option<PathBuf>>,
}

#[derive(Serialize)]
struct SetupInitPayload {
    mode: SetupMode,
    version: String,
    theme: String,
    default_install_dir: String,
    existing_installed: bool,
    existing_version: Option<String>,
    free_bytes: Option<u64>,
    required_bytes: u64,
    requires_elevation: bool,
    is_elevated: bool,
    auto_start: bool,
    initial_progress: u32,
    desktop_shortcut: bool,
    autostart: bool,
    launch_after: bool,
    keep_data: bool,
}

#[derive(Serialize)]
struct DirProbeResult {
    path: String,
    free_bytes: Option<u64>,
    requires_elevation: bool,
    valid: bool,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
struct SetupProgressEvent {
    progress: u32,
    stage: String,
    status: String,
    done: bool,
    error: Option<String>,
    auto_launching: bool,
}

#[derive(Deserialize)]
struct InstallRequest {
    install_dir: String,
    desktop_shortcut: bool,
    autostart: bool,
    launch_after: bool,
}

#[derive(Deserialize)]
struct UninstallRequest {
    keep_data: bool,
}

fn validate_install_dir(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("请选择有效的安装路径".into());
    }
    let p = PathBuf::from(trimmed);
    if !p.is_absolute() {
        return Err("安装路径必须是完整的绝对路径".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.len() <= 3 || lower == r"c:\windows" || lower.starts_with(r"c:\windows\") {
        return Err("不能安装到系统根目录或 Windows 系统目录".into());
    }
    Ok(p)
}

#[tauri::command]
fn get_setup_init(state: State<'_, SetupState>) -> SetupInitPayload {
    let default_dir = state
        .args
        .install_dir
        .clone()
        .or_else(|| state.existing_install_dir.clone())
        .unwrap_or_else(win_sys::default_install_dir);

    let free_bytes = win_sys::get_disk_free_bytes(&default_dir);
    let requires_elevation = win_sys::dir_requires_elevation(&default_dir);
    let auto_start =
        state.args.mode == SetupMode::Update || state.args.elevated_auto_start;
    let initial_progress = if state.args.mode == SetupMode::Update && state.args.handed_off_from_app && !state.args.legacy_silent {
        90
    } else if auto_start {
        12
    } else {
        0
    };

    SetupInitPayload {
        mode: state.args.mode.clone(),
        version: state.version.clone(),
        theme: if state.resolved_dark { "dark" } else { "light" }.into(),
        default_install_dir: default_dir.to_string_lossy().to_string(),
        existing_installed: state.existing_install_dir.is_some(),
        existing_version: state.existing_version.clone(),
        free_bytes,
        required_bytes: state.required_bytes,
        requires_elevation,
        is_elevated: win_sys::is_process_elevated(),
        auto_start,
        initial_progress,
        desktop_shortcut: state.args.desktop_shortcut,
        autostart: state.args.autostart,
        launch_after: state.args.launch_after,
        keep_data: state.args.keep_data,
    }
}

#[tauri::command]
fn probe_install_dir(path: String) -> DirProbeResult {
    match validate_install_dir(&path) {
        Ok(valid_path) => DirProbeResult {
            path: valid_path.to_string_lossy().to_string(),
            free_bytes: win_sys::get_disk_free_bytes(&valid_path),
            requires_elevation: win_sys::dir_requires_elevation(&valid_path),
            valid: true,
            error: None,
        },
        Err(e) => DirProbeResult {
            path,
            free_bytes: None,
            requires_elevation: false,
            valid: false,
            error: Some(e),
        },
    }
}

#[tauri::command]
fn pick_install_dir(current: String) -> Option<DirProbeResult> {
    let mut dialog = rfd::FileDialog::new().set_title("选择 Qlink 安装位置");
    let cur_path = PathBuf::from(current.trim());
    if cur_path.exists() {
        dialog = dialog.set_directory(&cur_path);
    } else if let Some(parent) = cur_path.parent() {
        if parent.exists() {
            dialog = dialog.set_directory(parent);
        }
    }
    let picked = dialog.pick_folder()?;
    // If user selected a general folder (e.g. D:\Apps) not already named Qlink, append \Qlink cleanly
    let final_dir = if picked
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case("Qlink"))
        .unwrap_or(false)
    {
        picked
    } else {
        picked.join("Qlink")
    };
    Some(probe_install_dir(final_dir.to_string_lossy().to_string()))
}

#[tauri::command]
fn resize_setup_window(app: AppHandle, height: f64) -> Result<(), String> {
    let clamped = height.clamp(192.0, 340.0);
    if let Some(win) = app.get_webview_window("main") {
        win.set_size(tauri::Size::Logical(tauri::LogicalSize::new(376.0, clamped)))
            .map_err(|e| format!("调整窗口尺寸失败: {e}"))?;
        win_sys::apply_transparent_rounded_region(&win, 20.0);
    }
    Ok(())
}

fn emit_progress(
    app: &AppHandle,
    progress: u32,
    stage: &str,
    status: &str,
    done: bool,
    error: Option<String>,
    auto_launching: bool,
) {
    let _ = app.emit(
        "setup-progress",
        SetupProgressEvent {
            progress,
            stage: stage.to_string(),
            status: status.to_string(),
            done,
            error,
            auto_launching,
        },
    );
}

#[tauri::command]
fn start_install(
    app: AppHandle,
    state: State<'_, SetupState>,
    req: InstallRequest,
) -> Result<String, String> {
    let target_dir = validate_install_dir(&req.install_dir)?;

    if win_sys::dir_requires_elevation(&target_dir) {
        let mut args = vec![
            if state.args.mode == SetupMode::Update {
                "--update".to_string()
            } else {
                "--elevated-install".to_string()
            },
            "--install-dir".to_string(),
            target_dir.to_string_lossy().to_string(),
            "--desktop-shortcut".to_string(),
            if req.desktop_shortcut { "1" } else { "0" }.to_string(),
            "--autostart".to_string(),
            if req.autostart { "1" } else { "0" }.to_string(),
            "--launch-after".to_string(),
            if req.launch_after { "1" } else { "0" }.to_string(),
            "--theme".to_string(),
            if state.resolved_dark { "dark" } else { "light" }.to_string(),
        ];
        if state.args.mode == SetupMode::Update {
            args.push("--elevated-install".to_string());
        }
        if let Some(pid) = state.args.wait_pid {
            args.push("--wait-pid".to_string());
            args.push(pid.to_string());
        }
        win_sys::relaunch_elevated(&state.args.payload_exe, &args)?;
        let handle = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            handle.exit(0);
        });
        return Ok("elevating".into());
    }

    {
        let mut busy = state.busy.lock().unwrap_or_else(|e| e.into_inner());
        if *busy {
            return Ok("running".into());
        }
        *busy = true;
    }

    let payload_exe = state.args.payload_exe.clone();
    let wait_pid = state.args.wait_pid;
    let is_update = state.args.mode == SetupMode::Update;
    let handed_off = state.args.handed_off_from_app && !state.args.legacy_silent;
    let version = state.version.clone();
    let desktop_shortcut = req.desktop_shortcut;
    let autostart = req.autostart;
    let launch_after = if is_update {
        state.args.relaunch || req.launch_after
    } else {
        req.launch_after
    };
    let app_handle = app.clone();

    std::thread::spawn(move || {
        let base_pct: u32 = if is_update && handed_off { 90 } else { 10 };
        let span_pct: u32 = 96u32.saturating_sub(base_pct).max(4);

        let result = (|| -> Result<PathBuf, String> {
            emit_progress(
                &app_handle,
                base_pct,
                "preparing",
                if is_update {
                    "正在准备替换 Qlink 更新文件..."
                } else {
                    "正在准备安装环境..."
                },
                false,
                None,
                false,
            );

            if let Some(pid) = wait_pid {
                win_sys::wait_for_pid_exit(pid, 6000);
            }
            win_sys::stop_qlink_processes();
            std::thread::sleep(std::time::Duration::from_millis(240));
            win_sys::repair_install_dir_acls(&target_dir);

            let (footer, meta) = read_footer_and_meta(&payload_exe)?;
            if footer.app_len == 0 {
                return Err("当前程序仅用于卸载，未包含安装包数据".into());
            }

            let mut last_emitted = base_pct;
            extract_tar_gz_section(
                &payload_exe,
                footer.app_offset,
                footer.app_len,
                if meta.app_sha256.len() == 64 {
                    Some(meta.app_sha256.as_str())
                } else {
                    None
                },
                &target_dir,
                meta.app_uncompressed_bytes,
                |done_bytes, total_bytes, rel_name| {
                    let frac = if total_bytes > 0 {
                        (done_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0)
                    } else {
                        0.5
                    };
                    let pct = base_pct + ((frac * (span_pct as f64 - 4.0)) as u32);
                    if pct > last_emitted {
                        last_emitted = pct;
                        let label = if is_update {
                            format!("正在更新 Qlink v{version} · {rel_name}")
                        } else {
                            format!("正在安装 Qlink v{version} · {rel_name}")
                        };
                        emit_progress(&app_handle, pct, "extracting", &label, false, None, false);
                    }
                },
            )?;

            emit_progress(
                &app_handle,
                97,
                "configuring",
                "正在创建快捷方式与系统注册项...",
                false,
                None,
                false,
            );

            let main_exe = target_dir.join("Qlink.exe");
            let uninstaller_exe = target_dir.join("uninstall.exe");
            let _ = write_uninstaller_from_setup(&payload_exe, &uninstaller_exe);

            let all_users = win_sys::is_process_elevated() && win_sys::is_system_program_dir(&target_dir);
            if let Some(sm_lnk) = win_sys::start_menu_shortcut_path(all_users) {
                let _ = win_sys::create_shortcut(&sm_lnk, &main_exe, &target_dir, "Qlink 远程桌面");
            }
            if desktop_shortcut || (is_update && win_sys::desktop_shortcut_path(all_users).map(|p| p.exists()).unwrap_or(false)) {
                if let Some(desk_lnk) = win_sys::desktop_shortcut_path(all_users) {
                    let _ = win_sys::create_shortcut(&desk_lnk, &main_exe, &target_dir, "Qlink 远程桌面");
                }
            }
            if !is_update {
                win_sys::set_autostart_registry(&main_exe, autostart);
            } else if win_sys::has_existing_autostart() {
                win_sys::set_autostart_registry(&main_exe, true);
            }
            // Best-effort install & start LOCAL SYSTEM QlinkHostService when elevated (no-op for non-admin/portable)
            let _ = win_sys::install_host_service(&target_dir);

            let est_kb = ((meta.app_uncompressed_bytes / 1024).max(2048)) as u32;
            win_sys::write_uninstall_registry(
                all_users,
                &target_dir,
                &version,
                est_kb,
                &main_exe,
                &uninstaller_exe,
            );
            win_sys::refresh_shell_icons();

            Ok(main_exe)
        })();

        {
            let st = app_handle.state::<SetupState>();
            *st.busy.lock().unwrap_or_else(|e| e.into_inner()) = false;
            if let Ok(ref exe) = result {
                *st.installed_exe.lock().unwrap_or_else(|e| e.into_inner()) = Some(exe.clone());
            }
        }

        match result {
            Ok(main_exe) => {
                if launch_after {
                    emit_progress(
                        &app_handle,
                        100,
                        "done",
                        if is_update {
                            "更新完成，正在打开 Qlink..."
                        } else {
                            "安装完成，正在打开 Qlink..."
                        },
                        true,
                        None,
                        true,
                    );
                    std::thread::sleep(std::time::Duration::from_millis(650));
                    let _ = win_sys::launch_installed_qlink(&main_exe, false);
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    app_handle.exit(0);
                } else {
                    emit_progress(
                        &app_handle,
                        100,
                        "done",
                        &format!("Qlink v{version} 已安装完成"),
                        true,
                        None,
                        false,
                    );
                }
            }
            Err(err) => {
                emit_progress(
                    &app_handle,
                    base_pct,
                    "error",
                    if is_update {
                        "更新未能完成"
                    } else {
                        "安装未能完成"
                    },
                    false,
                    Some(err),
                    false,
                );
            }
        }
    });

    Ok("started".into())
}

#[tauri::command]
fn start_uninstall(
    app: AppHandle,
    state: State<'_, SetupState>,
    req: UninstallRequest,
) -> Result<String, String> {
    let target_dir = state
        .args
        .install_dir
        .clone()
        .or_else(|| state.existing_install_dir.clone())
        .or_else(|| state.args.payload_exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(win_sys::default_install_dir);

    if win_sys::dir_requires_elevation(&target_dir) {
        let args = vec![
            "--elevated-uninstall".to_string(),
            "--install-dir".to_string(),
            target_dir.to_string_lossy().to_string(),
            "--keep-data".to_string(),
            if req.keep_data { "1" } else { "0" }.to_string(),
            "--theme".to_string(),
            if state.resolved_dark { "dark" } else { "light" }.to_string(),
        ];
        win_sys::relaunch_elevated(&state.args.payload_exe, &args)?;
        let handle = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            handle.exit(0);
        });
        return Ok("elevating".into());
    }

    {
        let mut busy = state.busy.lock().unwrap_or_else(|e| e.into_inner());
        if *busy {
            return Ok("running".into());
        }
        *busy = true;
    }

    let cleanup_marker = state.args.cleanup_marker.clone();
    let keep_data = req.keep_data;
    let app_handle = app.clone();

    std::thread::spawn(move || {
        emit_progress(
            &app_handle,
            18,
            "stopping",
            "正在关闭运行中的 Qlink 进程...",
            false,
            None,
            false,
        );
        win_sys::uninstall_host_service(Some(&target_dir));
        win_sys::stop_qlink_processes();
        std::thread::sleep(std::time::Duration::from_millis(320));
        win_sys::repair_install_dir_acls(&target_dir);

        emit_progress(
            &app_handle,
            46,
            "removing",
            "正在清理快捷方式与系统注册项...",
            false,
            None,
            false,
        );
        win_sys::remove_shortcuts();
        win_sys::set_autostart_registry(&target_dir.join("Qlink.exe"), false);
        win_sys::remove_uninstall_registry();

        emit_progress(
            &app_handle,
            72,
            "removing",
            "正在移除 Qlink 程序文件...",
            false,
            None,
            false,
        );
        if target_dir.exists() {
            if let Ok(entries) = fs::read_dir(&target_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    // uninstall.exe itself is cleaned up by the stub after exit
                    if p.file_name()
                        .map(|n| n.to_string_lossy().eq_ignore_ascii_case("uninstall.exe"))
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    if p.is_dir() {
                        let _ = fs::remove_dir_all(&p);
                    } else {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        }

        if !keep_data {
            emit_progress(
                &app_handle,
                88,
                "removing",
                "正在清除本地配置与设备身份...",
                false,
                None,
                false,
            );
            win_sys::remove_user_data_dirs();
        }

        if let Some(marker) = cleanup_marker {
            let _ = fs::write(marker, target_dir.to_string_lossy().as_bytes());
        }
        win_sys::refresh_shell_icons();

        {
            let st = app_handle.state::<SetupState>();
            *st.busy.lock().unwrap_or_else(|e| e.into_inner()) = false;
        }

        emit_progress(
            &app_handle,
            100,
            "done",
            "Qlink 已卸载完成",
            true,
            None,
            false,
        );
    });

    Ok("started".into())
}

#[tauri::command]
fn launch_qlink_and_exit(app: AppHandle, state: State<'_, SetupState>) -> Result<(), String> {
    let exe = state
        .installed_exe
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .or_else(|| {
            state
                .existing_install_dir
                .as_ref()
                .map(|d| d.join("Qlink.exe"))
        })
        .unwrap_or_else(|| win_sys::default_install_dir().join("Qlink.exe"));
    win_sys::launch_installed_qlink(&exe, false)?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
fn show_setup_window(app: AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        win_sys::apply_transparent_rounded_region(&win, 20.0);
        let _ = win.show();
        let _ = win.set_focus();
    }
}

#[tauri::command]
fn close_setup(app: AppHandle, state: State<'_, SetupState>) {
    let busy = *state.busy.lock().unwrap_or_else(|e| e.into_inner());
    if !busy {
        app.exit(0);
    }
}

pub fn run() {
    let args = parse_cli_args();
    // C2: Intercept `--headless-update` BEFORE initializing Tauri/WebView2 so Session 0
    // (`LOCAL SYSTEM`) unattended updates run 100% pure Rust with zero WebView2/UAC failures.
    if args.headless_update {
        let exit_code = run_headless_update(&args);
        std::process::exit(exit_code);
    }
    let meta = read_footer_and_meta(&args.payload_exe).ok().map(|(_, m)| m);
    let version = meta
        .as_ref()
        .map(|m| m.version.clone())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    let required_bytes = meta
        .as_ref()
        .map(|m| m.app_uncompressed_bytes)
        .filter(|&b| b > 0)
        .unwrap_or(64 * 1024 * 1024);

    let resolved_dark = match args.theme.as_deref() {
        Some("dark") => true,
        Some("light") => false,
        _ => win_sys::detect_windows_dark_theme(),
    };
    let existing = win_sys::detect_existing_install();

    let pos_x = args.pos_x;
    let pos_y = args.pos_y;
    let state = SetupState {
        args,
        version,
        required_bytes,
        resolved_dark,
        existing_install_dir: existing.as_ref().map(|e| e.install_dir.clone()),
        existing_version: existing.and_then(|e| e.version),
        busy: Mutex::new(false),
        installed_exe: Mutex::new(None),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            if let Some(win) = app.get_webview_window("main") {
                win_sys::apply_window_theme_chrome(&win, resolved_dark);
                win_sys::apply_transparent_rounded_region(&win, 20.0);
                if let (Some(x), Some(y)) = (pos_x, pos_y) {
                    let _ = win.set_position(tauri::Position::Physical(
                        tauri::PhysicalPosition::new(x, y),
                    ));
                } else {
                    let _ = win.center();
                }
            }
            // Fallback reveal timer so the setup card can never stay invisible even if WebView2 JS stalls.
            let fallback_app = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(600));
                if let Some(win) = fallback_app.get_webview_window("main") {
                    if !win.is_visible().unwrap_or(false) {
                        win_sys::apply_transparent_rounded_region(&win, 20.0);
                        let _ = win.show();
                        let _ = win.set_focus();
                    }
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(win) = window.app_handle().get_webview_window(window.label()) {
                    win_sys::apply_transparent_rounded_region(&win, 20.0);
                }
            }
            tauri::WindowEvent::CloseRequested { api, .. } => {
                let st = window.state::<SetupState>();
                let busy = *st.busy.lock().unwrap_or_else(|e| e.into_inner());
                if busy {
                    api.prevent_close();
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            get_setup_init,
            probe_install_dir,
            pick_install_dir,
            resize_setup_window,
            start_install,
            start_uninstall,
            launch_qlink_and_exit,
            show_setup_window,
            close_setup,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Qlink Setup UI");

    app.run(|_, _| {});
}

#[cfg(test)]
mod headless_update_tests {
    use super::*;

    #[test]
    fn parses_headless_update_cli_flags() {
        let argv: Vec<String> = vec![
            "--headless-update",
            "--relaunch",
            "--install-dir",
            r"C:\Program Files\Qlink",
            "--expected-version",
            "2.3.2",
            "--sha256",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_cli_args_from(&argv, PathBuf::from("setup.exe"));
        assert!(parsed.headless_update);
        assert_eq!(parsed.mode, SetupMode::Update);
        assert!(parsed.relaunch);
        assert_eq!(
            parsed.install_dir.as_deref(),
            Some(Path::new(r"C:\Program Files\Qlink"))
        );
        assert_eq!(parsed.expected_version.as_deref(), Some("2.3.2"));
        assert_eq!(
            parsed.expected_sha256.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
    }

    #[test]
    fn swap_staged_update_replaces_files_and_cleans_backup() {
        let base = env::temp_dir().join(format!("qlink-swap-ok-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let target = base.join("install");
        let staging = target.join(".staging-update");
        fs::create_dir_all(target.join("bin")).unwrap();
        fs::create_dir_all(staging.join("bin")).unwrap();

        fs::write(target.join("Qlink.exe"), b"old-exe").unwrap();
        fs::write(target.join("bin").join("qlink-host-win.exe"), b"old-host").unwrap();
        fs::write(staging.join("Qlink.exe"), b"new-exe").unwrap();
        fs::write(staging.join("bin").join("qlink-host-win.exe"), b"new-host").unwrap();

        swap_staged_update(&target, &staging).expect("swap must succeed");
        assert_eq!(fs::read(target.join("Qlink.exe")).unwrap(), b"new-exe");
        assert_eq!(
            fs::read(target.join("bin").join("qlink-host-win.exe")).unwrap(),
            b"new-host"
        );
        assert!(!target.join(".update-bak").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn swap_staged_update_rejects_empty_staging_without_touching_existing_install() {
        let base = env::temp_dir().join(format!("qlink-swap-empty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let target = base.join("install");
        let staging = target.join(".staging-update");
        fs::create_dir_all(&staging).unwrap();
        fs::write(target.join("Qlink.exe"), b"existing-good").unwrap();

        assert!(swap_staged_update(&target, &staging).is_err());
        assert_eq!(fs::read(target.join("Qlink.exe")).unwrap(), b"existing-good");
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn swap_staged_update_aborts_and_rolls_back_when_target_dir_has_locked_file() {
        use std::os::windows::fs::OpenOptionsExt;

        let base = env::temp_dir().join(format!("qlink-swap-locked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let target = base.join("install");
        let staging = target.join(".staging-update");
        fs::create_dir_all(target.join("bin")).unwrap();
        fs::create_dir_all(staging.join("bin")).unwrap();

        fs::write(target.join("aaa-first.txt"), b"old-first").unwrap();
        fs::write(target.join("bin").join("helper.dll"), b"old-dll").unwrap();
        fs::write(target.join("bin").join("qlink-host-win.exe"), b"old-host").unwrap();
        fs::write(target.join("zzz-last.exe"), b"old-last").unwrap();

        fs::write(staging.join("aaa-first.txt"), b"new-first").unwrap();
        fs::write(staging.join("bin").join("helper.dll"), b"new-dll").unwrap();
        fs::write(staging.join("bin").join("qlink-host-win.exe"), b"new-host").unwrap();
        fs::write(staging.join("zzz-last.exe"), b"new-last").unwrap();

        // Hold an exclusive handle inside `target\bin` so renaming `bin -> .update-bak\bin` fails.
        let lock_handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(target.join("bin").join("qlink-host-win.exe"))
            .expect("open lock handle");

        let err = swap_staged_update(&target, &staging)
            .expect_err("swap MUST abort when a target file is locked");
        assert!(err.contains("备份旧文件"), "unexpected error: {err}");
        drop(lock_handle);

        // Every single file (previously swapped AND locked directory siblings) must remain intact!
        assert_eq!(fs::read(target.join("aaa-first.txt")).unwrap(), b"old-first");
        assert_eq!(
            fs::read(target.join("bin").join("helper.dll")).unwrap(),
            b"old-dll"
        );
        assert_eq!(
            fs::read(target.join("bin").join("qlink-host-win.exe")).unwrap(),
            b"old-host"
        );
        assert_eq!(fs::read(target.join("zzz-last.exe")).unwrap(), b"old-last");
        assert!(!target.join(".update-bak").exists());

        let _ = fs::remove_dir_all(&base);
    }
}
