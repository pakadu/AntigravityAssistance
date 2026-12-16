use std::path::PathBuf;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use crate::audio::TriggerKind;
use crate::config::AppConfig;

#[repr(C, align(4))]
struct AlignedWav<const N: usize>([u8; N]);

const OPENING_ANTIGRAVITY_LEN: usize = include_bytes!("../assets/opening_antigravity.wav").len();

static OPENING_ANTIGRAVITY_WAV: AlignedWav<OPENING_ANTIGRAVITY_LEN> =
    AlignedWav(*include_bytes!("../assets/opening_antigravity.wav"));

#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum ActionCommand {
    Trigger(TriggerKind),
    ReloadConfig,
    Shutdown,
}

pub struct ActionWorkerHandle {
    cmd_tx: mpsc::Sender<ActionCommand>,
    join_handle: Option<JoinHandle<()>>,
}

impl ActionWorkerHandle {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn sender(&self) -> mpsc::Sender<ActionCommand> {
        self.cmd_tx.clone()
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(ActionCommand::Shutdown);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActionWorkerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn spawn_action_worker(
    app_dir: PathBuf,
    initial_config: AppConfig,
) -> (ActionWorkerHandle, mpsc::Sender<TriggerKind>) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<ActionCommand>();
    let (trigger_tx, trigger_rx) = mpsc::channel::<TriggerKind>();

    let cmd_tx_bridge = cmd_tx.clone();
    let _bridge = thread::Builder::new()
        .name("agc-trigger-bridge".to_string())
        .spawn(move || {
            while let Ok(kind) = trigger_rx.recv() {
                if cmd_tx_bridge.send(ActionCommand::Trigger(kind)).is_err() {
                    break;
                }
            }
        })
        .expect("failed to spawn trigger bridge thread");

    let join_handle = thread::Builder::new()
        .name("agc-actions".to_string())
        .spawn(move || {
            worker_loop(app_dir, initial_config, cmd_rx);
        })
        .expect("failed to spawn action worker thread");

    (
        ActionWorkerHandle {
            cmd_tx,
            join_handle: Some(join_handle),
        },
        trigger_tx,
    )
}

#[cfg(windows)]
fn worker_loop(
    app_dir: PathBuf,
    mut config: AppConfig,
    cmd_rx: mpsc::Receiver<ActionCommand>,
) {
    win32::run_action_loop(&app_dir, &mut config, cmd_rx);
}

#[cfg(not(windows))]
fn worker_loop(
    app_dir: PathBuf,
    mut config: AppConfig,
    cmd_rx: mpsc::Receiver<ActionCommand>,
) {
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            ActionCommand::Trigger(_) => {
                let _ = &config;
            }
            ActionCommand::ReloadConfig => config = AppConfig::load_or_create(&app_dir),
            ActionCommand::Shutdown => break,
        }
    }
}

#[cfg(windows)]
mod win32 {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::mpsc::Receiver;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::core::{w, BOOL, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Media::Audio::{
        PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT, SND_PURGE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Diagnostics::Debug::Beep;
    use windows::Win32::System::Threading::{
        AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
        CREATE_NO_WINDOW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, TreeScope_Descendants,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
        VK_CONTROL, VK_L, VK_M, VK_MENU,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetClassNameW,
        GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow,
        SetWindowPos, ShowWindow, GWL_EXSTYLE, GW_OWNER, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE,
        SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE, SW_SHOWNORMAL, WS_EX_TOOLWINDOW,
    };

    use super::ActionCommand;
    use crate::audio::TriggerKind;
    use crate::config::{expand_env_vars, AppConfig};

    pub fn run_action_loop(
        app_dir: &Path,
        config: &mut AppConfig,
        cmd_rx: Receiver<ActionCommand>,
    ) {
        let com_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let uia: Option<IUIAutomation> =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };

