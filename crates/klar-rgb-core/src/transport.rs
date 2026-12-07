//! Cross-platform USB HID transport abstraction.
//!
//! Isolates all OS-specific HID FFI (`hidapi` + Win32 `HidD_*` on Windows,
//! `/sys/class/hidraw` + `ioctl` on Linux) so every RGB protocol driver in
//! `device.rs` is 100% OS-agnostic and unit-testable with a mock transport.

use crate::error::CoreError;

#[derive(Debug, Clone)]
pub struct HidDeviceMeta {
    pub vid: u16,
    pub pid: u16,
    pub interface: i32,
    pub usage_page: u16,
    pub usage: u16,
    pub product: Option<String>,
    pub path: String,
}

/// Low-level OS USB HID transport implemented once per platform (and mocked in unit tests).
pub trait HidTransport: Send {
    fn write(&mut self, data: &[u8]) -> Result<usize, CoreError>;
    fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: i32) -> Result<usize, CoreError>;
    fn send_feature_report(&mut self, data: &[u8]) -> Result<(), CoreError>;
    fn get_input_report(&mut self, buf: &mut [u8]) -> Result<usize, CoreError>;
    fn set_output_report(&mut self, data: &[u8]) -> Result<(), CoreError>;
    fn report_descriptor(&mut self, buf: &mut [u8]) -> Result<usize, CoreError>;
}

pub fn enumerate_hid() -> Vec<HidDeviceMeta> {
    imp::enumerate_hid()
}

