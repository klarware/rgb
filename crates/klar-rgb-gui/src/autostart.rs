//! File-based per-user auto-start (zero Windows Registry edits):
//! - Windows: `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\Klar RGB.lnk`
//! - Linux:   `~/.config/autostart/klar-rgb.desktop`

#[cfg(target_os = "windows")]
mod imp {
    use std::fs;
    use std::path::{Path, PathBuf};
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{ComInterface, HSTRING, PCWSTR};

    struct ComGuard(bool);

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with a successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn shortcut_path() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA")?;
        Some(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Startup")
                .join("Klar RGB.lnk"),
        )
    }

    fn create_windows_shortcut(lnk_path: &Path, exe_path: &Path, args: &str) -> Result<(), String> {
        if let Some(parent) = lnk_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create Startup dir failed: {e}"))?;
        }

        let exe_h = HSTRING::from(exe_path);
        let args_h = HSTRING::from(args);
        let desc_h = HSTRING::from("Klar RGB");
        let lnk_h = HSTRING::from(lnk_path);

        // SAFETY: Standard Win32 COM calls through Microsoft's generated typed bindings.
        // `_com_guard` is declared first so COM interfaces drop before `CoUninitialize`.
        unsafe {
            let _com_guard = match CoInitializeEx(None, COINIT_APARTMENTTHREADED) {
                Ok(()) => ComGuard(true),
                Err(e) if e.code() == RPC_E_CHANGED_MODE => ComGuard(false),
                Err(e) => return Err(format!("CoInitializeEx failed: {e}")),
            };

            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance(ShellLink) failed: {e}"))?;
            link.SetPath(PCWSTR(exe_h.as_ptr()))
                .map_err(|e| format!("IShellLinkW::SetPath failed: {e}"))?;
            link.SetArguments(PCWSTR(args_h.as_ptr()))
                .map_err(|e| format!("IShellLinkW::SetArguments failed: {e}"))?;
            let _ = link.SetDescription(PCWSTR(desc_h.as_ptr()));

            let persist: IPersistFile = link
                .cast()
                .map_err(|e| format!("QueryInterface(IPersistFile) failed: {e}"))?;
            persist
                .Save(PCWSTR(lnk_h.as_ptr()), true)
                .map_err(|e| format!("IPersistFile::Save failed: {e}"))?;
        }
        Ok(())
    }

    pub fn is_supported() -> bool {
        !cfg!(test) && shortcut_path().is_some()
    }

    pub fn is_enabled() -> bool {
        if cfg!(test) {
            return false;
        }
        shortcut_path().is_some_and(|p| p.is_file())
    }

    pub fn set_enabled(enable: bool) -> Result<(), String> {
        let lnk =
            shortcut_path().ok_or_else(|| "Cannot locate Windows Startup folder".to_owned())?;
        if enable {
            let exe =
                std::env::current_exe().map_err(|e| format!("Cannot resolve exe path: {e}"))?;
            create_windows_shortcut(&lnk, &exe, "--minimized")
        } else {
            match fs::remove_file(&lnk) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("Cannot remove Startup shortcut: {e}")),
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use std::fs;
    use std::path::PathBuf;

    fn desktop_entry_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return Some(
                PathBuf::from(xdg)
                    .join("autostart")
                    .join("klar-rgb.desktop"),
            );
        }
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("autostart")
                .join("klar-rgb.desktop")
        })
    }

    pub fn is_supported() -> bool {
        !cfg!(test) && desktop_entry_path().is_some()
    }

    pub fn is_enabled() -> bool {
        if cfg!(test) {
            return false;
        }
        desktop_entry_path().is_some_and(|p| p.is_file())
    }

    pub fn set_enabled(enable: bool) -> Result<(), String> {
        let path = desktop_entry_path()
            .ok_or_else(|| "Cannot locate XDG autostart directory".to_owned())?;
        if enable {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create autostart dir: {e}"))?;
            }
            let exe =
                std::env::current_exe().map_err(|e| format!("Cannot resolve exe path: {e}"))?;
            let content = format!(
                "[Desktop Entry]\nType=Application\nName=Klar RGB\nExec=\"{}\" --minimized\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            );
            fs::write(&path, content).map_err(|e| format!("Cannot write autostart entry: {e}"))
        } else {
            match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("Cannot remove autostart entry: {e}")),
            }
        }
    }
}

pub use imp::{is_enabled, is_supported, set_enabled};
