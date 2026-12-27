//! Lightweight Windows `LOCAL SYSTEM` Service (`QlinkHostService`) for full
//! `WinSta0\Winlogon` Secure Desktop access (Lock Screen capture, mouse/keyboard input,
//! UAC prompts, and Face ID auto-unlock).
//!
//! Architecture (aligned with RustDesk / UU Remote / Microsoft Session 0 guidance):
//! 1. `QlinkHostService` runs in Session 0 under `NT AUTHORITY\LocalSystem`.
//! 2. It queries `WTSGetActiveConsoleSessionId()`, duplicates its own `SYSTEM` token,
//!    binds `TokenSessionId = active_session_id`, and spawns `qlink-host-win.exe` in
//!    that interactive session on `WinSta0\Default` with full `SYSTEM` privileges.
//! 3. When the user locks the PC (`WinSta0\Winlogon`), switches sessions, or logs out,
//!    the interactive `SYSTEM` child can call `OpenInputDesktop(GENERIC_ALL)` +
//!    `SetThreadDesktop` cleanly without `ERROR_ACCESS_DENIED (5)`.

#[cfg(windows)]
use anyhow::{anyhow, Result};

pub const SERVICE_NAME: &str = "QlinkHostService";
pub const SERVICE_DISPLAY_NAME: &str = "Qlink Remote Host Service";
pub const SERVICE_DESCRIPTION: &str =
    "Enables Qlink remote desktop capture, input, and lock-screen unlock across Windows Secure Desktop (Winlogon).";

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Checks whether the current process is already running under `NT AUTHORITY\SYSTEM` (SID S-1-5-18).
#[cfg(windows)]
pub fn is_running_as_system() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, WinLocalSystemSid, PSID,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::Security::TOKEN_QUERY;

    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut sid_buf = [0u8; 68];
        let mut sid_size = sid_buf.len() as u32;
        let ok = CreateWellKnownSid(
            WinLocalSystemSid,
            None,
            PSID(sid_buf.as_mut_ptr() as *mut _),
            &mut sid_size,
        )
        .is_ok();
        let mut is_member = windows::Win32::Foundation::BOOL(0);
        if ok {
            let _ = CheckTokenMembership(
                token,
                PSID(sid_buf.as_mut_ptr() as *mut _),
                &mut is_member,
            );
        }
        let _ = CloseHandle(token);
        is_member.as_bool()
    }
}

/// Installs (or updates) and starts `QlinkHostService` running as `LOCAL SYSTEM`.
#[cfg(windows)]
pub fn install_and_start_service(extra_args: &[String]) -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::*;

    let exe = std::env::current_exe().map_err(|e| anyhow!("resolve current_exe: {e}"))?;
    let mut cmd_line = format!("\"{}\" --service", exe.display());
    for arg in extra_args {
        if arg != "--install-service" && arg != "--uninstall-service" && arg != "--service" {
            cmd_line.push(' ');
            if arg.contains(' ') {
                cmd_line.push('"');
                cmd_line.push_str(arg);
                cmd_line.push('"');
            } else {
                cmd_line.push_str(arg);
            }
        }
    }

    let svc_name_w = to_wide_null(SERVICE_NAME);
    let disp_name_w = to_wide_null(SERVICE_DISPLAY_NAME);
    let bin_path_w = to_wide_null(&cmd_line);
    let mut desc_w = to_wide_null(SERVICE_DESCRIPTION);
    // A bare install (no `--hub-url`) must NOT auto-run with default 127.0.0.1 hub / SYSTEM identity;
    // Desktop reconfigures it with real args, which enables auto-start + immediate launch.
    let configured = extra_args
        .iter()
        .any(|a| a == "--hub-url" || a.starts_with("--hub-url="));
    let start_type = if configured {
        SERVICE_AUTO_START
    } else {
        SERVICE_DEMAND_START
    };

    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)
            .map_err(|e| anyhow!("OpenSCManagerW failed (run as Administrator): {e}"))?;

        let svc = match OpenServiceW(scm, PCWSTR(svc_name_w.as_ptr()), SERVICE_ALL_ACCESS) {
            Ok(existing) => {
                let _ = ChangeServiceConfigW(
                    existing,
                    SERVICE_WIN32_OWN_PROCESS,
                    start_type,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_path_w.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR(disp_name_w.as_ptr()),
                );
                existing
            }
            Err(_) => CreateServiceW(
                scm,
                PCWSTR(svc_name_w.as_ptr()),
                PCWSTR(disp_name_w.as_ptr()),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                start_type,
                SERVICE_ERROR_NORMAL,
                PCWSTR(bin_path_w.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(), // LocalSystem
                PCWSTR::null(),
            )
            .map_err(|e| {
                let _ = CloseServiceHandle(scm);
                anyhow!("CreateServiceW failed: {e}")
            })?,
        };

        let mut sd = SERVICE_DESCRIPTIONW {
            lpDescription: windows::core::PWSTR(desc_w.as_mut_ptr()),
        };
        let _ = ChangeServiceConfig2W(
            svc,
            SERVICE_CONFIG_DESCRIPTION,
            Some(&mut sd as *mut _ as *const _),
        );

        if configured {
            let _ = StartServiceW(svc, None);
        }
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
    }
    tracing::info!(service = SERVICE_NAME, bin = %cmd_line, "Installed and started QlinkHostService (LOCAL SYSTEM)");
    Ok(())
}

