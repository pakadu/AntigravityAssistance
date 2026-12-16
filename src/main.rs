#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod enroll;
mod log;
mod startup;
mod tray;
mod triggers;

use std::path::Path;
use std::process;

use config::{exe_dir, AppConfig};

fn main() {
    init_dpi_awareness();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let enroll_mode = args.iter().any(|a| a == "--enroll");
    let child_enroll = args.iter().any(|a| a == "--child-enroll");
    let install_startup = args.iter().any(|a| a == "--install-startup");
    let no_startup = args.iter().any(|a| a == "--no-startup");
    let no_relaunch = args.iter().any(|a| a == "--no-relaunch");

    let app_dir = exe_dir();
    log::init(&app_dir);
    let initial_config = AppConfig::load_or_create(&app_dir);

    if install_startup && !enroll_mode {
        if let Err(err) = startup::ensure_startup_shortcut() {
            show_error_dialog("AntigravityCaller - Startup Shortcut Error", &err);
            process::exit(1);
        }
        return;
    }

    if enroll_mode {
        let should_run_daemon = run_enroll_command(&app_dir, child_enroll, no_startup, no_relaunch);
        if !should_run_daemon {
            return;
        }
    }

    let _instance_guard = match SingleInstanceGuard::acquire() {
        Some(guard) => guard,
        None => return,
    };

    if !enroll_mode && !enroll::models_exist(&app_dir) {
        if let Err(err) = enroll::run_enrollment(&app_dir) {
            show_error_dialog("AntigravityCaller - Enrollment Failed", &err);
            return;
        }
        if !no_startup {
            let _ = startup::ensure_startup_shortcut();
        }
    }

    let (actions, trigger_tx) = triggers::spawn_action_worker(app_dir.clone(), initial_config.clone());
    let audio = audio::spawn_audio_engine(app_dir, initial_config, trigger_tx);

    if let Err(err) = tray::run_tray_loop(audio, actions) {
        show_error_dialog("AntigravityCaller - Tray Error", &err);
    }
}

fn run_enroll_command(
    app_dir: &Path,
    child_enroll: bool,
    no_startup: bool,
    no_relaunch: bool,
) -> bool {
    let _ = child_enroll;
    #[cfg(windows)]
    let ipc_guard = if !child_enroll {
        DaemonSuspendGuard::suspend_if_running()
    } else {
        None
    };

    #[cfg(windows)]
    let daemon_was_running = ipc_guard.is_some();
    #[cfg(not(windows))]
    let daemon_was_running = false;

    if let Err(err) = enroll::run_enrollment(app_dir) {
        show_error_dialog("AntigravityCaller - Enrollment Failed", &err);
        process::exit(1);
    }

    if !no_startup {
        let _ = startup::ensure_startup_shortcut();
    }

    !child_enroll && !no_relaunch && !daemon_was_running
}

fn init_dpi_awareness() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn show_error_dialog(title: &str, message: &str) {
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let msg_w: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = MessageBoxW(
            None,
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
    #[cfg(not(windows))]
    {
        eprintln!("{title}: {message}");
    }
}

struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

impl SingleInstanceGuard {
    fn acquire() -> Option<Self> {
        #[cfg(windows)]
        unsafe {
            use windows::core::w;
            use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
            use windows::Win32::System::Threading::CreateMutexW;

            let handle =
                CreateMutexW(None, false, w!("Local\\AntigravityCaller_SingleInstance")).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
        #[cfg(not(windows))]
        {
            Some(Self {})
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
struct DaemonSuspendGuard {
    hwnd: windows::Win32::Foundation::HWND,
}

#[cfg(windows)]
impl DaemonSuspendGuard {
    fn suspend_if_running() -> Option<Self> {
        unsafe {
            use windows::core::w;
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};

            let hwnd = FindWindowW(w!("AntigravityCallerTrayClass"), None).ok()?;
            if hwnd.is_invalid() {
                return None;
            }
            let _ = PostMessageW(
                Some(hwnd),
                tray::WM_APP_SUSPEND_ENROLL,
                WPARAM(0),
                LPARAM(0),
            );
            std::thread::sleep(std::time::Duration::from_millis(200));
            Some(Self { hwnd })
        }
    }
}

#[cfg(windows)]
impl Drop for DaemonSuspendGuard {
    fn drop(&mut self) {
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

            let _ = PostMessageW(
                Some(self.hwnd),
                tray::WM_APP_RESUME_ENROLL,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}
