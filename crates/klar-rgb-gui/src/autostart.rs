//! File-based per-user auto-start (zero Windows Registry edits):
//! - Windows: `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\Klar RGB.lnk`
//! - Linux:   `~/.config/autostart/klar-rgb.desktop`

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const S_OK: i32 = 0;
    const S_FALSE: i32 = 1;
    const RPC_E_CHANGED_MODE: i32 = -2147417850; // 0x80010106

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // {00021401-0000-0000-C000-000000000046}
    const CLSID_SHELL_LINK: Guid = Guid {
        data1: 0x0002_1401,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };
    // {000214F9-0000-0000-C000-000000000046}
    const IID_ISHELL_LINK_W: Guid = Guid {
        data1: 0x0002_14F9,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };
    // {0000010B-0000-0000-C000-000000000046}
    const IID_IPERSIST_FILE: Guid = Guid {
        data1: 0x0000_010B,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    fn utf16_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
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

    unsafe fn vtable_fn(obj: *mut c_void, index: usize) -> *const c_void {
        // SAFETY: Valid COM object pointer whose first word points to its vtable.
        unsafe {
            let vtbl = *(obj as *const *const *const c_void);
            *vtbl.add(index)
        }
    }

    unsafe fn com_release(obj: *mut c_void) {
        if !obj.is_null() {
            // SAFETY: IUnknown::Release is vtable slot 2 on every COM interface.
            unsafe {
                let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(vtable_fn(obj, 2));
                let _ = release(obj);
            }
        }
    }

    fn create_windows_shortcut(lnk_path: &Path, exe_path: &Path, args: &str) -> Result<(), String> {
        if let Some(parent) = lnk_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create Startup dir failed: {e}"))?;
        }
        // SAFETY: Standard Win32 COM lifecycle for CLSID_ShellLink -> IShellLinkW -> IPersistFile::Save.
        unsafe {
            let hr_init = CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED);
            let should_uninit = hr_init == S_OK || hr_init == S_FALSE;
            if !should_uninit && hr_init != RPC_E_CHANGED_MODE {
                return Err(format!("CoInitializeEx failed (0x{:08X})", hr_init as u32));
            }

            let res = (|| -> Result<(), String> {
                let mut shell_link: *mut c_void = null_mut();
                let hr = CoCreateInstance(
                    &CLSID_SHELL_LINK,
                    null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_ISHELL_LINK_W,
                    &mut shell_link,
                );
                if hr < 0 || shell_link.is_null() {
                    return Err(format!("CoCreateInstance failed (0x{:08X})", hr as u32));
                }

                let inner = (|| -> Result<(), String> {
                    type SetStrFn = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
                    type QueryIfFn = unsafe extern "system" fn(
                        *mut c_void,
                        *const Guid,
                        *mut *mut c_void,
                    ) -> i32;
                    type SaveFn = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32;

                    let set_path: SetStrFn = std::mem::transmute(vtable_fn(shell_link, 20));
                    let set_args: SetStrFn = std::mem::transmute(vtable_fn(shell_link, 11));
                    let set_desc: SetStrFn = std::mem::transmute(vtable_fn(shell_link, 7));
                    let query_if: QueryIfFn = std::mem::transmute(vtable_fn(shell_link, 0));

                    let exe_w = utf16_z(&exe_path.to_string_lossy());
                    let args_w = utf16_z(args);
                    let desc_w = utf16_z("Klar RGB");

                    let hr = set_path(shell_link, exe_w.as_ptr());
                    if hr < 0 {
                        return Err(format!("IShellLinkW::SetPath failed (0x{:08X})", hr as u32));
                    }
                    let hr = set_args(shell_link, args_w.as_ptr());
                    if hr < 0 {
                        return Err(format!(
                            "IShellLinkW::SetArguments failed (0x{:08X})",
                            hr as u32
                        ));
                    }
                    let _ = set_desc(shell_link, desc_w.as_ptr());

                    let mut persist_file: *mut c_void = null_mut();
                    let hr = query_if(shell_link, &IID_IPERSIST_FILE, &mut persist_file);
                    if hr < 0 || persist_file.is_null() {
                        return Err(format!(
                            "QueryInterface(IPersistFile) failed (0x{:08X})",
                            hr as u32
                        ));
                    }
                    let save: SaveFn = std::mem::transmute(vtable_fn(persist_file, 6));
                    let lnk_w = utf16_z(&lnk_path.to_string_lossy());
                    let hr = save(persist_file, lnk_w.as_ptr(), 1);
                    com_release(persist_file);
                    if hr < 0 {
                        return Err(format!("IPersistFile::Save failed (0x{:08X})", hr as u32));
                    }
                    Ok(())
                })();

                com_release(shell_link);
                inner
            })();

            if should_uninit {
                CoUninitialize();
            }
            res
        }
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