/// Stops and removes `QlinkHostService`.
#[cfg(windows)]
pub fn uninstall_service() -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::*;

    let svc_name_w = to_wide_null(SERVICE_NAME);
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)
            .map_err(|e| anyhow!("OpenSCManagerW failed (run as Administrator): {e}"))?;
        if let Ok(svc) = OpenServiceW(scm, PCWSTR(svc_name_w.as_ptr()), SERVICE_ALL_ACCESS) {
            let mut status = SERVICE_STATUS::default();
            let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
            std::thread::sleep(std::time::Duration::from_millis(500));
            let _ = DeleteService(svc);
            let _ = CloseServiceHandle(svc);
        }
        let _ = CloseServiceHandle(scm);
    }
    tracing::info!(service = SERVICE_NAME, "Uninstalled QlinkHostService");
    Ok(())
}

/// Queries whether `QlinkHostService` is currently installed and running.
#[cfg(windows)]
pub fn query_service_running() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::*;
    let svc_name_w = to_wide_null(SERVICE_NAME);
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return false;
        };
        let running = match OpenServiceW(scm, PCWSTR(svc_name_w.as_ptr()), SERVICE_QUERY_STATUS) {
            Ok(svc) => {
                let mut st = SERVICE_STATUS::default();
                let ok = QueryServiceStatus(svc, &mut st).is_ok()
                    && st.dwCurrentState == SERVICE_RUNNING;
                let _ = CloseServiceHandle(svc);
                ok
            }
            Err(_) => false,
        };
        let _ = CloseServiceHandle(scm);
        running
    }
}

