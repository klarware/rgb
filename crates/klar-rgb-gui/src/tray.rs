#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    Show,
    SwitchProfile(String),
    ToggleAutostart,
    DisplaySleep(bool),
    Quit,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::TrayEvent;
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::thread;

    const WM_NULL: u32 = 0x0000;
    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_CONTEXTMENU: u32 = 0x007B;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_POWERBROADCAST: u32 = 0x0218;
    const WM_APP: u32 = 0x8000;
    const WM_TRAYICON: u32 = WM_APP + 1;

    const PBT_APMSUSPEND: usize = 0x0004;
    const PBT_APMRESUMESUSPEND: usize = 0x0007;
    const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
    const PBT_POWERSETTINGCHANGE: usize = 0x8013;
    const DEVICE_NOTIFY_WINDOW_HANDLE: u32 = 0x0000_0000;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    /// Windows `GUID_CONSOLE_DISPLAY_STATE` (`{6FE69556-704A-47A0-8F24-C28D936FDA47}`).
    const GUID_CONSOLE_DISPLAY_STATE: Guid = Guid {
        data1: 0x6fe6_9556,
        data2: 0x704a,
        data3: 0x47a0,
        data4: [0x8f, 0x24, 0xc2, 0x8d, 0x93, 0x6f, 0xda, 0x47],
    };

    #[repr(C)]
    struct PowerBroadcastSetting {
        power_setting: Guid,
        data_length: u32,
        data: [u8; 1],
    }

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_DELETE: u32 = 0x0000_0002;
    const NIF_MESSAGE: u32 = 0x0000_0001;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;

    const MF_STRING: u32 = 0x0000_0000;
    const MF_CHECKED: u32 = 0x0000_0008;
    const MF_SEPARATOR: u32 = 0x0000_0800;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_NONOTIFY: u32 = 0x0080;
    const TPM_RETURNCMD: u32 = 0x0100;

    const ID_SHOW: usize = 1001;
    const ID_QUIT: usize = 1002;
    const ID_AUTOSTART: usize = 1003;
    const ID_PROFILE_BASE: usize = 2000;
    const TRAY_UID: u32 = 1;

    #[derive(Default)]
    struct TrayShared {
        profiles: Vec<String>,
        active_profile: Option<String>,
        autostart: bool,
        events: VecDeque<TrayEvent>,
    }

    static TRAY_SHARED: OnceLock<Mutex<TrayShared>> = OnceLock::new();
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static POWER_NOTIFY: AtomicIsize = AtomicIsize::new(0);

    fn shared() -> &'static Mutex<TrayShared> {
        TRAY_SHARED.get_or_init(|| Mutex::new(TrayShared::default()))
    }

    fn push_event(evt: TrayEvent) {
        if let Ok(mut g) = shared().lock() {
            g.events.push_back(evt);
        }
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
        lprivate: u32,
    }

    #[repr(C)]
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        h_wnd: *mut c_void,
        u_id: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: [u8; 16],
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(lp_wnd_class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetMessageW(
            lp_msg: *mut Msg,
            hwnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn PostQuitMessage(n_exit_code: i32);
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn LoadIconW(h_instance: *mut c_void, lp_icon_name: *const u16) -> *mut c_void;
        fn CreatePopupMenu() -> *mut c_void;
        fn AppendMenuW(
            h_menu: *mut c_void,
            u_flags: u32,
            u_id_new_item: usize,
            lp_new_item: *const u16,
        ) -> i32;
        fn TrackPopupMenu(
            h_menu: *mut c_void,
            u_flags: u32,
            x: i32,
            y: i32,
            n_reserved: i32,
            hwnd: *mut c_void,
            prc_rect: *const c_void,
        ) -> i32;
        fn DestroyMenu(h_menu: *mut c_void) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        fn GetCursorPos(lp_point: *mut Point) -> i32;
        fn RegisterPowerSettingNotification(
            h_recipient: *mut c_void,
            power_setting_guid: *const Guid,
            flags: u32,
        ) -> *mut c_void;
        fn UnregisterPowerSettingNotification(handle: *mut c_void) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
    }

    fn utf16_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn make_nid(hwnd: *mut c_void, hicon: *mut c_void) -> NotifyIconDataW {
        let mut tip = [0u16; 128];
        for (dst, src) in tip.iter_mut().zip("Klar RGB".encode_utf16()) {
            *dst = src;
        }
        NotifyIconDataW {
            cb_size: size_of::<NotifyIconDataW>() as u32,
            h_wnd: hwnd,
            u_id: TRAY_UID,
            u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            u_callback_message: WM_TRAYICON,
            h_icon: hicon,
            sz_tip: tip,
            dw_state: 0,
            dw_state_mask: 0,
            sz_info: [0; 256],
            u_timeout_or_version: 0,
            sz_info_title: [0; 64],
            dw_info_flags: 0,
            guid_item: [0; 16],
            h_balloon_icon: null_mut(),
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        match msg {
            WM_TRAYICON => {
                let evt = (lparam as u32) & 0xFFFF;
                if evt == WM_LBUTTONUP {
                    push_event(TrayEvent::Show);
                } else if evt == WM_RBUTTONUP || evt == WM_CONTEXTMENU {
                    let (profiles, active_profile, autostart) = shared()
                        .lock()
                        .map(|g| (g.profiles.clone(), g.active_profile.clone(), g.autostart))
                        .unwrap_or_default();

                    // SAFETY: Standard Win32 popup menu sequence on the owning tray window thread.
                    unsafe {
                        let menu = CreatePopupMenu();
                        if !menu.is_null() {
                            let show_txt = utf16_z("Show Klar RGB");
                            let auto_txt = utf16_z("Start with Windows");
                            let quit_txt = utf16_z("Quit");
                            AppendMenuW(menu, MF_STRING, ID_SHOW, show_txt.as_ptr());

                            if !profiles.is_empty() {
                                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                                for (i, name) in profiles.iter().enumerate() {
                                    let flags = if active_profile.as_deref() == Some(name.as_str())
                                    {
                                        MF_STRING | MF_CHECKED
                                    } else {
                                        MF_STRING
                                    };
                                    let escaped = name.replace('&', "&&");
                                    let label = utf16_z(&escaped);
                                    AppendMenuW(menu, flags, ID_PROFILE_BASE + i, label.as_ptr());
                                }
                            }

                            AppendMenuW(menu, MF_SEPARATOR, 0, null());
                            let auto_flags = if autostart {
                                MF_STRING | MF_CHECKED
                            } else {
                                MF_STRING
                            };
                            AppendMenuW(menu, auto_flags, ID_AUTOSTART, auto_txt.as_ptr());
                            AppendMenuW(menu, MF_STRING, ID_QUIT, quit_txt.as_ptr());
                            let mut pt = Point { x: 0, y: 0 };
                            GetCursorPos(&mut pt);
                            SetForegroundWindow(hwnd);
                            let cmd = TrackPopupMenu(
                                menu,
                                TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_RETURNCMD,
                                pt.x,
                                pt.y,
                                0,
                                hwnd,
                                null(),
                            ) as usize;
                            DestroyMenu(menu);
                            PostMessageW(hwnd, WM_NULL, 0, 0);
                            if cmd == ID_SHOW {
                                push_event(TrayEvent::Show);
                            } else if cmd == ID_AUTOSTART {
                                push_event(TrayEvent::ToggleAutostart);
                            } else if cmd == ID_QUIT {
                                push_event(TrayEvent::Quit);
                            } else if cmd >= ID_PROFILE_BASE
                                && let Some(name) = profiles.get(cmd - ID_PROFILE_BASE)
                            {
                                push_event(TrayEvent::SwitchProfile(name.clone()));
                            }
                        }
                    }
                }
                0
            }
            WM_POWERBROADCAST => {
                match wparam {
                    PBT_APMSUSPEND => push_event(TrayEvent::DisplaySleep(true)),
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                        push_event(TrayEvent::DisplaySleep(false));
                    }
                    PBT_POWERSETTINGCHANGE if lparam != 0 => {
                        // SAFETY: Win32 guarantees lparam points to POWERBROADCAST_SETTING for PBT_POWERSETTINGCHANGE.
                        let pbs = lparam as *const PowerBroadcastSetting;
                        unsafe {
                            if (*pbs).power_setting == GUID_CONSOLE_DISPLAY_STATE
                                && (*pbs).data_length >= 4
                            {
                                let state = std::ptr::read_unaligned(
                                    std::ptr::addr_of!((*pbs).data) as *const u32,
                                );
                                // 0 = Display Off, 1 = Display On, 2 = Display Dimmed
                                if state == 0 {
                                    push_event(TrayEvent::DisplaySleep(true));
                                } else if state == 1 {
                                    push_event(TrayEvent::DisplaySleep(false));
                                }
                            }
                        }
                    }
                    _ => {}
                }
                1
            }
            WM_CLOSE => {
                // SAFETY: Valid window handle owned by this tray thread.
                unsafe {
                    let nid = make_nid(hwnd, null_mut());
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                let pnotify = POWER_NOTIFY.swap(0, Ordering::AcqRel);
                if pnotify != 0 {
                    // SAFETY: Valid power notification handle returned by RegisterPowerSettingNotification.
                    unsafe {
                        UnregisterPowerSettingNotification(pnotify as *mut c_void);
                    }
                }
                TRAY_HWND.store(0, Ordering::Release);
                // SAFETY: Signals the tray message loop to exit cleanly.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub struct SystemTray;

    impl SystemTray {
        pub fn spawn() -> Option<Self> {
            if cfg!(test) {
                return None;
            }
            if let Ok(mut g) = shared().lock() {
                g.events.clear();
            }
            let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
            thread::Builder::new()
                .name("klar-rgb-tray".to_owned())
                .spawn(move || {
                    // SAFETY: Dedicated Win32 message-loop thread creating and owning its hidden tray window.
                    unsafe {
                        let hinst = GetModuleHandleW(null());
                        let class_name = utf16_z("KlarRgbTrayWindow");
                        let title = utf16_z("Klar RGB Tray");
                        let wc = WndClassW {
                            style: 0,
                            lpfn_wnd_proc: wnd_proc,
                            cb_cls_extra: 0,
                            cb_wnd_extra: 0,
                            h_instance: hinst,
                            h_icon: null_mut(),
                            h_cursor: null_mut(),
                            hbr_background: null_mut(),
                            lpsz_menu_name: null(),
                            lpsz_class_name: class_name.as_ptr(),
                        };
                        let _ = RegisterClassW(&wc);
                        let hwnd = CreateWindowExW(
                            0,
                            class_name.as_ptr(),
                            title.as_ptr(),
                            0,
                            0,
                            0,
                            0,
                            0,
                            null_mut(),
                            null_mut(),
                            hinst,
                            null_mut(),
                        );
                        if hwnd.is_null() {
                            let _ = tx.send(false);
                            return;
                        }
                        // Resource ID 1 is our embedded klar-rgb.ico from build.rs (MAKEINTRESOURCEW)
                        let mut hicon = LoadIconW(hinst, std::ptr::without_provenance::<u16>(1));
                        if hicon.is_null() {
                            hicon =
                                LoadIconW(null_mut(), std::ptr::without_provenance::<u16>(32512));
                        }
                        let nid = make_nid(hwnd, hicon);
                        if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
                            DestroyWindow(hwnd);
                            let _ = tx.send(false);
                            return;
                        }
                        let pnotify = RegisterPowerSettingNotification(
                            hwnd,
                            &GUID_CONSOLE_DISPLAY_STATE,
                            DEVICE_NOTIFY_WINDOW_HANDLE,
                        );
                        POWER_NOTIFY.store(pnotify as isize, Ordering::Release);
                        TRAY_HWND.store(hwnd as isize, Ordering::Release);
                        let _ = tx.send(true);

                        let mut msg: Msg = std::mem::zeroed();
                        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                })
                .ok()?;

            if rx.recv().unwrap_or(false) {
                Some(Self)
            } else {
                None
            }
        }

        pub fn set_menu_state(
            &self,
            profiles: Vec<String>,
            active_profile: Option<String>,
            autostart: bool,
        ) {
            if let Ok(mut g) = shared().lock() {
                g.profiles = profiles;
                g.active_profile = active_profile;
                g.autostart = autostart;
            }
        }

        pub fn poll_event(&self) -> Option<TrayEvent> {
            shared().lock().ok().and_then(|mut g| g.events.pop_front())
        }

        pub fn shutdown(&self) {
            let raw = TRAY_HWND.swap(0, Ordering::AcqRel);
            if raw != 0 {
                let hwnd = raw as *mut c_void;
                // SAFETY: Valid window handle registered by spawn(); removes tray icon immediately.
                unsafe {
                    let nid = make_nid(hwnd, null_mut());
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            }
        }
    }

    impl Drop for SystemTray {
        fn drop(&mut self) {
            self.shutdown();
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::TrayEvent;

    pub struct SystemTray;

    impl SystemTray {
        pub fn spawn() -> Option<Self> {
            None
        }

        pub fn set_menu_state(
            &self,
            _profiles: Vec<String>,
            _active_profile: Option<String>,
            _autostart: bool,
        ) {
        }

        pub fn poll_event(&self) -> Option<TrayEvent> {
            None
        }

        pub fn shutdown(&self) {}
    }
}

pub use imp::SystemTray;
