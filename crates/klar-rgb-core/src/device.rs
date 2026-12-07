use crate::error::CoreError;
use crate::led::Rgb;

/// Known ASUS Aura USB HID controller Product IDs (Vendor ID `0x0B05`).
pub const ASUS_VID: u16 = 0x0B05;
const ASUS_AURA_USB_PIDS: &[u16] = &[
    0x19AF, 0x18F3, 0x1939, 0x1A5C, 0x1B11, 0x1872, 0x18A3, 0x18A5,
];

/// Known Razer USB HID mouse Product IDs (Vendor ID `0x1532`).
pub const RAZER_VID: u16 = 0x1532;
struct RazerDeviceSpec {
    pid: u16,
    name: &'static str,
    led_count: usize,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    transaction_id: u8,
}
const RAZER_SPECS: &[RazerDeviceSpec] = &[
    RazerDeviceSpec {
        pid: 0x0099,
        name: "Razer Basilisk V3",
        led_count: 13,
        transaction_id: 0x3F,
    },
    RazerDeviceSpec {
        pid: 0x00C8,
        name: "Razer Pro Click V2 Vertical",
        led_count: 18,
        transaction_id: 0x1F,
    },
];

/// Known Alienware / Dell Monitor AlienFX USB HID Product IDs (Vendor ID `0x187C`).
pub const ALIENWARE_VID: u16 = 0x187C;
const ALIENWARE_MONITOR_PIDS: &[u16] = &[
    0x1015, // AW2725QF
    0x100E, // AW3423DWF
    0x1013, // AW3225QF
    0x0550, 0x0551, 0x1001, 0x1002, 0x1008, 0x1010,
];

const AURA_REPORT_ID: u8 = 0xEC;
#[cfg(target_os = "windows")]
const AURA_CMD_CONFIG: u8 = 0xB0;
const AURA_CMD_DIRECT_MODE: u8 = 0x35;
const AURA_CMD_DIRECT_SET: u8 = 0x40;
const AURA_PACKET_LEN: usize = 65;
const AURA_MAX_LEDS_PER_PACKET: usize = 20;

#[cfg(any(target_os = "windows", test))]
const RAZER_REPORT_LEN: usize = 91; // 1 byte report ID (0x00) + 90 byte Razer report
#[cfg(any(target_os = "windows", test))]
const RAZER_MAX_LEDS_PER_PACKET: usize = 20;

#[cfg(any(target_os = "windows", test))]
const ALIENFX_V9_REPORT_LEN: usize = 193;
#[cfg(any(target_os = "windows", test))]
const ALIENFX_V6_REPORT_LEN: usize = 65;
#[cfg(any(target_os = "windows", test))]
const ALIENFX_V4_REPORT_LEN: usize = 34;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    DryRun,
    AsusAura,
    RazerChroma,
    AlienwareMonitor,
}

/// Metadata describing a discovered RGB device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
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
                kind: DeviceKind::DryRun,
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

fn find_razer_spec(pid: u16) -> Option<&'static RazerDeviceSpec> {
    RAZER_SPECS.iter().find(|s| s.pid == pid)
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
    let capped = &chunk[..chunk.len().min(AURA_MAX_LEDS_PER_PACKET)];
    let mut pkt = [0u8; AURA_PACKET_LEN];
    pkt[0] = AURA_REPORT_ID;
    pkt[1] = AURA_CMD_DIRECT_SET;
    pkt[2] = if is_last { 0x80 | channel } else { channel };
    pkt[3] = offset as u8;
    pkt[4] = capped.len() as u8;
    for (i, px) in capped.iter().enumerate() {
        let base = 5 + i * 3;
        pkt[base] = px.r;
        pkt[base + 1] = px.g;
        pkt[base + 2] = px.b;
    }
    pkt
}

/// Build a 91-byte Razer HID Feature Report (`[0x00, 90-byte Razer packet]`) with XOR CRC.
#[cfg(any(target_os = "windows", test))]
fn build_razer_report(
    transaction_id: u8,
    command_class: u8,
    command_id: u8,
    args: &[u8],
) -> [u8; RAZER_REPORT_LEN] {
    let mut buf = [0u8; RAZER_REPORT_LEN];
    buf[0] = 0x00; // HID report ID
    buf[1] = 0x00; // status = new command
    buf[2] = transaction_id;
    buf[3] = 0x00; // remaining packets high
    buf[4] = 0x00; // remaining packets low
    buf[5] = 0x00; // protocol type
    let len = args.len().min(80);
    buf[6] = len as u8;
    buf[7] = command_class;
    buf[8] = command_id;
    buf[9..9 + len].copy_from_slice(&args[..len]);
    let mut crc = 0u8;
    for &b in &buf[3..89] {
        crc ^= b;
    }
    buf[89] = crc;
    buf[90] = 0x00;
    buf
}