        let mut cached_vol = -1.0f32;
        let mut scaled_wav_words: Vec<u32> = Vec::new();
        let refresh_wav = |vol: f32, cached: &mut f32, buf: &mut Vec<u32>| {
            if (*cached - vol).abs() > 1e-4 {
                unsafe {
                    let _ = PlaySoundW(None, None, SND_PURGE);
                }
                *buf = super::scale_pcm16_wav_words(&super::OPENING_ANTIGRAVITY_WAV.0, vol);
                *cached = vol;
            }
        };
        refresh_wav(config.sound_volume, &mut cached_vol, &mut scaled_wav_words);

        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                ActionCommand::Trigger(kind) => {
                    refresh_wav(config.sound_volume, &mut cached_vol, &mut scaled_wav_words);
                    match kind {
                        TriggerKind::Antigravity => execute_antigravity_trigger(
                            uia.as_ref(),
                            &scaled_wav_words,
                            config.sound_volume,
                        ),
                    }
                    // Drain any duplicate trigger queued while launch/focus ran, while
                    // preserving ReloadConfig and Shutdown commands.
                    let mut should_shutdown = false;
                    while let Ok(pending) = cmd_rx.try_recv() {
                        match pending {
                            ActionCommand::Trigger(dup) => {
                                crate::log::event(&format!(
                                    "dropped stale queued trigger {dup:?} after action"
                                ));
                            }
                            ActionCommand::ReloadConfig => {
                                *config = AppConfig::load_or_create(app_dir);
                                refresh_wav(
                                    config.sound_volume,
                                    &mut cached_vol,
                                    &mut scaled_wav_words,
                                );
                            }
                            ActionCommand::Shutdown => {
                                should_shutdown = true;
                            }
                        }
                    }
                    if should_shutdown {
                        break;
                    }
                }
                ActionCommand::ReloadConfig => {
                    *config = AppConfig::load_or_create(app_dir);
                    refresh_wav(config.sound_volume, &mut cached_vol, &mut scaled_wav_words);
                }
                ActionCommand::Shutdown => break,
            }
        }

        unsafe {
            let _ = PlaySoundW(None, None, SND_PURGE);
        }