#[cfg(windows)]
mod scm_runtime {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary,
        TokenSessionId, TOKEN_ALL_ACCESS,
    };
    use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows::Win32::System::Services::*;
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, TerminateProcess,
        WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    static STOP_FLAG: AtomicBool = AtomicBool::new(false);
    static SESSION_BUMP: AtomicU32 = AtomicU32::new(0);
    static STATUS_HANDLE: Mutex<isize> = Mutex::new(0);
    static FORWARD_ARGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn set_service_state(state: SERVICE_STATUS_CURRENT_STATE, wait_hint_ms: u32) {
        let raw = *STATUS_HANDLE.lock().unwrap_or_else(|e| e.into_inner());
        if raw == 0 {
            return;
        }
        let handle = SERVICE_STATUS_HANDLE(raw as *mut _);
        let controls = if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
        } else {
            0
        };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls,
            dwWin32ExitCode: 0,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint_ms,
        };
        unsafe {
            let _ = SetServiceStatus(handle, &status);
        }
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut std::ffi::c_void,
        _context: *mut std::ffi::c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                STOP_FLAG.store(true, Ordering::Release);
                set_service_state(SERVICE_STOP_PENDING, 3000);
                0
            }
            SERVICE_CONTROL_SESSIONCHANGE => {
                SESSION_BUMP.fetch_add(1, Ordering::AcqRel);
                0
            }
            SERVICE_CONTROL_INTERROGATE => 0,
            _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
        }
    }

    fn spawn_child_in_session(session_id: u32) -> Result<HANDLE> {
        let exe = std::env::current_exe().map_err(|e| anyhow!("current_exe: {e}"))?;
        let extra = FORWARD_ARGS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut cmd = format!("\"{}\"", exe.display());
        for a in extra {
            if a == "--service" || a == "--install-service" || a == "--uninstall-service" {
                continue;
            }
            cmd.push(' ');
            if a.contains(' ') {
                cmd.push('"');
                cmd.push_str(&a);
                cmd.push('"');
            } else {
                cmd.push_str(&a);
            }
        }
        let mut cmd_w = to_wide_null(&cmd);
        let mut desktop_w = to_wide_null("winsta0\\default");

        unsafe {
            let mut my_token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut my_token)
                .map_err(|e| anyhow!("OpenProcessToken: {e}"))?;
            let mut dup_token = HANDLE::default();
            let dup_res = DuplicateTokenEx(
                my_token,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut dup_token,
            );
            let _ = CloseHandle(my_token);
            dup_res.map_err(|e| anyhow!("DuplicateTokenEx: {e}"))?;

            let sid = session_id;
            if let Err(e) = SetTokenInformation(
                dup_token,
                TokenSessionId,
                &sid as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            ) {
                let _ = CloseHandle(dup_token);
                return Err(anyhow!("SetTokenInformation(TokenSessionId={sid}): {e}"));
            }

            let mut si = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desktop_w.as_mut_ptr()),
                ..Default::default()
            };
            let mut pi = PROCESS_INFORMATION::default();
            let created = CreateProcessAsUserW(
                dup_token,
                PCWSTR::null(),
                PWSTR(cmd_w.as_mut_ptr()),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                PCWSTR::null(),
                &mut si,
                &mut pi,
            );
            let _ = CloseHandle(dup_token);
            created.map_err(|e| anyhow!("CreateProcessAsUserW(session={sid}): {e}"))?;
            let _ = CloseHandle(pi.hThread);
            Ok(pi.hProcess)
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        let svc_name_w = to_wide_null(SERVICE_NAME);
        let Ok(handle) = RegisterServiceCtrlHandlerExW(
            PCWSTR(svc_name_w.as_ptr()),
            Some(service_ctrl_handler),
            None,
        ) else {
            return;
        };
        if let Ok(mut g) = STATUS_HANDLE.lock() {
            *g = handle.0 as isize;
        }
        set_service_state(SERVICE_RUNNING, 0);

        let mut active_child: Option<(u32, HANDLE)> = None;
        while !STOP_FLAG.load(Ordering::Acquire) {
            let sid = WTSGetActiveConsoleSessionId();
            let valid_sid = sid != 0xFFFF_FFFF;

            // Reap exited child or terminate if active console session changed
            if let Some((child_sid, hproc)) = active_child {
                let exited = WaitForSingleObject(hproc, 0) == WAIT_OBJECT_0;
                if exited || (valid_sid && child_sid != sid) {
                    if !exited {
                        let _ = TerminateProcess(hproc, 0);
                        let _ = WaitForSingleObject(hproc, 2000);
                    }
                    let _ = CloseHandle(hproc);
                    active_child = None;
                }
            }

            if active_child.is_none() && valid_sid {
                match spawn_child_in_session(sid) {
                    Ok(hproc) => {
                        active_child = Some((sid, hproc));
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }

        if let Some((_, hproc)) = active_child.take() {
            let _ = TerminateProcess(hproc, 0);
            let _ = WaitForSingleObject(hproc, 2000);
            let _ = CloseHandle(hproc);
        }
        set_service_state(SERVICE_STOPPED, 0);
    }

    pub fn run_dispatcher(forward_args: Vec<String>) -> Result<()> {
        if let Ok(mut g) = FORWARD_ARGS.lock() {
            *g = forward_args;
        }
        let mut svc_name_w = to_wide_null(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(svc_name_w.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW::default(),
        ];
        unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr())
                .map_err(|e| anyhow!("StartServiceCtrlDispatcherW: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(windows)]
pub fn run_service_dispatcher(forward_args: Vec<String>) -> Result<()> {
    scm_runtime::run_dispatcher(forward_args)
}
