#[cfg(windows)]
pub const WM_APP_SUSPEND_ENROLL: u32 = 0x8000 + 10; // WM_APP + 10
#[cfg(windows)]
pub const WM_APP_RESUME_ENROLL: u32 = 0x8000 + 11; // WM_APP + 11

#[cfg(windows)]
pub fn run_tray_loop(
    audio: crate::audio::AudioEngineHandle,
    actions: crate::triggers::ActionWorkerHandle,
) -> Result<(), String> {
    win32::run_tray_loop(audio, actions)
}

#[cfg(not(windows))]
pub fn run_tray_loop(
    _audio: crate::audio::AudioEngineHandle,
    _actions: crate::triggers::ActionWorkerHandle,
) -> Result<(), String> {
    Err("System tray is only supported on Windows".to_string())
}

#[cfg(windows)]
mod win32 {
    use std::process::Command;
    use std::sync::mpsc::Sender;
    use std::thread;

    use windows::core::{w, BOOL, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
        GetWindowLongPtrW, LoadIconW, PostMessageW, PostQuitMessage, RegisterClassW,
        RegisterWindowMessageW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
        TrackPopupMenu, TranslateMessage, GWLP_USERDATA, HICON, ICONINFO, IDI_APPLICATION,
        MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
        TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND, WM_DESTROY,
        WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WM_SETICON, WNDCLASSW,
    };

    use super::{WM_APP_RESUME_ENROLL, WM_APP_SUSPEND_ENROLL};
    use crate::audio::{AudioCommand, AudioEngineHandle, TriggerKind};
    use crate::triggers::{ActionCommand, ActionWorkerHandle};

    const TRAY_ICON_ID: u32 = 1;
    const WM_TRAY_CALLBACK: u32 = WM_APP + 1;

    const IDM_PAUSE_RESUME: usize = 1001;
    const IDM_TEST_ANTIGRAVITY: usize = 1002;
    const IDM_REENROLL: usize = 1003;
    const IDM_RELOAD: usize = 1004;
    const IDM_EXIT: usize = 1005;

    struct TrayState {
        hwnd: HWND,
        audio: AudioEngineHandle,
        action_tx: Sender<ActionCommand>,
        paused: bool,
        enrolling: bool,
        icon_active: HICON,
        icon_paused: HICON,
        owns_icons: bool,
        taskbar_created_msg: u32,
    }

    impl Drop for TrayState {
        fn drop(&mut self) {
            if self.owns_icons {
                unsafe {
                    if !self.icon_active.is_invalid() {
                        let _ = DestroyIcon(self.icon_active);
                    }
                    if !self.icon_paused.is_invalid() {
                        let _ = DestroyIcon(self.icon_paused);
                    }
                }
            }
        }
    }

