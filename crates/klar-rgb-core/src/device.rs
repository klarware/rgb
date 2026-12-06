use crate::error::CoreError;
use crate::led::Rgb;

/// Known ASUS Aura USB HID controller Product IDs (Vendor ID `0x0B05`).
pub const ASUS_VID: u16 = 0x0B05;
const ASUS_AURA_USB_PIDS: &[u16] = &[
    0x19AF, 0x18F3, 0x1939, 0x1A5C, 0x1B11, 0x1872, 0x18A3, 0x18A5,
];

const AURA_REPORT_ID: u8 = 0xEC;
#[cfg(target_os = "windows")]
const AURA_CMD_CONFIG: u8 = 0xB0;
const AURA_CMD_DIRECT_MODE: u8 = 0x35;
const AURA_CMD_DIRECT_SET: u8 = 0x40;
const AURA_PACKET_LEN: usize = 65;
const AURA_MAX_LEDS_PER_PACKET: usize = 20;

/// Metadata describing a discovered RGB device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub vid: u16,
    pub pid: u16,
    pub default_led_count: usize,
    pub is_dry_run: bool,
}

/// Abstract RGB output target (real USB HID device or dry-run sink).
pub trait RgbOutput: Send {
    fn info(&self) -> &DeviceInfo;
    fn apply(&mut self, leds: &[Rgb]) -> Result<(), CoreError>;
}

/// Virtual dry-run device that never touches hardware.
pub struct DryRunDevice {
    info: DeviceInfo,
    last_frame: Vec<Rgb>,
}

impl DryRunDevice {
    pub fn new(led_count: usize) -> Self {
        Self {
            info: DeviceInfo {
                id: "dry-run".to_owned(),
                name: "Dry Run (Preview Only)".to_owned(),
                vid: 0,
                pid: 0,
                default_led_count: led_count,
                is_dry_run: true,
            },
            last_frame: Vec::new(),
        }
    }

    pub fn last_frame(&self) -> &[Rgb] {
        &self.last_frame
    }
}

impl RgbOutput for DryRunDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn apply(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
        self.last_frame.clear();
        self.last_frame.extend_from_slice(leds);
        Ok(())
    }
}

fn build_direct_mode_packet(channel: u8) -> [u8; AURA_PACKET_LEN] {
    let mut pkt = [0u8; AURA_PACKET_LEN];
    pkt[0] = AURA_REPORT_ID;
    pkt[1] = AURA_CMD_DIRECT_MODE;
    pkt[2] = channel;
    pkt[5] = 0xFF; // Direct (volatile) mode
    pkt
}

