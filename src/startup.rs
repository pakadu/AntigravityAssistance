use std::path::PathBuf;

pub fn ensure_startup_shortcut() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        win32::create_startup_shortcut()
    }
    #[cfg(not(windows))]
    {
        Err("Startup shortcut creation is only supported on Windows".to_string())
    }
}

#[cfg(windows)]
mod win32 {
    use std::path::PathBuf;

    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_Startup, IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT,
    };

    pub fn create_startup_shortcut() -> Result<PathBuf, String> {
        let exe_path = std::env::current_exe()
            .map_err(|e| format!("Failed to locate current executable: {e}"))?;
        let work_dir = exe_path
            .parent()
            .ok_or_else(|| "Executable has no parent directory".to_string())?;

        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let result = create_shortcut_inner(&exe_path, work_dir);
            if hr.is_ok() {
                CoUninitialize();
            }
            result
        }
    }

    unsafe fn create_shortcut_inner(
        exe_path: &std::path::Path,
        work_dir: &std::path::Path,
    ) -> Result<PathBuf, String> {
        let startup_pwstr =
            SHGetKnownFolderPath(&FOLDERID_Startup, KF_FLAG_DEFAULT, None)
                .map_err(|e| format!("SHGetKnownFolderPath(FOLDERID_Startup) failed: {e}"))?;

        let startup_dir_str = startup_pwstr
            .to_string()
            .map_err(|e| format!("Invalid startup folder UTF-16 string: {e}"))?;
        CoTaskMemFree(Some(startup_pwstr.0 as *const _));

        let shortcut_path = PathBuf::from(startup_dir_str).join("AntigravityCaller.lnk");

        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(ShellLink) failed: {e}"))?;

        let exe_wide = to_wide(&exe_path.to_string_lossy());
        let dir_wide = to_wide(&work_dir.to_string_lossy());
        let desc_wide = to_wide("AntigravityCaller Offline Voice Trigger Daemon");

        shell_link
            .SetPath(PCWSTR(exe_wide.as_ptr()))
            .map_err(|e| format!("IShellLinkW::SetPath failed: {e}"))?;
        shell_link
            .SetWorkingDirectory(PCWSTR(dir_wide.as_ptr()))
            .map_err(|e| format!("IShellLinkW::SetWorkingDirectory failed: {e}"))?;
        shell_link
            .SetDescription(PCWSTR(desc_wide.as_ptr()))
            .map_err(|e| format!("IShellLinkW::SetDescription failed: {e}"))?;

        let persist: IPersistFile = shell_link
            .cast()
            .map_err(|e| format!("QueryInterface(IPersistFile) failed: {e}"))?;
        let lnk_wide = to_wide(&shortcut_path.to_string_lossy());
        persist
            .Save(PCWSTR(lnk_wide.as_ptr()), true)
            .map_err(|e| format!("IPersistFile::Save failed: {e}"))?;

        Ok(shortcut_path)
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
}
