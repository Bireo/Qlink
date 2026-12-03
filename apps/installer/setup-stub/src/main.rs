#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use qlink_sfx_common::{extract_tar_gz_section, read_footer_and_meta};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn show_error_box(title: &str, msg: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }
    let to_wide = |s: &str| -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    };
    let t = to_wide(title);
    let m = to_wide(msg);
    unsafe {
        MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), 0x10);
    }
}

#[cfg(not(windows))]
fn show_error_box(title: &str, msg: &str) {
    eprintln!("{title}: {msg}");
}

#[cfg(windows)]
fn schedule_uninstall_self_cleanup(self_exe: &Path, install_dir: &Path) {
    // Only run cleanup if self_exe actually resides inside install_dir
    let self_str = self_exe.to_string_lossy().replace('"', "");
    let dir_str = install_dir.to_string_lossy().replace('"', "");
    if self_str.is_empty() || dir_str.is_empty() {
        return;
    }
    let script = format!(
        "ping 127.0.0.1 -n 2 > nul & del /F /Q \"{self_str}\" > nul 2>&1 & rmdir /S /Q \"{dir_str}\" > nul 2>&1"
    );
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = cmd.spawn();
}

fn run() -> Result<(), String> {
    let self_exe = env::current_exe().map_err(|e| format!("无法获取安装程序路径: {e}"))?;
    let (footer, meta) = read_footer_and_meta(&self_exe)?;

    let pid = std::process::id();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let temp_dir = env::temp_dir().join(format!("QlinkSetup-{pid}-{ts}"));
    fs::create_dir_all(&temp_dir).map_err(|e| format!("创建临时解压目录失败: {e}"))?;

    let extract_res = extract_tar_gz_section(
        &self_exe,
        footer.boot_offset,
        footer.boot_len,
        None,
        &temp_dir,
        0,
        |_, _, _| {},
    );
    if let Err(e) = extract_res {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(format!("初始化安装界面失败: {e}"));
    }

    let ui_exe = temp_dir.join("qlink-setup-ui.exe");
    if !ui_exe.exists() {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err("安装界面组件缺失，请重新下载安装包".into());
    }

    let cleanup_marker = temp_dir.join("cleanup_install_dir.txt");
    let orig_args: Vec<String> = env::args().skip(1).collect();

    let mut cmd = Command::new(&ui_exe);
    cmd.current_dir(&temp_dir)
        .arg("--payload-exe")
        .arg(&self_exe)
        .arg("--cleanup-marker")
        .arg(&cleanup_marker);
    if meta.is_uninstaller && !orig_args.iter().any(|a| a.eq_ignore_ascii_case("--uninstall")) {
        cmd.arg("--uninstall");
    }
    for a in &orig_args {
        cmd.arg(a);
    }

    let status = cmd
        .status()
        .map_err(|e| format!("启动安装界面进程失败: {e}"));

    let cleanup_target: Option<PathBuf> = fs::read_to_string(&cleanup_marker)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let _ = fs::remove_dir_all(&temp_dir);

    #[cfg(windows)]
    if let Some(dir) = cleanup_target {
        schedule_uninstall_self_cleanup(&self_exe, &dir);
    }

    let _ = status?;
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        show_error_box("Qlink 安装程序", &e);
        std::process::exit(1);
    }
}