fn build_direct_rgb_packet(
    channel: u8,
    offset: usize,
    chunk: &[Rgb],
    is_last: bool,
) -> [u8; AURA_PACKET_LEN] {
    let mut pkt = [0u8; AURA_PACKET_LEN];
    pkt[0] = AURA_REPORT_ID;
    pkt[1] = AURA_CMD_DIRECT_SET;
    pkt[2] = if is_last { 0x80 | channel } else { channel };
    pkt[3] = offset as u8;
    pkt[4] = chunk.len() as u8;
    for (i, px) in chunk.iter().enumerate() {
        let base = 5 + i * 3;
        pkt[base] = px.r;
        pkt[base + 1] = px.g;
        pkt[base + 2] = px.b;
    }
    pkt
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    use hidapi::{HidApi, HidDevice};

    pub fn list_hid_devices() -> Vec<DeviceInfo> {
        let Ok(api) = HidApi::new() else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut seen_pids = Vec::new();
        for dev in api.device_list() {
            let vid = dev.vendor_id();
            let pid = dev.product_id();
            if vid == ASUS_VID && ASUS_AURA_USB_PIDS.contains(&pid) {
                let is_aura_iface = dev.usage_page() == 0xFF72 || dev.interface_number() == 2;
                if !is_aura_iface || seen_pids.contains(&pid) {
                    continue;
                }
                seen_pids.push(pid);
                let product = dev
                    .product_string()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("ASUS AURA LED Controller");
                found.push(DeviceInfo {
                    id: format!("asus:{vid:04x}:{pid:04x}"),
                    name: format!("{product} ({vid:04X}:{pid:04X})"),
                    vid,
                    pid,
                    default_led_count: 30,
                    is_dry_run: false,
                });
            }
        }
        found
    }

    pub struct AsusAuraUsbDevice {
        info: DeviceInfo,
        device: HidDevice,
        channel_count: u8,
        direct_mode_initialized: bool,
    }

    impl AsusAuraUsbDevice {
        pub fn open(vid: u16, pid: u16) -> Result<Self, CoreError> {
            let api = HidApi::new().map_err(|e| CoreError::Hid(e.to_string()))?;

            let target = api
                .device_list()
                .find(|d| {
                    d.vendor_id() == vid
                        && d.product_id() == pid
                        && (d.usage_page() == 0xFF72 || d.interface_number() == 2)
                })
                .or_else(|| {
                    api.device_list()
                        .find(|d| d.vendor_id() == vid && d.product_id() == pid)
                })
                .ok_or_else(|| CoreError::DeviceNotFound(format!("{vid:04X}:{pid:04X}")))?;

            let product = target
                .product_string()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("ASUS AURA LED Controller")
                .to_owned();

            let device = target
                .open_device(&api)
                .map_err(|e| CoreError::Hid(format!("failed to open {vid:04X}:{pid:04X}: {e}")))?;

            let channel_count = query_aura_channel_count(&device).unwrap_or(3).clamp(1, 4);
            crate::diag::info(&format!(
                "opened ASUS Aura USB {vid:04X}:{pid:04X} ({channel_count} addressable channel(s))"
            ));

            Ok(Self {
                info: DeviceInfo {
                    id: format!("asus:{vid:04x}:{pid:04x}"),
                    name: format!("{product} ({vid:04X}:{pid:04X})"),
                    vid,
                    pid,
                    default_led_count: 30,
                    is_dry_run: false,
                },
                device,
                channel_count,
                direct_mode_initialized: false,
            })
        }

        fn init_direct_mode(&mut self) -> Result<(), CoreError> {
            for ch in 0..self.channel_count {
                let pkt = build_direct_mode_packet(ch);
                self.device.write(&pkt).map_err(|e| {
                    CoreError::Hid(format!("direct mode init failed (ch {ch}): {e}"))
                })?;
            }
            self.direct_mode_initialized = true;
            Ok(())
        }
    }

    impl RgbOutput for AsusAuraUsbDevice {
        fn info(&self) -> &DeviceInfo {
            &self.info
        }

        fn apply(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
            if !self.direct_mode_initialized {
                self.init_direct_mode()?;
            }
            if leds.is_empty() {
                return Ok(());
            }
            let capped = &leds[..leds.len().min(120)];
            for ch in 0..self.channel_count {
                let mut offset = 0usize;
                while offset < capped.len() {
                    let count = (capped.len() - offset).min(AURA_MAX_LEDS_PER_PACKET);
                    let is_last = offset + count >= capped.len();
                    let pkt = build_direct_rgb_packet(
                        ch,
                        offset,
                        &capped[offset..offset + count],
                        is_last,
                    );
                    self.device
                        .write(&pkt)
                        .map_err(|e| CoreError::Hid(format!("HID write failed (ch {ch}): {e}")))?;
                    offset += count;
                }
            }
            Ok(())
        }
    }

    fn query_aura_channel_count(device: &HidDevice) -> Option<u8> {
        let mut req = [0u8; AURA_PACKET_LEN];
        req[0] = AURA_REPORT_ID;
        req[1] = AURA_CMD_CONFIG;
        device.write(&req).ok()?;
        let mut resp = [0u8; AURA_PACKET_LEN];
        let n = device.read_timeout(&mut resp, 150).ok()?;
        if n >= 10 && resp[0] == AURA_REPORT_ID && resp[1] == 0x30 {
            let ch = resp[6];
            if (1..=4).contains(&ch) {
                return Some(ch);
            }
        }
        None
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::path::PathBuf;

    fn parse_hid_id(uevent: &str) -> Option<(u16, u16, String)> {
        let mut vid = None;
        let mut pid = None;
        let mut name = "ASUS AURA LED Controller".to_owned();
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
                name = val.trim().to_owned();
            }
        }
        Some((vid?, pid?, name))
    }

    fn scan_hidraw() -> Vec<(PathBuf, DeviceInfo)> {
        let Ok(entries) = fs::read_dir("/sys/class/hidraw") else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = Vec::new();
        for entry in entries.flatten() {
            let dev_name = entry.file_name();
            let uevent_path = entry.path().join("device").join("uevent");
            let Ok(uevent) = fs::read_to_string(&uevent_path) else {
                continue;
            };
            let Some((vid, pid, name)) = parse_hid_id(&uevent) else {
                continue;
            };
            if vid == ASUS_VID && ASUS_AURA_USB_PIDS.contains(&pid) && !seen.contains(&pid) {
                seen.push(pid);
                let dev_path = PathBuf::from("/dev").join(dev_name);
                out.push((
                    dev_path,
                    DeviceInfo {
                        id: format!("asus:{vid:04x}:{pid:04x}"),
                        name: format!("{name} ({vid:04X}:{pid:04X})"),
                        vid,
                        pid,
                        default_led_count: 30,
                        is_dry_run: false,
                    },
                ));
            }
        }
        out
    }

    pub fn list_hid_devices() -> Vec<DeviceInfo> {
        scan_hidraw().into_iter().map(|(_, info)| info).collect()
    }

    pub struct AsusAuraUsbDevice {
        info: DeviceInfo,
        file: File,
        channel_count: u8,
        direct_mode_initialized: bool,
    }

    impl AsusAuraUsbDevice {
        pub fn open(vid: u16, pid: u16) -> Result<Self, CoreError> {
            let (dev_path, info) = scan_hidraw()
                .into_iter()
                .find(|(_, d)| d.vid == vid && d.pid == pid)
                .ok_or_else(|| CoreError::DeviceNotFound(format!("{vid:04X}:{pid:04X}")))?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&dev_path)
                .map_err(|e| {
                    CoreError::Hid(format!("failed to open {}: {e}", dev_path.display()))
                })?;
            Ok(Self {
                info,
                file,
                channel_count: 3,
                direct_mode_initialized: false,
            })
        }

        fn init_direct_mode(&mut self) -> Result<(), CoreError> {
            for ch in 0..self.channel_count {
                let pkt = build_direct_mode_packet(ch);
                self.file.write_all(&pkt).map_err(|e| {
                    CoreError::Hid(format!("direct mode init failed (ch {ch}): {e}"))
                })?;
            }
            self.direct_mode_initialized = true;
            Ok(())
        }
    }

    impl RgbOutput for AsusAuraUsbDevice {
        fn info(&self) -> &DeviceInfo {
            &self.info
        }

        fn apply(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
            if !self.direct_mode_initialized {
                self.init_direct_mode()?;
            }
            if leds.is_empty() {
                return Ok(());
            }
            let capped = &leds[..leds.len().min(120)];
            for ch in 0..self.channel_count {
                let mut offset = 0usize;
                while offset < capped.len() {
                    let count = (capped.len() - offset).min(AURA_MAX_LEDS_PER_PACKET);
                    let is_last = offset + count >= capped.len();
                    let pkt = build_direct_rgb_packet(
                        ch,
                        offset,
                        &capped[offset..offset + count],
                        is_last,
                    );
                    self.file
                        .write_all(&pkt)
                        .map_err(|e| CoreError::Hid(format!("HID write failed (ch {ch}): {e}")))?;
                    offset += count;
                }
            }
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
mod platform {
    use super::*;

    pub fn list_hid_devices() -> Vec<DeviceInfo> {
        Vec::new()
    }

    pub struct AsusAuraUsbDevice {
        info: DeviceInfo,
    }

    impl AsusAuraUsbDevice {
        pub fn open(vid: u16, pid: u16) -> Result<Self, CoreError> {
            Err(CoreError::DeviceNotFound(format!(
                "{vid:04X}:{pid:04X} (HID backend not implemented on this OS)"
            )))
        }
    }

    impl RgbOutput for AsusAuraUsbDevice {
        fn info(&self) -> &DeviceInfo {
            &self.info
        }

        fn apply(&mut self, _leds: &[Rgb]) -> Result<(), CoreError> {
            Ok(())
        }
    }
}

pub use platform::{AsusAuraUsbDevice, list_hid_devices};

/// Non-blocking background worker that owns an `RgbOutput` and always sends the
/// latest LED frame without stalling the UI or script thread on USB HID I/O.
pub struct AsyncRgbWorker {
    info: DeviceInfo,
    shared: std::sync::Arc<WorkerShared>,
    handle: Option<std::thread::JoinHandle<()>>,
}

struct WorkerShared {
    state: std::sync::Mutex<WorkerState>,
    cvar: std::sync::Condvar,
}

struct WorkerState {
    pending_frame: Option<Vec<Rgb>>,
    last_error: Option<String>,
    shutdown: bool,
}

impl AsyncRgbWorker {
    pub fn spawn(mut output: Box<dyn RgbOutput>) -> Self {
        let info = output.info().clone();
        let shared = std::sync::Arc::new(WorkerShared {
            state: std::sync::Mutex::new(WorkerState {
                pending_frame: None,
                last_error: None,
                shutdown: false,
            }),
            cvar: std::sync::Condvar::new(),
        });
        let bg = std::sync::Arc::clone(&shared);
        let handle = std::thread::spawn(move || {
            loop {
                let frame = {
                    let mut guard = match bg.state.lock() {
                        Ok(g) => g,
                        Err(_) => break,
                    };
                    while guard.pending_frame.is_none() && !guard.shutdown {
                        guard = match bg.cvar.wait(guard) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                    if guard.shutdown {
                        break;
                    }
                    guard.pending_frame.take()
                };
                if let Some(leds) = frame {
                    let res = output.apply(&leds);
                    if let Ok(mut guard) = bg.state.lock() {
                        guard.last_error = res.err().map(|e| e.to_string());
                    }
                }
            }
        });
        Self {
            info,
            shared,
            handle: Some(handle),
        }
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// Queue the latest frame for the background thread (overwriting any unsent older frame).
    pub fn send(&self, leds: Vec<Rgb>) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.pending_frame = Some(leds);
            self.shared.cvar.notify_one();
        }
    }

    pub fn last_error(&self) -> Option<String> {
        self.shared
            .state
            .lock()
            .ok()
            .and_then(|g| g.last_error.clone())
    }
}

impl Drop for AsyncRgbWorker {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.shutdown = true;
            self.shared.cvar.notify_one();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aura_packets_are_volatile_only_and_correctly_framed() {
        let mode_pkt = build_direct_mode_packet(1);
        assert_eq!(mode_pkt[0], 0xEC);
        assert_eq!(mode_pkt[1], 0x35);
        assert_eq!(mode_pkt[2], 1);
        assert_eq!(mode_pkt[5], 0xFF);

        let leds = [Rgb::new(10, 20, 30), Rgb::new(40, 50, 60)];
        let data_pkt = build_direct_rgb_packet(2, 0, &leds, true);
        assert_eq!(data_pkt[0], 0xEC);
        assert_eq!(data_pkt[1], 0x40);
        assert_eq!(data_pkt[2], 0x82); // apply flag 0x80 | channel 2
        assert_eq!(data_pkt[3], 0);
        assert_eq!(data_pkt[4], 2);
        assert_eq!(&data_pkt[5..11], &[10, 20, 30, 40, 50, 60]);
    }
}
