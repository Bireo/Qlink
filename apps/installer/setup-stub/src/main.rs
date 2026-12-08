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

const ELEVATED_RELAUNCH_FLAG: &str = "--elevated-relaunch";

fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.bytes().any(|b| b == b' ' || b == b'\t' || b == b'"') {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(windows)]
fn is_process_elevated() -> bool {
    use std::ffi::c_void;

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ELEVATION: u32 = 20;

    #[repr(C)]
    struct TokenElevation {
        token_is_elevated: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(
            process_handle: *mut c_void,
            desired_access: u32,
            token_handle: *mut *mut c_void,
        ) -> i32;
        fn GetTokenInformation(
            token_handle: *mut c_void,
            token_information_class: u32,
            token_information: *mut c_void,
            token_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return false;
        }
        let mut elev = TokenElevation {
            token_is_elevated: 0,
        };
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TOKEN_ELEVATION,
            &mut elev as *mut _ as *mut c_void,
            std::mem::size_of::<TokenElevation>() as u32,
            &mut ret_len,
        );
        let _ = CloseHandle(token);
        ok != 0 && elev.token_is_elevated != 0
    }
}

#[cfg(windows)]
fn relaunch_elevated_via_shell_execute(self_exe: &Path, orig_args: &[String]) -> Result<(), i32> {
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

    let to_wide = |s: &str| -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };

    let mut params_parts: Vec<String> = orig_args.iter().map(|a| quote_win_arg(a)).collect();
    params_parts.push(ELEVATED_RELAUNCH_FLAG.to_string());
    let params_str = params_parts.join(" ");

    let verb = to_wide("runas");
    let file = to_wide(&self_exe.to_string_lossy());
    let params = to_wide(&params_str);
    let dir_str = self_exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let dir = to_wide(&dir_str);

    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            if dir.len() > 1 {
                dir.as_ptr()
            } else {
                std::ptr::null()
            },
            1, // SW_SHOWNORMAL
        )
    };
    if res > 32 {
        Ok(())
    } else {
        Err(res as i32)
    }
}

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
    let raw_args: Vec<String> = env::args().skip(1).collect();

    // Keep manifest asInvoker so legacy non-elevated Qlink (<1.1.8) can spawn this setup via CreateProcessW
    // without hitting ERROR_ELEVATION_REQUIRED (os error 740), then cleanly self-elevate via ShellExecuteW("runas").
    #[cfg(windows)]
    {
        let already_relaunched = raw_args
            .iter()
            .any(|a| a.eq_ignore_ascii_case(ELEVATED_RELAUNCH_FLAG));
        if !already_relaunched && !is_process_elevated() {
            match relaunch_elevated_via_shell_execute(&self_exe, &raw_args) {
                Ok(()) => return Ok(()),
                // SE_ERR_ACCESSDENIED (5) is returned when the user clicks "No" / Cancel on the UAC prompt.
                Err(5) => return Ok(()),
                Err(_) => {
                    // Fall through to non-elevated execution as a last-resort fallback.
                }
            }
        }
    }

    let orig_args: Vec<String> = raw_args
        .into_iter()
        .filter(|a| !a.eq_ignore_ascii_case(ELEVATED_RELAUNCH_FLAG))
        .collect();

    let (footer, meta) = read_footer_and_meta(&self_exe)?;

    let pid = std::process::id();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // SEC-09: Extract elevated setup UI into an ACL-hardened `%ProgramData%\Qlink\secure\setup-*`
    // directory (SYSTEM + Administrators only) instead of shared user-writable `%TEMP%`, and
    // enforce non-empty `boot_sha256` integrity verification before execution.
    let expected_boot_sha = meta.boot_sha256.trim();
    if expected_boot_sha.len() != 64 || !expected_boot_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("安装包缺少有效的引导组件 SHA-256 校验值，已拒绝执行".into());
    }
    let temp_dir = {
        #[cfg(windows)]
        {
            if is_process_elevated() {
                if let Some(pd) = env::var_os("ProgramData") {
                    let base = PathBuf::from(pd).join("Qlink").join("secure");
                    let _ = fs::create_dir_all(&base);
                    let d = base.join(format!("QlinkSetup-{pid}-{ts}"));
                    fs::create_dir_all(&d).map_err(|e| format!("创建受保护解压目录失败: {e}"))?;
                    let _ = Command::new("icacls")
                        .creation_flags(CREATE_NO_WINDOW)
                        .arg(&d)
                        .args([
                            "/inheritance:r",
                            "/grant:r",
                            "*S-1-5-18:(OI)(CI)F",
                            "/grant:r",
                            "*S-1-5-32-544:(OI)(CI)F",
                            "/Q",
                        ])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    d
                } else {
                    let d = env::temp_dir().join(format!("QlinkSetup-{pid}-{ts}"));
                    fs::create_dir_all(&d).map_err(|e| format!("创建临时解压目录失败: {e}"))?;
                    d
                }
            } else {
                let d = env::temp_dir().join(format!("QlinkSetup-{pid}-{ts}"));
                fs::create_dir_all(&d).map_err(|e| format!("创建临时解压目录失败: {e}"))?;
                d
            }
        }
        #[cfg(not(windows))]
        {
            let d = env::temp_dir().join(format!("QlinkSetup-{pid}-{ts}"));
            fs::create_dir_all(&d).map_err(|e| format!("创建临时解压目录失败: {e}"))?;
            d
        }
    };

    let extract_res = extract_tar_gz_section(
        &self_exe,
        footer.boot_offset,
        footer.boot_len,
        Some(expected_boot_sha),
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

#[cfg(test)]
mod tests {
    use super::quote_win_arg;

    #[test]
    fn quotes_windows_shell_execute_args_safely() {
        assert_eq!(quote_win_arg("--update"), "--update");
        assert_eq!(
            quote_win_arg(r"C:\Program Files\Qlink"),
            r#""C:\Program Files\Qlink""#
        );
        assert_eq!(
            quote_win_arg(r"C:\Program Files\Qlink\"),
            r#""C:\Program Files\Qlink\\""#
        );
        assert_eq!(quote_win_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_win_arg(""), r#""""#);
    }
}