#[cfg(any(target_os = "windows", test))]
fn build_razer_custom_mode_report(transaction_id: u8) -> [u8; RAZER_REPORT_LEN] {
    // Extended Matrix Effect: varstore=0x00 (NOSTORE/volatile), led_id=0x00, effect=0x08 (custom frame)
    build_razer_report(
        transaction_id,
        0x0F,
        0x02,
        &[0x00, 0x00, 0x08, 0x00, 0x00, 0x00],
    )
}

#[cfg(any(target_os = "windows", test))]
fn build_razer_custom_frame_report(
    transaction_id: u8,
    row: u8,
    start_col: u8,
    leds: &[Rgb],
) -> [u8; RAZER_REPORT_LEN] {
    let capped = &leds[..leds.len().min(RAZER_MAX_LEDS_PER_PACKET)];
    let stop_col = start_col.saturating_add(capped.len().saturating_sub(1) as u8);
    let mut args = [0u8; 80];
    args[0] = 0x00; // varstore = volatile
    args[1] = row;
    args[2] = start_col;
    args[3] = stop_col;
    args[4] = 0x00;
    for (i, px) in capped.iter().enumerate() {
        let base = 5 + i * 3;
        args[base] = px.r;
        args[base + 1] = px.g;
        args[base + 2] = px.b;
    }
    let data_len = 5 + capped.len() * 3;
    build_razer_report(transaction_id, 0x0F, 0x03, &args[..data_len])
}

/// Build an AlienFX v9 193-byte direct-color packet for Alienware monitors (`0xFFDA/0x00DA`).
#[cfg(any(target_os = "windows", test))]
fn build_alienfx_v9_color_packet(
    led_id: u8,
    color: Rgb,
    brightness: u8,
) -> [u8; ALIENFX_V9_REPORT_LEN] {
    let mut pkt = [0u8; ALIENFX_V9_REPORT_LEN];
    pkt[0] = 0x00; // HID Report ID 0
    pkt[1] = 0x40;
    pkt[2] = 0xC6;
    pkt[7] = 0x0A;
    pkt[9] = 0x6E;
    pkt[11] = 0x82;
    pkt[65] = 0x51;
    pkt[66] = 0x87;
    pkt[67] = 0xD0;
    pkt[68] = 0x04;
    pkt[69] = led_id;
    pkt[70] = color.r;
    pkt[71] = color.g;
    pkt[72] = color.b;
    pkt[73] = brightness;
    let mut checksum = 0x6Eu8;
    for &b in &pkt[65..74] {
        checksum ^= b;
    }
    pkt[74] = checksum;
    pkt
}

#[cfg(any(target_os = "windows", test))]
const ALIENFX_V9_OEM_KEY_AW2725QF: &[u8] = &[
    0x1D, 0xC6, 0x32, 0x5A, 0x3F, 0xD1, 0x85, 0xCD, 0x57, 0x1A, 0xED, 0xB8, 0x62,
];

#[cfg(any(target_os = "windows", test))]
const ALIENFX_V9_OEM_KEY_AW3423DWF: &[u8] = &[
    0xF5, 0x3F, 0xC1, 0x39, 0x44, 0x3A, 0x31, 0x79, 0x0D, 0xB1, 0x82, 0x76,
];

#[cfg(any(target_os = "windows", test))]
fn generate_alienfx_v9_key(oem_key: &[u8], response: &[u8]) -> [u8; 8] {
    let mut syn_key = [0u8; 8];
    let mut sk_idx = 0usize;
    let mut ok_idx = 0usize;
    while ok_idx < oem_key.len() && sk_idx < 8 {
        let sub_len = ((oem_key[ok_idx] & 1) + ((oem_key[ok_idx] & 0x10) >> 4)) as usize;
        for _ in 0..sub_len {
            if sk_idx >= 8 || ok_idx + 1 >= oem_key.len() {
                break;
            }
            syn_key[sk_idx] = oem_key[ok_idx + 1] ^ oem_key[ok_idx];
            ok_idx += 1;
            sk_idx += 1;
        }
        ok_idx += 1;
    }

    if response.len() < 16 {
        return syn_key;
    }

    let v15 = u16::from(response[15]) | (u16::from(response[0]) << 8);
    let parity_odd = (v15.count_ones() % 2) != 0;
    let mut out = [0u8; 8];
    if parity_odd {
        out.copy_from_slice(&response[0..8]);
        let idx = (response[14] & 0x07) as usize;
        out[idx] ^= response[idx + 8];
    } else {
        out.copy_from_slice(&response[8..16]);
        let idx = (response[6] & 0x07) as usize;
        out[idx] ^= response[idx];
    }

    for i in 0..8 {
        syn_key[i] ^= out[i];
    }
    syn_key
}