        // Release COM objects before CoUninitialize
        drop(uia);
        if com_init.is_ok() {
            unsafe { CoUninitialize() };
        }
    }

    fn beep_async(freq_hz: u32, duration_ms: u32) {
        thread::spawn(move || unsafe {
            let _ = Beep(freq_hz, duration_ms);
        });
    }

    fn play_opening_sound(wav_ptr: *const u16, fallback_freq_hz: u32) {
        let ok = unsafe {
            PlaySoundW(
                PCWSTR(wav_ptr),
                None,
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
            )
            .as_bool()
        };
        if !ok {
            beep_async(fallback_freq_hz, 90);
        }
    }

    fn execute_antigravity_trigger(
        uia: Option<&IUIAutomation>,
        scaled_wav_words: &[u32],
        sound_volume: f32,
    ) {
        if sound_volume > 0.001 && !scaled_wav_words.is_empty() {
            play_opening_sound(scaled_wav_words.as_ptr().cast(), 520);
        }

        let existing = find_antigravity_window();
        let cold_launched = existing.is_none();

        let mut hwnd = if let Some(h) = existing {
            crate::log::event("trigger antigravity: found existing window");
            let was_iconic = unsafe { IsIconic(h).as_bool() };
            focus_window_verified(h);
            thread::sleep(Duration::from_millis(if was_iconic { 320 } else { 150 }));
            h
        } else {
            crate::log::event("trigger antigravity: cold-launching Antigravity");
            launch_antigravity();
            let Some(first_hwnd) =
                wait_for_window(find_antigravity_window, Duration::from_millis(15_000))
            else {
                crate::log::event("trigger antigravity: timed out waiting for window");
                return;
            };
            stabilize_cold_launched_antigravity(first_hwnd, uia)
        };

        if let Some(latest) = find_antigravity_window() {
            hwnd = latest;
        }

        if !ensure_visible_and_foreground(&mut hwnd) {
            crate::log::event("trigger antigravity: window not ready before shortcuts; waiting 500ms");
            thread::sleep(Duration::from_millis(500));
            let _ = ensure_visible_and_foreground(&mut hwnd);
        }

        let (iconic_pre, fg_pre) = window_state(hwnd);
        crate::log::event(&format!(
            "trigger antigravity: pre-shortcut hwnd=0x{:X} iconic={} fg_match={}",
            hwnd.0 as usize, iconic_pre, fg_pre
        ));

        thread::sleep(Duration::from_millis(if cold_launched { 200 } else { 120 }));
        let _ = ensure_visible_and_foreground(&mut hwnd);
        send_ctrl_chord(VK_L);

        thread::sleep(Duration::from_millis(if cold_launched { 320 } else { 180 }));
        let _ = ensure_visible_and_foreground(&mut hwnd);
        send_ctrl_chord(VK_M);

        // Watch after shortcuts in case Electron finishes late startup or self-minimizes
        let watch_total = Duration::from_millis(if cold_launched { 1800 } else { 400 });
        let watch_start = Instant::now();
        let mut retries = 0u8;
        while watch_start.elapsed() < watch_total {
            thread::sleep(Duration::from_millis(200));
            if let Some(latest) = find_antigravity_window() {
                hwnd = latest;
            }
            if unsafe { IsIconic(hwnd).as_bool() } {
                crate::log::event("trigger antigravity: window minimized after shortcuts; restoring and retrying");
                thread::sleep(Duration::from_millis(450));
                if ensure_visible_and_foreground(&mut hwnd) && retries < 2 {
                    retries += 1;
                    thread::sleep(Duration::from_millis(600));
                    let _ = ensure_visible_and_foreground(&mut hwnd);
                    send_ctrl_chord(VK_L);
                    thread::sleep(Duration::from_millis(280));
                    let _ = ensure_visible_and_foreground(&mut hwnd);
                    send_ctrl_chord(VK_M);
                }
            }
        }

        if let Some(latest) = find_antigravity_window() {
            hwnd = latest;
        }
        if unsafe { IsIconic(hwnd).as_bool() } {
            let _ = focus_window_verified(hwnd);
        }
        let (iconic_end, fg_end) = window_state(hwnd);
        crate::log::event(&format!(
            "trigger antigravity: completed Ctrl+L -> Ctrl+M (iconic={} fg_match={})",
            iconic_end, fg_end
        ));
    }

    fn window_state(hwnd: HWND) -> (bool, bool) {
        unsafe {
            let iconic = IsIconic(hwnd).as_bool();
            let fg_match = GetForegroundWindow() == hwnd;
            (iconic, fg_match)
        }
    }

    fn stabilize_cold_launched_antigravity(
        initial_hwnd: HWND,
        uia: Option<&IUIAutomation>,
    ) -> HWND {
        let mut hwnd = initial_hwnd;

        // Phase A: wait for UIA hydration without spamming focus during early Electron boot
        let min_wait = Duration::from_millis(3000);
        let max_uia_wait = Duration::from_millis(10_000);
        let fallback_no_uia_wait = Duration::from_millis(5000);
        let phase_a_start = Instant::now();

        loop {
            if let Some(latest) = find_antigravity_window() {
                if latest != hwnd {
                    crate::log::event(&format!(
                        "trigger antigravity: boot HWND switched 0x{:X} -> 0x{:X}",
                        hwnd.0 as usize, latest.0 as usize
                    ));
                    hwnd = latest;
                }
            }

            unsafe {
                if IsIconic(hwnd).as_bool() {
                    crate::log::event("trigger antigravity: window minimized during boot; restoring");
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
            }

            let elapsed = phase_a_start.elapsed();
            if elapsed >= max_uia_wait {
                crate::log::event("trigger antigravity: UIA wait reached max_uia_wait");
                break;
            }

            if elapsed >= min_wait {
                match uia {
                    Some(automation) => {
                        let min_elements = if elapsed >= Duration::from_millis(5500) {
                            15
                        } else {
                            25
                        };
                        if uia_antigravity_hydrated(automation, hwnd, min_elements) {
                            crate::log::event(&format!(
                                "trigger antigravity: UIA hydrated in {} ms",
                                elapsed.as_millis()
                            ));
                            break;
                        }
                    }
                    None => {
                        if elapsed >= fallback_no_uia_wait {
                            break;
                        }
                    }
                }
            }

            thread::sleep(Duration::from_millis(250));
        }

        // Phase B: ensure Electron main window does not minimize or recreate itself after hydration
        let post_max = Duration::from_millis(6000);
        let required_stable = Duration::from_millis(1600);
        let phase_b_start = Instant::now();
        let mut stable_since = Instant::now();

        loop {
            if let Some(latest) = find_antigravity_window() {
                if latest != hwnd {
                    crate::log::event(&format!(
                        "trigger antigravity: post-UIA HWND switched 0x{:X} -> 0x{:X}",
                        hwnd.0 as usize, latest.0 as usize
                    ));
                    hwnd = latest;
                    stable_since = Instant::now();
                }
            }

            let valid_and_visible = unsafe {
                IsWindow(Some(hwnd)).as_bool()
                    && IsWindowVisible(hwnd).as_bool()
                    && !IsIconic(hwnd).as_bool()
            };

            if !valid_and_visible {
                unsafe {
                    if IsWindow(Some(hwnd)).as_bool() && IsIconic(hwnd).as_bool() {
                        crate::log::event(
                            "trigger antigravity: window minimized during post-UIA stabilization; restoring",
                        );
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        thread::sleep(Duration::from_millis(200));
                    }
                }
                stable_since = Instant::now();
            } else if stable_since.elapsed() >= required_stable {
                crate::log::event(&format!(
                    "trigger antigravity: main window stable and visible for {} ms",
                    stable_since.elapsed().as_millis()
                ));
                break;
            }

            if phase_b_start.elapsed() >= post_max {
                crate::log::event("trigger antigravity: post-UIA stabilization reached cap");
                break;
            }

            thread::sleep(Duration::from_millis(200));
        }

        if let Some(latest) = find_antigravity_window() {
            hwnd = latest;
        }
        hwnd
    }

    fn uia_antigravity_hydrated(uia: &IUIAutomation, hwnd: HWND, min_elements: i32) -> bool {
        unsafe {
            let Ok(root) = uia.ElementFromHandle(hwnd) else {
                return false;
            };
            let Ok(cond) = uia.CreateTrueCondition() else {
                return false;
            };
            let Ok(arr) = root.FindAll(TreeScope_Descendants, &cond) else {
                return false;
            };
            arr.Length().is_ok_and(|len| len >= min_elements)
        }
    }

    fn launch_antigravity() {
        unsafe {
            let _ = AllowSetForegroundWindow(u32::MAX);
        }

        if let Some(exe_path) = find_antigravity_exe() {
            crate::log::event(&format!(
                "launching Antigravity directly: {}",
                exe_path.display()
            ));
            if let Ok(child) = Command::new(&exe_path).spawn() {
                unsafe {
                    let _ = AllowSetForegroundWindow(child.id());
                }
                return;
            }
        }

        for lnk_tmpl in [
            r"%AppData%\Microsoft\Windows\Start Menu\Programs\Antigravity\Antigravity.lnk",
            r"%AppData%\Microsoft\Windows\Start Menu\Programs\Antigravity.lnk",
            r"%ProgramData%\Microsoft\Windows\Start Menu\Programs\Antigravity\Antigravity.lnk",
        ] {
            let lnk = expand_env_vars(lnk_tmpl);
            if Path::new(&lnk).is_file() {
                crate::log::event(&format!("launching Antigravity shortcut: {lnk}"));
                let wide: Vec<u16> = lnk.encode_utf16().chain(std::iter::once(0)).collect();
                let hinst = unsafe {
                    ShellExecuteW(
                        None,
                        w!("open"),
                        PCWSTR(wide.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    )
                };
                if (hinst.0 as usize) > 32 {
                    return;
                }
            }
        }

        crate::log::event("launching Antigravity via hidden cmd.exe /C antigravity fallback");
        let _ = Command::new("cmd.exe")
            .args(["/C", "antigravity"])
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn();
    }

    fn find_antigravity_exe() -> Option<PathBuf> {
        let static_candidates = [
            r"%LocalAppData%\Programs\Antigravity\Antigravity.exe",
            r"%LocalAppData%\Programs\Google Antigravity\Antigravity.exe",
            r"%LocalAppData%\Antigravity\Antigravity.exe",
            r"%ProgramFiles%\Antigravity\Antigravity.exe",
            r"%ProgramFiles%\Google\Antigravity\Antigravity.exe",
        ];

        for tmpl in static_candidates {
            let path = PathBuf::from(expand_env_vars(tmpl));
            if path.is_file() {
                return Some(path);
            }
        }

        let squirrel_root = PathBuf::from(expand_env_vars(r"%LocalAppData%\Antigravity"));
        if let Ok(entries) = std::fs::read_dir(&squirrel_root) {
            let mut app_dirs: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("app-"))
                })
                .collect();
            app_dirs.sort();
            app_dirs.reverse();
            for dir in app_dirs {
                let exe = dir.join("Antigravity.exe");
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }

        if let Some(path_env) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_env) {
                if dir.join("antigravity.cmd").is_file()
                    || dir.join("agy.cmd").is_file()
                    || dir.join("Antigravity.exe").is_file()
                {
                    let same_dir = dir.join("Antigravity.exe");
                    if same_dir.is_file() {
                        return Some(same_dir);
                    }
                    if let Some(parent_exe) = dir.parent().map(|p| p.join("Antigravity.exe")) {
                        if parent_exe.is_file() {
                            return Some(parent_exe);
                        }
                    }
                }
            }
        }

        None
    }

    fn wait_for_window<F>(finder: F, timeout: Duration) -> Option<HWND>
    where
        F: Fn() -> Option<HWND>,
    {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if let Some(hwnd) = finder() {
                return Some(hwnd);
            }
            thread::sleep(Duration::from_millis(150));
        }
        None
    }

    struct EnumMatch {
        hwnd: HWND,
        rank: u8,
    }

    struct EnumContext {
        own_pid: u32,
        best: Option<EnumMatch>,
    }

    fn find_antigravity_window() -> Option<HWND> {
        let mut ctx = EnumContext {
            own_pid: std::process::id(),
            best: None,
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_windows_proc),
                LPARAM(&mut ctx as *mut EnumContext as isize),
            );
        }
        ctx.best.map(|m| m.hwnd)
    }

    fn is_excluded_shell_or_utility(exe_lower: &str) -> bool {
        matches!(
            exe_lower,
            "explorer.exe"
                | "winrar.exe"
                | "7zfm.exe"
                | "cmd.exe"
                | "conhost.exe"
                | "powershell.exe"
                | "pwsh.exe"
                | "windowsterminal.exe"
                | "notepad.exe"
        )
    }

    fn is_browser_exe(exe_lower: &str) -> bool {
        matches!(
            exe_lower,
            "opera.exe"
                | "chrome.exe"
                | "msedge.exe"
                | "firefox.exe"
                | "brave.exe"
                | "vivaldi.exe"
        )
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumContext);

        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }

        // Skip owned windows and floating tool windows
        if GetWindow(hwnd, GW_OWNER).is_ok() {
            return BOOL(1);
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }

        let is_iconic = IsIconic(hwnd).as_bool();
        if !is_iconic && is_window_cloaked(hwnd) {
            return BOOL(1);
        }

        // Skip tiny helper/message-only Chromium windows when not minimized
        if !is_iconic {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                if width < 380 || height < 260 {
                    return BOOL(1);
                }
            }
        }

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.own_pid {
            return BOOL(1);
        }

        let title = get_window_title(hwnd);
        if title.is_empty() {
            return BOOL(1);
        }

        let exe_lower = get_process_basename(pid).unwrap_or_default();
        if is_excluded_shell_or_utility(&exe_lower) {
            return BOOL(1);
        }

        let title_lower = title.to_ascii_lowercase();
        let class_name = get_window_class(hwnd);

        let rank = if is_browser_exe(&exe_lower) {
            0
        } else if exe_lower.contains("antigravity") {
            let mut score = if class_name == "Chrome_WidgetWin_1" {
                10
            } else {
                6
            };
            if !is_iconic {
                score += 4;
            }
            if title_lower == "antigravity" || title_lower.ends_with(" - antigravity") {
                score += 2;
            }
            score
        } else if class_name == "Chrome_WidgetWin_1"
            && (title_lower == "antigravity" || title_lower.ends_with(" - antigravity"))
        {
            if !is_iconic {
                4
            } else {
                2
            }
        } else {
            0
        };

        if rank > 0 {
            let replace = ctx.best.as_ref().is_none_or(|cur| rank > cur.rank);
            if replace {
                ctx.best = Some(EnumMatch { hwnd, rank });
            }
        }

        BOOL(1)
    }

    unsafe fn is_window_cloaked(hwnd: HWND) -> bool {
        let mut cloaked: u32 = 0;
        let ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok();
        ok && cloaked != 0
    }

    unsafe fn get_window_title(hwnd: HWND) -> String {
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut buf);
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize]).trim().to_string()
    }

    unsafe fn get_window_class(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut buf);
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    unsafe fn get_process_basename(pid: u32) -> Option<String> {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let base = full.rsplit(['\\', '/']).next().unwrap_or(&full);
        Some(base.to_ascii_lowercase())
    }

    fn focus_window_verified(hwnd: HWND) -> bool {
        for attempt in 0..5 {
            unsafe {
                if !IsWindow(Some(hwnd)).as_bool() {
                    return false;
                }
            }
            focus_window(hwnd, attempt >= 2);
            unsafe {
                if !IsIconic(hwnd).as_bool() && GetForegroundWindow() == hwnd {
                    return true;
                }
            }
            if attempt < 4 {
                thread::sleep(Duration::from_millis(100));
            }
        }
        unsafe { !IsIconic(hwnd).as_bool() && GetForegroundWindow() == hwnd }
    }

    fn ensure_visible_and_foreground(hwnd: &mut HWND) -> bool {
        unsafe {
            if !IsWindow(Some(*hwnd)).as_bool() {
                if let Some(latest) = find_antigravity_window() {
                    *hwnd = latest;
                }
            }
            if !IsIconic(*hwnd).as_bool() && GetForegroundWindow() == *hwnd {
                return true;
            }
        }
        let ok = focus_window_verified(*hwnd);
        if ok {
            thread::sleep(Duration::from_millis(70));
        }
        ok
    }

    fn focus_window(hwnd: HWND, allow_alt_unlock: bool) {
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                return;
            }

            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                thread::sleep(Duration::from_millis(160));
            }

            let _ = AllowSetForegroundWindow(u32::MAX);

            let fg_hwnd = GetForegroundWindow();
            let fg_tid = if !fg_hwnd.is_invalid() {
                GetWindowThreadProcessId(fg_hwnd, None)
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(hwnd, None);
            let our_tid = GetCurrentThreadId();

            let attached_fg = fg_tid != 0
                && fg_tid != our_tid
                && AttachThreadInput(our_tid, fg_tid, true).as_bool();
            let attached_target = target_tid != 0
                && target_tid != our_tid
                && target_tid != fg_tid
                && AttachThreadInput(our_tid, target_tid, true).as_bool();

            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);

            if GetForegroundWindow() != hwnd {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
            }

            if GetForegroundWindow() != hwnd && allow_alt_unlock {
                let unlock = [key_input(VK_MENU, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)];
                let _ = SendInput(&unlock, std::mem::size_of::<INPUT>() as i32);
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
            }

            if attached_target {
                let _ = AttachThreadInput(our_tid, target_tid, false);
            }
            if attached_fg {
                let _ = AttachThreadInput(our_tid, fg_tid, false);
            }
        }
    }

    fn send_ctrl_chord(key: VIRTUAL_KEY) {
        send_single_key(VK_CONTROL, KEYBD_EVENT_FLAGS(0));
        thread::sleep(Duration::from_millis(25));
        send_single_key(key, KEYBD_EVENT_FLAGS(0));
        thread::sleep(Duration::from_millis(25));
        send_single_key(key, KEYEVENTF_KEYUP);
        thread::sleep(Duration::from_millis(20));
        send_single_key(VK_CONTROL, KEYEVENTF_KEYUP);
    }

    fn send_single_key(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) {
        let input = [key_input(vk, flags)];
        unsafe {
            let _ = SendInput(&input, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) as u16 };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

}