    pub fn run_tray_loop(
        audio: AudioEngineHandle,
        mut actions: ActionWorkerHandle,
    ) -> Result<(), String> {
        unsafe {
            let hmodule = GetModuleHandleW(None)
                .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
            let hinstance = hmodule.into();

            let embedded_icon = LoadIconW(Some(hinstance), PCWSTR(1usize as *const u16))
                .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());

            let class_name = w!("AntigravityCallerTrayClass");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_wnd_proc),
                hInstance: hinstance,
                hIcon: embedded_icon,
                lpszClassName: class_name,
                ..Default::default()
            };

            if RegisterClassW(&wc) == 0 {
                return Err("RegisterClassW failed".to_string());
            }

            // Hidden top-level window (NOT HWND_MESSAGE) so TaskbarCreated broadcast arrives.
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("AntigravityCaller"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

            if !embedded_icon.is_invalid() {
                let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(0)), Some(LPARAM(embedded_icon.0 as isize)));
                let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(1)), Some(LPARAM(embedded_icon.0 as isize)));
            }

            let (icon_active, icon_paused, owns_icons) = create_tray_icons();
            let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

            let mut state = Box::new(TrayState {
                hwnd,
                audio,
                action_tx: actions.sender(),
                paused: false,
                enrolling: false,
                icon_active,
                icon_paused,
                owns_icons,
                taskbar_created_msg,
            });

            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&mut *state as *mut TrayState) as isize,
            );

            add_or_modify_tray_icon(hwnd, NIM_ADD, state.current_icon(), state.tooltip());

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            remove_tray_icon(hwnd);
            state.audio.shutdown();
            actions.shutdown();
            drop(state);
            let _ = DestroyWindow(hwnd);
        }

        Ok(())
    }

    impl TrayState {
        fn current_icon(&self) -> HICON {
            if self.paused {
                self.icon_paused
            } else {
                self.icon_active
            }
        }

        fn tooltip(&self) -> &'static str {
            if self.enrolling {
                "AntigravityCaller (Enrolling...)"
            } else if self.paused {
                "AntigravityCaller (Paused)"
            } else {
                "AntigravityCaller (Listening)"
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = &mut *ptr;

        if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
            add_or_modify_tray_icon(hwnd, NIM_ADD, state.current_icon(), state.tooltip());
            return LRESULT(0);
        }

        match msg {
            WM_TRAY_CALLBACK => {
                let event = (lparam.0 as u32) & 0xFFFF;
                if event == WM_RBUTTONUP {
                    show_context_menu(hwnd, state);
                } else if event == WM_LBUTTONDBLCLK {
                    toggle_pause(state);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let cmd_id = wparam.0 & 0xFFFF;
                match cmd_id {
                    IDM_PAUSE_RESUME => toggle_pause(state),
                    IDM_TEST_ANTIGRAVITY => {
                        let _ = state
                            .action_tx
                            .send(ActionCommand::Trigger(TriggerKind::Antigravity));
                    }
                    IDM_REENROLL => start_reenroll(state),
                    IDM_RELOAD => {
                        state.audio.send(AudioCommand::Reload);
                        let _ = state.action_tx.send(ActionCommand::ReloadConfig);
                    }
                    IDM_EXIT => {
                        remove_tray_icon(hwnd);
                        PostQuitMessage(0);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_APP_SUSPEND_ENROLL => {
                state.enrolling = true;
                state.audio.send(AudioCommand::SuspendForEnroll);
                add_or_modify_tray_icon(hwnd, NIM_MODIFY, state.icon_paused, state.tooltip());
                LRESULT(0)
            }
            WM_APP_RESUME_ENROLL => {
                state.enrolling = false;
                state.audio.send(AudioCommand::ResumeFromEnroll);
                let _ = state.action_tx.send(ActionCommand::ReloadConfig);
                add_or_modify_tray_icon(hwnd, NIM_MODIFY, state.current_icon(), state.tooltip());
                LRESULT(0)
            }
            WM_DESTROY => {
                remove_tray_icon(hwnd);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe fn toggle_pause(state: &mut TrayState) {
        state.paused = !state.paused;
        state.audio.send(AudioCommand::SetPaused(state.paused));
        add_or_modify_tray_icon(
            state.hwnd,
            NIM_MODIFY,
            state.current_icon(),
            state.tooltip(),
        );
    }

    unsafe fn start_reenroll(state: &mut TrayState) {
        if state.enrolling {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };

        state.enrolling = true;
        state.audio.send(AudioCommand::SuspendForEnroll);
        add_or_modify_tray_icon(state.hwnd, NIM_MODIFY, state.icon_paused, state.tooltip());

        let hwnd_raw = state.hwnd.0 as isize;
        thread::spawn(move || {
            if let Ok(mut child) = Command::new(exe)
                .args(["--enroll", "--child-enroll"])
                .spawn()
            {
                let _ = child.wait();
            }
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let _ = PostMessageW(Some(hwnd), WM_APP_RESUME_ENROLL, WPARAM(0), LPARAM(0));
        });
    }

    unsafe fn show_context_menu(hwnd: HWND, state: &TrayState) {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };

        let pause_flags = if state.paused {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING | MF_UNCHECKED
        };

        let _ = AppendMenuW(menu, pause_flags, IDM_PAUSE_RESUME, w!("Pause / Resume Listening"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, IDM_TEST_ANTIGRAVITY, w!("Test: Hey Antigravity"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            IDM_REENROLL,
            w!("Re-record Wake Word (--enroll)"),
        );
        let _ = AppendMenuW(menu, MF_STRING, IDM_RELOAD, w!("Reload Config"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, IDM_EXIT, w!("Exit"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }

    unsafe fn add_or_modify_tray_icon(
        hwnd: HWND,
        action: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE,
        hicon: HICON,
        tip: &str,
    ) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };

        for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()).take(127) {
            *dst = src;
        }

        let _ = Shell_NotifyIconW(action, &nid);
    }

    unsafe fn remove_tray_icon(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    unsafe fn create_tray_icons() -> (HICON, HICON, bool) {
        if let (Some(active), Some(paused)) = (
            render_mic_icon([0x18, 0x24, 0x36], [0x14, 0xE6, 0xA8], false),
            render_mic_icon([0x28, 0x28, 0x2E], [0xE0, 0x9F, 0x3E], true),
        ) {
            return (active, paused, true);
        }
        let fallback = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        (fallback, fallback, false)
    }

    unsafe fn render_mic_icon(bg: [u8; 3], fg: [u8; 3], muted_slash: bool) -> Option<HICON> {
        const SIZE: i32 = 32;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIZE,
                biHeight: -SIZE, // top-down ARGB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default()],
        };

        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbm_color: HBITMAP =
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(hbm_color.into());
            return None;
        }

        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (SIZE * SIZE) as usize);
        let cx = 15.5f32;
        let cy = 15.5f32;

        for y in 0..SIZE {
            for x in 0..SIZE {
                let fx = x as f32;
                let fy = y as f32;
                let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();

                let mut pixel = 0u32;
                if dist <= 14.5 {
                    let ring = dist >= 12.6;
                    let capsule = (fx - cx).abs() <= 2.6 && (8.0..=17.0).contains(&fy)
                        || ((fx - cx).powi(2) + (fy - 9.0).powi(2)).sqrt() <= 2.7
                        || ((fx - cx).powi(2) + (fy - 16.0).powi(2)).sqrt() <= 2.7;

                    let arc_dist = ((fx - cx).powi(2) + (fy - 16.0).powi(2)).sqrt();
                    let cradle = fy >= 15.5 && (4.9..=6.7).contains(&arc_dist);
                    let stem = (fx - cx).abs() <= 1.0 && (21.5..=24.8).contains(&fy);
                    let base = (fx - cx).abs() <= 4.3 && (24.0..=25.6).contains(&fy);
                    let slash = muted_slash && ((fx - fy).abs() <= 1.15) && (6.5..=24.5).contains(&fx);

                    let color = if slash {
                        [0xF2, 0x5C, 0x54]
                    } else if ring || capsule || cradle || stem || base {
                        fg
                    } else {
                        bg
                    };

                    let alpha = if dist > 13.5 {
                        ((14.5 - dist).clamp(0.0, 1.0) * 255.0) as u8
                    } else {
                        255
                    };
                    let r = ((color[0] as u16 * alpha as u16) / 255) as u32;
                    let g = ((color[1] as u16 * alpha as u16) / 255) as u32;
                    let b = ((color[2] as u16 * alpha as u16) / 255) as u32;
                    pixel = ((alpha as u32) << 24) | (r << 16) | (g << 8) | b;
                }
                pixels[(y * SIZE + x) as usize] = pixel;
            }
        }

        let hbm_mask = CreateBitmap(SIZE, SIZE, 1, 1, None);
        if hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_color.into());
            return None;
        }

        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&icon_info).ok();
        let _ = DeleteObject(hbm_color.into());
        let _ = DeleteObject(hbm_mask.into());
        icon
    }
}