/// Build an AlienFX v6 65-byte direct-color packet for Alienware monitors (`0x92 0x37 ...`).
#[cfg(any(target_os = "windows", test))]
fn build_alienfx_v6_color_packet(zone_mask: u8, color: Rgb) -> [u8; ALIENFX_V6_REPORT_LEN] {
    let mut pkt = [0xFFu8; ALIENFX_V6_REPORT_LEN];
    pkt[0] = 0x00; // HID Report ID 0
    pkt[1] = 0x92;
    pkt[2] = 0x37;
    pkt[3] = 0x0A; // payload length
    pkt[4] = 0x00;
    pkt[5] = 0x51;
    pkt[6] = 0x87; // Color opcode
    pkt[7] = 0xD0;
    pkt[8] = 0x04; // Color type
    pkt[9] = zone_mask;
    pkt[10] = color.r;
    pkt[11] = color.g;
    pkt[12] = color.b;
    pkt[13] = 0x64; // brightness = 100
    pkt[14] = color.r ^ color.g ^ color.b ^ zone_mask ^ 0x08;
    pkt
}

/// Build an AlienFX v4 34-byte direct-color packet (`0x00 0x03 0x27 ...`).
#[cfg(any(target_os = "windows", test))]
fn build_alienfx_v4_color_packet(zone_id: u8, color: Rgb) -> [u8; ALIENFX_V4_REPORT_LEN] {
    let mut pkt = [0u8; ALIENFX_V4_REPORT_LEN];
    pkt[0] = 0x00; // HID Report ID 0
    pkt[1] = 0x03;
    pkt[2] = 0x27; // SetOneColor
    pkt[3] = color.r;
    pkt[4] = color.g;
    pkt[5] = color.b;
    pkt[6] = 0x00;
    pkt[7] = 1; // 1 zone
    pkt[8] = zone_id;
    pkt
}