pub fn scale_pcm16_wav_words(src: &[u8], volume: f32) -> Vec<u32> {
    let gain = volume.clamp(0.0, 1.0);
    let mut bytes = src.to_vec();

    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        let mut pos = 12usize;
        while pos + 8 <= bytes.len() {
            let chunk_id = &bytes[pos..pos + 4];
            let chunk_len = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]) as usize;
            let data_start = pos + 8;
            let data_end = data_start.saturating_add(chunk_len).min(bytes.len());

            if chunk_id == b"data" {
                for sample_bytes in bytes[data_start..data_end].chunks_exact_mut(2) {
                    let s = i16::from_le_bytes([sample_bytes[0], sample_bytes[1]]);
                    let scaled = (s as f32 * gain)
                        .round()
                        .clamp(i16::MIN as f32, i16::MAX as f32)
                        as i16;
                    let le = scaled.to_le_bytes();
                    sample_bytes[0] = le[0];
                    sample_bytes[1] = le[1];
                }
                break;
            }

            // RIFF chunks are word-aligned (padded to even byte count).
            pos = data_start.saturating_add(chunk_len + (chunk_len & 1));
        }
    }

    let word_count = bytes.len().div_ceil(4);
    let mut words = Vec::with_capacity(word_count);
    for chunk in bytes.chunks(4) {
        let mut w = [0u8; 4];
        w[..chunk.len()].copy_from_slice(chunk);
        words.push(u32::from_le_bytes(w));
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn embedded_opening_sounds_are_valid_pcm_wavs() {
        let name = "opening_antigravity.wav";
        let bytes = &OPENING_ANTIGRAVITY_WAV.0[..];
        assert_eq!(bytes.as_ptr() as usize % 4, 0, "{name} must be 4-byte aligned");
        let reader = hound::WavReader::new(Cursor::new(bytes))
            .unwrap_or_else(|e| panic!("invalid WAV {name}: {e}"));
        let spec = reader.spec();
        assert_eq!(spec.sample_format, hound::SampleFormat::Int);
        assert_eq!(spec.bits_per_sample, 16);
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, 24_000);
        assert!(reader.len() > 1000, "{name} unexpectedly short");
    }

    #[test]
    fn scale_pcm16_wav_scales_samples_and_keeps_alignment() {
        let orig_bytes = &OPENING_ANTIGRAVITY_WAV.0[..];
        let words = scale_pcm16_wav_words(orig_bytes, 0.35);
        assert_eq!(words.as_ptr() as usize % 4, 0);

        let scaled_bytes: Vec<u8> = words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .take(orig_bytes.len())
            .collect();

        let orig_peak = hound::WavReader::new(Cursor::new(orig_bytes))
            .unwrap()
            .into_samples::<i16>()
            .map(|s| s.unwrap().unsigned_abs())
            .max()
            .unwrap();
        let scaled_peak = hound::WavReader::new(Cursor::new(&scaled_bytes))
            .unwrap()
            .into_samples::<i16>()
            .map(|s| s.unwrap().unsigned_abs())
            .max()
            .unwrap();

        let ratio = scaled_peak as f32 / orig_peak as f32;
        assert!(
            (ratio - 0.35).abs() < 0.02,
            "expected ~0.35 peak ratio, got {ratio:.3} ({scaled_peak}/{orig_peak})"
        );
    }
}