pub fn open_hid(path: &str) -> Result<Box<dyn HidTransport>, CoreError> {
    imp::open_hid(path)
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{HidDeviceMeta, HidTransport};
    use crate::error::CoreError;
    use hidapi::{HidApi, HidDevice};
    use std::ffi::{CString, OsStr, c_void};
    use std::os::windows::ffi::OsStrExt;

    /// Direct Win32 HID handle for Control-pipe `HidD_SetOutputReport` / `HidD_GetInputReport`.
    struct WinHidHandle(*mut c_void);

    // SAFETY: Win32 file handles are kernel objects safe to move between threads.
    unsafe impl Send for WinHidHandle {}

    impl WinHidHandle {
        fn open(path: &str) -> Result<Self, CoreError> {
            const GENERIC_READ: u32 = 0x8000_0000;
            const GENERIC_WRITE: u32 = 0x4000_0000;
            const FILE_SHARE_READ: u32 = 0x0000_0001;
            const FILE_SHARE_WRITE: u32 = 0x0000_0002;
            const OPEN_EXISTING: u32 = 3;
            const INVALID_HANDLE_VALUE: isize = -1;

            unsafe extern "system" {
                fn CreateFileW(
                    lp_file_name: *const u16,
                    dw_desired_access: u32,
                    dw_share_mode: u32,
                    lp_security_attributes: *const c_void,
                    dw_creation_disposition: u32,
                    dw_flags_and_attributes: u32,
                    h_template_file: *mut c_void,
                ) -> *mut c_void;
            }

            let wide: Vec<u16> = OsStr::new(path)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: Valid NUL-terminated UTF-16 path passed to Win32 CreateFileW.
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if handle.is_null() || handle as isize == INVALID_HANDLE_VALUE {
                return Err(CoreError::Hid(format!(
                    "CreateFileW failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            Ok(Self(handle))
        }

        fn set_output_report(&self, buf: &[u8]) -> Result<(), CoreError> {
            #[link(name = "hid")]
            unsafe extern "system" {
                fn HidD_SetOutputReport(
                    hid_device_object: *mut c_void,
                    report_buffer: *const c_void,
                    report_buffer_length: u32,
                ) -> u8;
            }
            // SAFETY: Valid owned HID handle and byte slice pointer/length.
            let ok = unsafe {
                HidD_SetOutputReport(self.0, buf.as_ptr().cast::<c_void>(), buf.len() as u32)
            };
            if ok == 0 {
                Err(CoreError::Hid(format!(
                    "HidD_SetOutputReport({}B) failed: {}",
                    buf.len(),
                    std::io::Error::last_os_error()
                )))
            } else {
                Ok(())
            }
        }

        fn get_input_report(&self, buf: &mut [u8]) -> Result<usize, CoreError> {
            #[link(name = "hid")]
            unsafe extern "system" {
                fn HidD_GetInputReport(
                    hid_device_object: *mut c_void,
                    report_buffer: *mut c_void,
                    report_buffer_length: u32,
                ) -> u8;
            }
            // SAFETY: Valid owned HID handle and mutable byte slice pointer/length.
            let ok = unsafe {
                HidD_GetInputReport(self.0, buf.as_mut_ptr().cast::<c_void>(), buf.len() as u32)
            };
            if ok == 0 {
                Err(CoreError::Hid(format!(
                    "HidD_GetInputReport({}B) failed: {}",
                    buf.len(),
                    std::io::Error::last_os_error()
                )))
            } else {
                Ok(buf.len())
            }
        }
    }

    impl Drop for WinHidHandle {
        fn drop(&mut self) {
            unsafe extern "system" {
                fn CloseHandle(h_object: *mut c_void) -> i32;
            }
            // SAFETY: Closes the owned Win32 handle once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    struct WinHidTransport {
        device: HidDevice,
        win_handle: Option<WinHidHandle>,
    }

    impl HidTransport for WinHidTransport {
        fn write(&mut self, data: &[u8]) -> Result<usize, CoreError> {
            self.device
                .write(data)
                .map_err(|e| CoreError::Hid(e.to_string()))
        }

        fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: i32) -> Result<usize, CoreError> {
            self.device
                .read_timeout(buf, timeout_ms)
                .map_err(|e| CoreError::Hid(e.to_string()))
        }

        fn send_feature_report(&mut self, data: &[u8]) -> Result<(), CoreError> {
            self.device
                .send_feature_report(data)
                .map_err(|e| CoreError::Hid(e.to_string()))
        }

        fn get_input_report(&mut self, buf: &mut [u8]) -> Result<usize, CoreError> {
            if let Some(ref h) = self.win_handle {
                h.get_input_report(buf)
            } else {
                self.read_timeout(buf, 250)
            }
        }

        fn set_output_report(&mut self, data: &[u8]) -> Result<(), CoreError> {
            if let Some(ref h) = self.win_handle {
                h.set_output_report(data)
            } else {
                Err(CoreError::Hid("Win32 HID handle unavailable".to_owned()))
            }
        }

        fn report_descriptor(&mut self, buf: &mut [u8]) -> Result<usize, CoreError> {
            self.device
                .get_report_descriptor(buf)
                .map_err(|e| CoreError::Hid(e.to_string()))
        }
    }

    pub fn enumerate_hid() -> Vec<HidDeviceMeta> {
        let Ok(api) = HidApi::new() else {
            return Vec::new();
        };
        api.device_list()
            .map(|dev| HidDeviceMeta {
                vid: dev.vendor_id(),
                pid: dev.product_id(),
                interface: dev.interface_number(),
                usage_page: dev.usage_page(),
                usage: dev.usage(),
                product: dev
                    .product_string()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned),
                path: dev.path().to_string_lossy().into_owned(),
            })
            .collect()
    }

    pub fn open_hid(path: &str) -> Result<Box<dyn HidTransport>, CoreError> {
        let api = HidApi::new().map_err(|e| CoreError::Hid(e.to_string()))?;
        let cpath = CString::new(path).map_err(|e| CoreError::Hid(e.to_string()))?;
        let win_handle = WinHidHandle::open(path).ok();
        let device = api
            .open_path(&cpath)
            .map_err(|e| CoreError::Hid(format!("failed to open HID path: {e}")))?;
        Ok(Box::new(WinHidTransport { device, win_handle }))
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{HidDeviceMeta, HidTransport};
    use crate::error::CoreError;
    use std::fs::{self, File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    unsafe extern "C" {
        fn ioctl(fd: i32, request: u64, ...) -> i32;
        fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
    }

    const fn hidraw_ioc(nr: u8, len: usize) -> u64 {
        // Linux _IOWR('H', nr, len): dir = 3 (read | write)
        (3u64 << 30) | (((len as u64) & 0x3FFF) << 16) | ((b'H' as u64) << 8) | (nr as u64)
    }

    struct LinuxHidTransport {
        file: File,
    }

    impl HidTransport for LinuxHidTransport {
        fn write(&mut self, data: &[u8]) -> Result<usize, CoreError> {
            self.file
                .write(data)
                .map_err(|e| CoreError::Hid(format!("hidraw write failed: {e}")))
        }

        fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: i32) -> Result<usize, CoreError> {
            const POLLIN: i16 = 0x0001;
            let mut pfd = PollFd {
                fd: self.file.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: Valid PollFd pointer and open file descriptor.
            let ready = unsafe { poll(&mut pfd, 1, timeout_ms) };
            if ready < 0 {
                return Err(CoreError::Hid(format!(
                    "hidraw poll failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            if ready == 0 {
                return Ok(0);
            }
            self.file
                .read(buf)
                .map_err(|e| CoreError::Hid(format!("hidraw read failed: {e}")))
        }

        fn send_feature_report(&mut self, data: &[u8]) -> Result<(), CoreError> {
            let req = hidraw_ioc(0x06, data.len()); // HIDIOCSFEATURE
            // SAFETY: Valid open hidraw fd and buffer pointer matching encoded ioctl length.
            let rc = unsafe { ioctl(self.file.as_raw_fd(), req, data.as_ptr()) };
            if rc < 0 {
                Err(CoreError::Hid(format!(
                    "HIDIOCSFEATURE({}B) failed: {}",
                    data.len(),
                    std::io::Error::last_os_error()
                )))
            } else {
                Ok(())
            }
        }

        fn get_input_report(&mut self, buf: &mut [u8]) -> Result<usize, CoreError> {
            let req = hidraw_ioc(0x0A, buf.len()); // HIDIOCGINPUT
            // SAFETY: Valid open hidraw fd and mutable buffer pointer matching encoded ioctl length.
            let rc = unsafe { ioctl(self.file.as_raw_fd(), req, buf.as_mut_ptr()) };
            if rc < 0 {
                Err(CoreError::Hid(format!(
                    "HIDIOCGINPUT({}B) failed: {}",
                    buf.len(),
                    std::io::Error::last_os_error()
                )))
            } else {
                Ok(rc as usize)
            }
        }

        fn set_output_report(&mut self, data: &[u8]) -> Result<(), CoreError> {
            let req = hidraw_ioc(0x0B, data.len()); // HIDIOCSOUTPUT
            // SAFETY: Valid open hidraw fd and buffer pointer matching encoded ioctl length.
            let rc = unsafe { ioctl(self.file.as_raw_fd(), req, data.as_ptr()) };
            if rc < 0 {
                Err(CoreError::Hid(format!(
                    "HIDIOCSOUTPUT({}B) failed: {}",
                    data.len(),
                    std::io::Error::last_os_error()
                )))
            } else {
                Ok(())
            }
        }

        fn report_descriptor(&mut self, _buf: &mut [u8]) -> Result<usize, CoreError> {
            Ok(0)
        }
    }

    fn parse_hid_id(uevent: &str) -> Option<(u16, u16, Option<String>)> {
        let mut vid = None;
        let mut pid = None;
        let mut name = None;
        for line in uevent.lines() {
            if let Some(val) = line.strip_prefix("HID_ID=") {
                let parts: Vec<&str> = val.split(':').collect();
                if parts.len() == 3 {
                    vid = u16::from_str_radix(parts[1].trim_start_matches('0'), 16)
                        .or_else(|_| u16::from_str_radix(parts[1], 16))
                        .ok();
                    pid = u16::from_str_radix(parts[2].trim_start_matches('0'), 16)
                        .or_else(|_| u16::from_str_radix(parts[2], 16))
                        .ok();
                }
            } else if let Some(val) = line.strip_prefix("HID_NAME=")
                && !val.trim().is_empty()
            {
                name = Some(val.trim().to_owned());
            }
        }
        Some((vid?, pid?, name))
    }

    pub fn enumerate_hid() -> Vec<HidDeviceMeta> {
        let Ok(entries) = fs::read_dir("/sys/class/hidraw") else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let dev_name = entry.file_name();
            let uevent_path = entry.path().join("device").join("uevent");
            let Ok(uevent) = fs::read_to_string(&uevent_path) else {
                continue;
            };
            let Some((vid, pid, product)) = parse_hid_id(&uevent) else {
                continue;
            };
            let iface = fs::read_to_string(
                entry
                    .path()
                    .join("device")
                    .join("..")
                    .join("bInterfaceNumber"),
            )
            .ok()
            .and_then(|s| i32::from_str_radix(s.trim(), 16).ok())
            .unwrap_or(-1);
            out.push(HidDeviceMeta {
                vid,
                pid,
                interface: iface,
                usage_page: 0,
                usage: 0,
                product,
                path: format!("/dev/{}", dev_name.to_string_lossy()),
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    pub fn open_hid(path: &str) -> Result<Box<dyn HidTransport>, CoreError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| CoreError::Hid(format!("failed to open {path}: {e}")))?;
        Ok(Box::new(LinuxHidTransport { file }))
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
mod imp {
    use super::{HidDeviceMeta, HidTransport};
    use crate::error::CoreError;

    pub fn enumerate_hid() -> Vec<HidDeviceMeta> {
        Vec::new()
    }

    pub fn open_hid(_path: &str) -> Result<Box<dyn HidTransport>, CoreError> {
        Err(CoreError::Hid(
            "USB HID transport is not implemented on this OS".to_owned(),
        ))
    }
}