#[cfg(target_os = "windows")]
fn build_alienfx_v4_control_packet(ctrl: u8) -> [u8; ALIENFX_V4_REPORT_LEN] {
    let mut pkt = [0u8; ALIENFX_V4_REPORT_LEN];
    pkt[0] = 0x00;
    pkt[1] = 0x03;
    pkt[2] = 0x21;
    pkt[3] = 0x00;
    pkt[4] = ctrl;
    pkt[5] = 0xFF;
    pkt[6] = 0xFF;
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
        let mut seen: Vec<(u16, u16)> = Vec::new();
        for dev in api.device_list() {
            let vid = dev.vendor_id();
            let pid = dev.product_id();
            if seen.contains(&(vid, pid)) {
                continue;
            }
            if vid == ASUS_VID && ASUS_AURA_USB_PIDS.contains(&pid) {
                let is_aura_iface = dev.usage_page() == 0xFF72 || dev.interface_number() == 2;
                if !is_aura_iface {
                    continue;
                }
                seen.push((vid, pid));
                let product = dev
                    .product_string()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("ASUS AURA LED Controller");
                found.push(DeviceInfo {
                    id: format!("asus:{vid:04x}:{pid:04x}"),
                    name: format!("{product} ({vid:04X}:{pid:04X})"),
                    kind: DeviceKind::AsusAura,
                    vid,
                    pid,
                    default_led_count: 30,
                    is_dry_run: false,
                });
            } else if vid == RAZER_VID
                && let Some(spec) = find_razer_spec(pid)
            {
                seen.push((vid, pid));
                found.push(DeviceInfo {
                    id: format!("razer:{vid:04x}:{pid:04x}"),
                    name: format!("{} ({vid:04X}:{pid:04X})", spec.name),
                    kind: DeviceKind::RazerChroma,
                    vid,
                    pid,
                    default_led_count: spec.led_count,
                    is_dry_run: false,
                });
            } else if vid == ALIENWARE_VID && ALIENWARE_MONITOR_PIDS.contains(&pid) {
                seen.push((vid, pid));
                let product = alienware_monitor_name(pid, dev.product_string());
                found.push(DeviceInfo {
                    id: format!("alienware:{vid:04x}:{pid:04x}"),
                    name: format!("{product} ({vid:04X}:{pid:04X})"),
                    kind: DeviceKind::AlienwareMonitor,
                    vid,
                    pid,
                    default_led_count: 3,
                    is_dry_run: false,
                });
            }
        }
        found
    }

    pub fn open_device(info: &DeviceInfo) -> Result<Box<dyn RgbOutput>, CoreError> {
        match info.kind {
            DeviceKind::DryRun => Ok(Box::new(DryRunDevice::new(info.default_led_count))),
            DeviceKind::AsusAura => Ok(Box::new(AsusAuraUsbDevice::open(info.vid, info.pid)?)),
            DeviceKind::RazerChroma => Ok(Box::new(RazerUsbDevice::open(info.vid, info.pid)?)),
            DeviceKind::AlienwareMonitor => {
                Ok(Box::new(AlienwareMonitorDevice::open(info.vid, info.pid)?))
            }
        }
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
                    kind: DeviceKind::AsusAura,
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

    pub struct RazerUsbDevice {
        info: DeviceInfo,
        device: HidDevice,
        transaction_id: u8,
        mode_initialized: bool,
    }

    impl RazerUsbDevice {
        pub fn open(vid: u16, pid: u16) -> Result<Self, CoreError> {
            let spec = find_razer_spec(pid)
                .ok_or_else(|| CoreError::DeviceNotFound(format!("{vid:04X}:{pid:04X}")))?;
            let api = HidApi::new().map_err(|e| CoreError::Hid(e.to_string()))?;

            // Razer exposes several HID interfaces; find the one that accepts the 91-byte feature report
            let mode_pkt = build_razer_custom_mode_report(spec.transaction_id);
            let mut last_err = None;
            for dev in api
                .device_list()
                .filter(|d| d.vendor_id() == vid && d.product_id() == pid)
            {
                match dev.open_device(&api) {
                    Ok(opened) => {
                        if opened.send_feature_report(&mode_pkt).is_ok() {
                            crate::diag::info(&format!(
                                "opened {} ({vid:04X}:{pid:04X}, iface {})",
                                spec.name,
                                dev.interface_number()
                            ));
                            return Ok(Self {
                                info: DeviceInfo {
                                    id: format!("razer:{vid:04x}:{pid:04x}"),
                                    name: format!("{} ({vid:04X}:{pid:04X})", spec.name),
                                    kind: DeviceKind::RazerChroma,
                                    vid,
                                    pid,
                                    default_led_count: spec.led_count,
                                    is_dry_run: false,
                                },
                                device: opened,
                                transaction_id: spec.transaction_id,
                                mode_initialized: true,
                            });
                        }
                    }
                    Err(e) => last_err = Some(e.to_string()),
                }
            }
            Err(CoreError::Hid(format!(
                "could not open Razer control interface for {vid:04X}:{pid:04X}{}",
                last_err.map(|e| format!(": {e}")).unwrap_or_default()
            )))
        }
    }

    impl RgbOutput for RazerUsbDevice {
        fn info(&self) -> &DeviceInfo {
            &self.info
        }

        fn apply(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
            if leds.is_empty() {
                return Ok(());
            }
            if !self.mode_initialized {
                let mode_pkt = build_razer_custom_mode_report(self.transaction_id);
                self.device
                    .send_feature_report(&mode_pkt)
                    .map_err(|e| CoreError::Hid(format!("Razer mode init failed: {e}")))?;
                self.mode_initialized = true;
            }
            let frame_pkt = build_razer_custom_frame_report(self.transaction_id, 0, 0, leds);
            self.device
                .send_feature_report(&frame_pkt)
                .map_err(|e| CoreError::Hid(format!("Razer frame write failed: {e}")))?;
            Ok(())
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AlienFxProto {
        Unknown,
        V9,
        V6,
        V4,
    }

    /// Raw Win32 HID handle wrapper so we can call `HidD_SetOutputReport` (EP0 control transfer),
    /// which AlienFX v9 (193-byte) and v4 (34-byte) monitors require instead of `WriteFile`.
    struct WinHidHandle(*mut std::ffi::c_void);
    // SAFETY: The Win32 file handle is owned exclusively by `AlienwareMonitorDevice` inside a single worker thread.
    unsafe impl Send for WinHidHandle {}

    impl WinHidHandle {
        fn open(path: &std::ffi::CStr) -> Result<Self, CoreError> {
            use std::os::windows::ffi::OsStrExt;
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
                    lp_security_attributes: *const std::ffi::c_void,
                    dw_creation_disposition: u32,
                    dw_flags_and_attributes: u32,
                    h_template_file: *mut std::ffi::c_void,
                ) -> *mut std::ffi::c_void;
            }

            let wide: Vec<u16> = std::ffi::OsStr::new(path.to_string_lossy().as_ref())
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
                    hid_device_object: *mut std::ffi::c_void,
                    report_buffer: *const std::ffi::c_void,
                    report_buffer_length: u32,
                ) -> u8;
            }
            // SAFETY: Valid owned HID handle and byte slice pointer/length.
            let ok = unsafe {
                HidD_SetOutputReport(
                    self.0,
                    buf.as_ptr().cast::<std::ffi::c_void>(),
                    buf.len() as u32,
                )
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

        fn get_input_report(&self, buf: &mut [u8]) -> Result<(), CoreError> {
            #[link(name = "hid")]
            unsafe extern "system" {
                fn HidD_GetInputReport(
                    hid_device_object: *mut std::ffi::c_void,
                    report_buffer: *mut std::ffi::c_void,
                    report_buffer_length: u32,
                ) -> u8;
            }
            // SAFETY: Valid owned HID handle and mutable byte slice pointer/length.
            let ok = unsafe {
                HidD_GetInputReport(
                    self.0,
                    buf.as_mut_ptr().cast::<std::ffi::c_void>(),
                    buf.len() as u32,
                )
            };
            if ok == 0 {
                Err(CoreError::Hid(format!(
                    "HidD_GetInputReport({}B) failed: {}",
                    buf.len(),
                    std::io::Error::last_os_error()
                )))
            } else {
                Ok(())
            }
        }
    }

    impl Drop for WinHidHandle {
        fn drop(&mut self) {
            unsafe extern "system" {
                fn CloseHandle(h_object: *mut std::ffi::c_void) -> i32;
            }
            // SAFETY: Closes the owned Win32 handle once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn alienware_monitor_name(pid: u16, product: Option<&str>) -> &str {
        match pid {
            0x1015 => "Alienware AW2725QF",
            0x100E => "Alienware AW3423DWF",
            0x1013 => "Alienware AW3225QF",
            _ => product
                .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("HID Device"))
                .unwrap_or("Alienware Monitor AlienFX"),
        }
    }

    pub struct AlienwareMonitorDevice {
        info: DeviceInfo,
        device: HidDevice,
        win_handle: Option<WinHidHandle>,
        proto: AlienFxProto,
        last_v9_zones: [Option<Rgb>; 3],
    }

    impl AlienwareMonitorDevice {
        pub fn open(vid: u16, pid: u16) -> Result<Self, CoreError> {
            let api = HidApi::new().map_err(|e| CoreError::Hid(e.to_string()))?;
            let target = api
                .device_list()
                .find(|d| d.vendor_id() == vid && d.product_id() == pid)
                .ok_or_else(|| CoreError::DeviceNotFound(format!("{vid:04X}:{pid:04X}")))?;
            let product = alienware_monitor_name(pid, target.product_string()).to_owned();
            let win_handle = WinHidHandle::open(target.path()).ok();
            let device = target
                .open_device(&api)
                .map_err(|e| CoreError::Hid(format!("failed to open {vid:04X}:{pid:04X}: {e}")))?;
            let mut desc = [0u8; 256];
            let desc_info = match device.get_report_descriptor(&mut desc) {
                Ok(n) => {
                    let hex: Vec<String> = desc[..n.min(64)]
                        .iter()
                        .map(|b| format!("{b:02X}"))
                        .collect();
                    format!("desc({n}B)={}", hex.join(" "))
                }
                Err(e) => format!("desc_err={e}"),
            };
            crate::diag::info(&format!(
                "opened {product} ({vid:04X}:{pid:04X}, iface={}, usage_page=0x{:04X}, usage=0x{:04X}, win_handle={}, {desc_info})",
                target.interface_number(),
                target.usage_page(),
                target.usage(),
                win_handle.is_some(),
            ));
            Ok(Self {
                info: DeviceInfo {
                    id: format!("alienware:{vid:04x}:{pid:04x}"),
                    name: format!("{product} ({vid:04X}:{pid:04X})"),
                    kind: DeviceKind::AlienwareMonitor,
                    vid,
                    pid,
                    default_led_count: 3,
                    is_dry_run: false,
                },
                device,
                win_handle,
                proto: AlienFxProto::Unknown,
                last_v9_zones: [None; 3],
            })
        }

        fn send_output(&self, step: &str, pkt: &[u8]) -> Result<(), CoreError> {
            let write_err = match self.device.write(pkt) {
                Ok(_) => return Ok(()),
                Err(e) => e.to_string(),
            };
            if let Some(ref h) = self.win_handle {
                h.set_output_report(pkt).map_err(|e| {
                    CoreError::Hid(format!(
                        "[{step}] {e}; hid_write({}B)={write_err}",
                        pkt.len(),
                    ))
                })
            } else {
                Err(CoreError::Hid(format!(
                    "[{step}] hid_write({}B) failed: {write_err}",
                    pkt.len(),
                )))
            }
        }

        fn v9_params(&self) -> (&'static [u8], u8, [u8; 3], u8) {
            if self.info.pid == 0x1015 {
                // Alienware AW2725QF (187C:1015): Logo=0x02, Number=0x01, Power=0x04, All=0x07
                (ALIENFX_V9_OEM_KEY_AW2725QF, 0x07, [0x02, 0x01, 0x04], 0xFF)
            } else {
                // Alienware AW3423DWF (187C:100E): Logo=0x01, Number=0x02, Power=0x08, All=0x0B
                (ALIENFX_V9_OEM_KEY_AW3423DWF, 0x0B, [0x01, 0x02, 0x08], 0x64)
            }
        }

        fn perform_v9_login(&self, oem_key: &[u8]) -> Result<(), CoreError> {
            let mut init_pkt = [0u8; ALIENFX_V9_REPORT_LEN];
            init_pkt[0] = 0x00;
            init_pkt[1] = 0x40;
            init_pkt[2] = 0xE1;
            init_pkt[3] = 0x01;
            self.send_output("v9_init", &init_pkt)?;

            let mut resp = [0u8; ALIENFX_V9_REPORT_LEN];
            resp[0] = 0x00;
            if let Some(ref h) = self.win_handle {
                h.get_input_report(&mut resp)
                    .map_err(|e| CoreError::Hid(format!("[v9_challenge] {e}")))?;
            } else {
                let n = self
                    .device
                    .read_timeout(&mut resp, 250)
                    .map_err(|e| CoreError::Hid(format!("[v9_challenge] read failed: {e}")))?;
                if n < 17 {
                    return Err(CoreError::Hid(format!(
                        "[v9_challenge] short read ({n} bytes, expected >= 17)"
                    )));
                }
            }

            let key = generate_alienfx_v9_key(oem_key, &resp[1..17]);
            let mut login_pkt = [0u8; ALIENFX_V9_REPORT_LEN];
            login_pkt[0] = 0x00;
            login_pkt[1] = 0x40;
            login_pkt[2] = 0xE1;
            login_pkt[3] = 0x02;
            login_pkt[65..73].copy_from_slice(&key);
            self.send_output("v9_login", &login_pkt)?;
            Ok(())
        }

        fn apply_v9(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
            let (oem_key, all_mask, zone_ids, brightness) = self.v9_params();
            let c0 = leds[0];
            let c1 = leds.get(1).copied().unwrap_or(c0);
            let c2 = leds.get(2).copied().unwrap_or(c0);
            let target = [c0, c1, c2];

            if target
                .iter()
                .zip(self.last_v9_zones.iter())
                .all(|(c, prev)| *prev == Some(*c))
            {
                return Ok(());
            }

            if c0 == c1 && c1 == c2 {
                self.perform_v9_login(oem_key)?;
                let pkt = build_alienfx_v9_color_packet(all_mask, c0, brightness);
                self.send_output("v9_color_all", &pkt)?;
                self.last_v9_zones = [Some(c0), Some(c0), Some(c0)];
                std::thread::sleep(std::time::Duration::from_millis(50));
            } else {
                for (i, (zone_id, px)) in zone_ids.into_iter().zip(target).enumerate() {
                    if self.last_v9_zones[i] == Some(px) {
                        continue;
                    }
                    self.perform_v9_login(oem_key)?;
                    let pkt = build_alienfx_v9_color_packet(zone_id, px, brightness);
                    self.send_output("v9_color_zone", &pkt)?;
                    self.last_v9_zones[i] = Some(px);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            Ok(())
        }

        fn apply_v6(&self, leds: &[Rgb]) -> Result<(), CoreError> {
            for (zone, px) in leds.iter().take(4).enumerate() {
                let mask = 1u8 << zone;
                let pkt = build_alienfx_v6_color_packet(mask, *px);
                self.device.write(&pkt).map_err(|e| {
                    CoreError::Hid(format!("AlienFX v6 write failed (zone {zone}): {e}"))
                })?;
            }
            Ok(())
        }

        fn apply_v4(&self, leds: &[Rgb]) -> Result<(), CoreError> {
            let _ = self.send_output("v4_ctrl4", &build_alienfx_v4_control_packet(4));
            let _ = self.send_output("v4_ctrl1", &build_alienfx_v4_control_packet(1));
            for (zone, px) in leds.iter().take(4).enumerate() {
                let pkt = build_alienfx_v4_color_packet(zone as u8, *px);
                self.send_output("v4_color", &pkt)?;
            }
            let _ = self.send_output("v4_ctrl3", &build_alienfx_v4_control_packet(3));
            Ok(())
        }
    }

    impl RgbOutput for AlienwareMonitorDevice {
        fn info(&self) -> &DeviceInfo {
            &self.info
        }

        fn apply(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
            if leds.is_empty() {
                return Ok(());
            }
            match self.proto {
                AlienFxProto::V9 => self.apply_v9(leds),
                AlienFxProto::V6 => self.apply_v6(leds),
                AlienFxProto::V4 => self.apply_v4(leds),
                AlienFxProto::Unknown => match self.apply_v9(leds) {
                    Ok(()) => {
                        self.proto = AlienFxProto::V9;
                        crate::diag::info("Alienware monitor using AlienFX v9 (193-byte + login)");
                        Ok(())
                    }
                    Err(e9) => {
                        if self.apply_v6(leds).is_ok() {
                            self.proto = AlienFxProto::V6;
                            crate::diag::info("Alienware monitor using AlienFX v6 (65-byte)");
                            Ok(())
                        } else if self.apply_v4(leds).is_ok() {
                            self.proto = AlienFxProto::V4;
                            crate::diag::info("Alienware monitor using AlienFX v4 (34-byte)");
                            Ok(())
                        } else {
                            Err(e9)
                        }
                    }
                },
            }
        }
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
        let mut name = "USB HID RGB Device".to_owned();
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
            if seen.contains(&(vid, pid)) {
                continue;
            }
            if vid == ASUS_VID && ASUS_AURA_USB_PIDS.contains(&pid) {
                seen.push((vid, pid));
                out.push((
                    PathBuf::from("/dev").join(dev_name),
                    DeviceInfo {
                        id: format!("asus:{vid:04x}:{pid:04x}"),
                        name: format!("{name} ({vid:04X}:{pid:04X})"),
                        kind: DeviceKind::AsusAura,
                        vid,
                        pid,
                        default_led_count: 30,
                        is_dry_run: false,
                    },
                ));
            } else if vid == RAZER_VID
                && let Some(spec) = find_razer_spec(pid)
            {
                seen.push((vid, pid));
                out.push((
                    PathBuf::from("/dev").join(dev_name),
                    DeviceInfo {
                        id: format!("razer:{vid:04x}:{pid:04x}"),
                        name: format!("{} ({vid:04X}:{pid:04X})", spec.name),
                        kind: DeviceKind::RazerChroma,
                        vid,
                        pid,
                        default_led_count: spec.led_count,
                        is_dry_run: false,
                    },
                ));
            } else if vid == ALIENWARE_VID && ALIENWARE_MONITOR_PIDS.contains(&pid) {
                seen.push((vid, pid));
                out.push((
                    PathBuf::from("/dev").join(dev_name),
                    DeviceInfo {
                        id: format!("alienware:{vid:04x}:{pid:04x}"),
                        name: format!("{name} ({vid:04X}:{pid:04X})"),
                        kind: DeviceKind::AlienwareMonitor,
                        vid,
                        pid,
                        default_led_count: 3,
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

    pub fn open_device(info: &DeviceInfo) -> Result<Box<dyn RgbOutput>, CoreError> {
        match info.kind {
            DeviceKind::DryRun => Ok(Box::new(DryRunDevice::new(info.default_led_count))),
            DeviceKind::AsusAura => Ok(Box::new(AsusAuraUsbDevice::open(info.vid, info.pid)?)),
            DeviceKind::RazerChroma | DeviceKind::AlienwareMonitor => Err(CoreError::Hid(
                "Razer/Alienware HID feature reports require Windows or hidraw ioctl backend"
                    .to_owned(),
            )),
        }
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

    pub fn open_device(info: &DeviceInfo) -> Result<Box<dyn RgbOutput>, CoreError> {
        if info.is_dry_run {
            return Ok(Box::new(DryRunDevice::new(info.default_led_count)));
        }
        Err(CoreError::DeviceNotFound(format!(
            "{:04X}:{:04X} (HID backend not implemented on this OS)",
            info.vid, info.pid
        )))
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

pub use platform::{AsusAuraUsbDevice, list_hid_devices, open_device};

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
                    let frame = guard.pending_frame.take();
                    if frame.is_none() && guard.shutdown {
                        break;
                    }
                    frame
                };
                if let Some(leds) = frame {
                    let res = output.apply(&leds);
                    let new_err = res.err().map(|e| e.to_string());
                    if let Ok(mut guard) = bg.state.lock() {
                        if let Some(ref e) = new_err
                            && guard.last_error.as_deref() != Some(e.as_str())
                        {
                            crate::diag::error(&format!("[{}] {e}", output.info().name));
                        }
                        guard.last_error = new_err;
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
    fn aura_razer_and_alienfx_packets_are_correctly_framed() {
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

        // Razer volatile custom frame packet + XOR CRC check
        let razer_mode = build_razer_custom_mode_report(0x3F);
        assert_eq!(razer_mode[0], 0x00);
        assert_eq!(razer_mode[2], 0x3F);
        assert_eq!(razer_mode[7], 0x0F);
        assert_eq!(razer_mode[8], 0x02);
        assert_eq!(razer_mode[9], 0x00); // volatile varstore

        let razer_frame = build_razer_custom_frame_report(0x3F, 0, 0, &leds);
        assert_eq!(razer_frame[7], 0x0F);
        assert_eq!(razer_frame[8], 0x03);
        assert_eq!(razer_frame[12], 1); // stop_col = 1 for 2 LEDs
        assert_eq!(&razer_frame[14..20], &[10, 20, 30, 40, 50, 60]);
        let expected_crc = razer_frame[3..89].iter().fold(0u8, |acc, &b| acc ^ b);
        assert_eq!(razer_frame[89], expected_crc);

        // AlienFX v9 monitor packet (193-byte, AW3423DWF brightness=0x64 and AW2725QF brightness=0xFF)
        let aw9_pkt = build_alienfx_v9_color_packet(0x0B, Rgb::new(0x33, 0xBB, 0xFF), 0x64);
        assert_eq!(aw9_pkt[0], 0x00);
        assert_eq!(aw9_pkt[1], 0x40);
        assert_eq!(aw9_pkt[2], 0xC6);
        assert_eq!(aw9_pkt[7], 0x0A);
        assert_eq!(aw9_pkt[9], 0x6E);
        assert_eq!(aw9_pkt[11], 0x82);
        assert_eq!(
            &aw9_pkt[0x41..=0x4A],
            &[0x51, 0x87, 0xD0, 0x04, 0x0B, 0x33, 0xBB, 0xFF, 0x64, 0x74]
        );
        let aw27_pkt = build_alienfx_v9_color_packet(0x07, Rgb::new(0xFF, 0x00, 0x80), 0xFF);
        assert_eq!(
            &aw27_pkt[0x41..=0x4A],
            &[
                0x51,
                0x87,
                0xD0,
                0x04,
                0x07,
                0xFF,
                0x00,
                0x80,
                0xFF,
                0x6E ^ 0x51 ^ 0x87 ^ 0xD0 ^ 0x04 ^ 0x07 ^ 0xFF ^ 0x80 ^ 0xFF,
            ]
        );

        // AlienFX v6 monitor packet (65-byte 0xFF-padded + checksum)
        let aw_pkt = build_alienfx_v6_color_packet(0x01, Rgb::new(255, 128, 0));
        assert_eq!(aw_pkt[0], 0x00);
        assert_eq!(aw_pkt[1], 0x92);
        assert_eq!(aw_pkt[2], 0x37);
        assert_eq!(aw_pkt[6], 0x87);
        assert_eq!(aw_pkt[9], 0x01);
        assert_eq!(&aw_pkt[10..13], &[255, 128, 0]);
        assert_eq!(aw_pkt[13], 0x64);
        assert_eq!(aw_pkt[14], 255 ^ 128 ^ 0x01 ^ 0x08);
        assert_eq!(aw_pkt[64], 0xFF);

        // AlienFX v4 monitor packet (34-byte)
        let aw4_pkt = build_alienfx_v4_color_packet(2, Rgb::new(10, 20, 30));
        assert_eq!(aw4_pkt[0], 0x00);
        assert_eq!(aw4_pkt[1], 0x03);
        assert_eq!(aw4_pkt[2], 0x27);
        assert_eq!(&aw4_pkt[3..6], &[10, 20, 30]);
        assert_eq!(aw4_pkt[7], 1);
        assert_eq!(aw4_pkt[8], 2);
    }

    #[test]
    fn alienfx_v9_key_generation_handles_odd_even_parity_and_short_response() {
        // Odd parity: response[0]=0x01 (1 bit), response[15]=0x00 -> popcount=1 (odd)
        let odd_resp: [u8; 16] = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60,
            0x02, 0x00,
        ];
        let k_aw27_odd = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW2725QF, &odd_resp);
        let k_aw34_odd = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW3423DWF, &odd_resp);
        assert_ne!(k_aw27_odd, k_aw34_odd);
        assert_ne!(k_aw27_odd, [0u8; 8]);

        // Even parity: response[0]=0x03 (2 bits), response[15]=0x00 -> popcount=2 (even)
        let mut even_resp = odd_resp;
        even_resp[0] = 0x03;
        let k_aw27_even = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW2725QF, &even_resp);
        assert_ne!(k_aw27_odd, k_aw27_even);

        // Short response (< 16 bytes) must not panic
        let short_key = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW2725QF, &[0xAA; 4]);
        assert_ne!(short_key, [0u8; 8]);
    }

    #[test]
    fn async_rgb_worker_delivers_frames_and_surfaces_errors() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        struct MockOutput {
            info: DeviceInfo,
            received: Arc<Mutex<Vec<Vec<Rgb>>>>,
            fail: Arc<AtomicBool>,
        }

        impl RgbOutput for MockOutput {
            fn info(&self) -> &DeviceInfo {
                &self.info
            }
            fn apply(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
                if self.fail.load(Ordering::Relaxed) {
                    return Err(CoreError::Hid("simulated disconnect".to_owned()));
                }
                self.received.lock().unwrap().push(leds.to_vec());
                Ok(())
            }
        }

        let received = Arc::new(Mutex::new(Vec::new()));
        let fail = Arc::new(AtomicBool::new(false));
        let mock = MockOutput {
            info: DeviceInfo {
                id: "mock:0000:0001".to_owned(),
                name: "Mock RGB".to_owned(),
                kind: DeviceKind::DryRun,
                vid: 0,
                pid: 1,
                default_led_count: 2,
                is_dry_run: true,
            },
            received: Arc::clone(&received),
            fail: Arc::clone(&fail),
        };

        let worker = AsyncRgbWorker::spawn(Box::new(mock));
        worker.send(vec![Rgb::new(10, 20, 30), Rgb::new(40, 50, 60)]);
        for _ in 0..50 {
            if !received.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            received.lock().unwrap().last().unwrap(),
            &vec![Rgb::new(10, 20, 30), Rgb::new(40, 50, 60)]
        );
        assert!(worker.last_error().is_none());

        fail.store(true, Ordering::Relaxed);
        worker.send(vec![Rgb::BLACK; 2]);
        for _ in 0..50 {
            if worker.last_error().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            worker
                .last_error()
                .unwrap_or_default()
                .contains("simulated disconnect")
        );
    }
}
