use crate::device::{DeviceInfo, DeviceKind, RgbOutput};
use crate::error::CoreError;
use crate::led::Rgb;
use crate::transport::{HidDeviceMeta, HidTransport, enumerate_hid, open_hid};

use super::HidDriver;

/// Known Razer Chroma USB HID Product IDs (Vendor ID `0x1532`).
pub const RAZER_VID: u16 = 0x1532;

struct RazerDeviceSpec {
    pid: u16,
    name: &'static str,
    led_count: usize,
    transaction_id: u8,
}

const RAZER_DEVICES: &[RazerDeviceSpec] = &[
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

const RAZER_REPORT_LEN: usize = 91; // 1-byte HID Report ID (0x00) + 90-byte Razer report
const RAZER_MAX_LEDS_PER_PACKET: usize = 25;

fn find_razer_spec(pid: u16) -> Option<&'static RazerDeviceSpec> {
    RAZER_DEVICES.iter().find(|s| s.pid == pid)
}

pub struct RazerChromaDriver;

impl HidDriver for RazerChromaDriver {
    fn kind(&self) -> DeviceKind {
        DeviceKind::RazerChroma
    }

    fn detect(&self, dev: &HidDeviceMeta) -> Option<DeviceInfo> {
        if dev.vid != RAZER_VID {
            return None;
        }
        let spec = find_razer_spec(dev.pid)?;
        Some(DeviceInfo {
            id: format!("razer:{:04x}:{:04x}", dev.vid, dev.pid),
            name: format!("{} ({:04X}:{:04X})", spec.name, dev.vid, dev.pid),
            kind: DeviceKind::RazerChroma,
            vid: dev.vid,
            pid: dev.pid,
            default_led_count: spec.led_count,
            is_dry_run: false,
        })
    }

    fn open(&self, info: &DeviceInfo) -> Result<Box<dyn RgbOutput>, CoreError> {
        Ok(Box::new(RazerUsbDevice::open(info.vid, info.pid)?))
    }
}

/// Build a 91-byte Razer HID Feature Report (`[0x00, 90-byte Razer packet]`) with XOR CRC.
fn build_razer_report(
    transaction_id: u8,
    command_class: u8,
    command_id: u8,
    args: &[u8],
) -> [u8; RAZER_REPORT_LEN] {
    let mut buf = [0u8; RAZER_REPORT_LEN];
    buf[0] = 0x00; // HID Report ID 0
    buf[1] = 0x00; // status = new command
    buf[2] = transaction_id;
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
    buf
}

/// Enable Razer Extended Matrix Custom Frame mode (volatile `varstore = 0x00`).
fn build_razer_custom_mode_report(transaction_id: u8) -> [u8; RAZER_REPORT_LEN] {
    build_razer_report(
        transaction_id,
        0x0F,
        0x02,
        &[0x00, 0x00, 0x08, 0x00, 0x00, 0x00],
    )
}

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

pub struct RazerUsbDevice {
    info: DeviceInfo,
    transport: Box<dyn HidTransport>,
    transaction_id: u8,
    mode_initialized: bool,
}

impl RazerUsbDevice {
    pub fn open(vid: u16, pid: u16) -> Result<Self, CoreError> {
        let spec = find_razer_spec(pid)
            .ok_or_else(|| CoreError::DeviceNotFound(format!("{vid:04X}:{pid:04X}")))?;

        let mode_pkt = build_razer_custom_mode_report(spec.transaction_id);
        let mut last_err = None;
        for dev in enumerate_hid()
            .into_iter()
            .filter(|d| d.vid == vid && d.pid == pid)
        {
            match open_hid(&dev.path) {
                Ok(mut opened) => {
                    if opened.send_feature_report(&mode_pkt).is_ok() {
                        crate::diag::info(&format!(
                            "opened {} ({vid:04X}:{pid:04X}, iface {})",
                            spec.name, dev.interface
                        ));
                        return Ok(Self::from_transport(
                            vid,
                            pid,
                            spec.name.to_owned(),
                            spec.led_count,
                            spec.transaction_id,
                            opened,
                            true,
                        ));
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

    pub fn from_transport(
        vid: u16,
        pid: u16,
        name: String,
        led_count: usize,
        transaction_id: u8,
        transport: Box<dyn HidTransport>,
        mode_initialized: bool,
    ) -> Self {
        Self {
            info: DeviceInfo {
                id: format!("razer:{vid:04x}:{pid:04x}"),
                name: format!("{name} ({vid:04X}:{pid:04X})"),
                kind: DeviceKind::RazerChroma,
                vid,
                pid,
                default_led_count: led_count,
                is_dry_run: false,
            },
            transport,
            transaction_id,
            mode_initialized,
        }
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
            self.transport
                .send_feature_report(&mode_pkt)
                .map_err(|e| CoreError::Hid(format!("Razer mode init failed: {e}")))?;
            self.mode_initialized = true;
        }
        let frame_pkt = build_razer_custom_frame_report(self.transaction_id, 0, 0, leds);
        self.transport
            .send_feature_report(&frame_pkt)
            .map_err(|e| CoreError::Hid(format!("Razer frame write failed: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::tests_support::{MockHidLog, MockHidTransport};
    use std::sync::{Arc, Mutex};

    #[test]
    fn razer_driver_sends_volatile_mode_and_frame_feature_reports() {
        let log = Arc::new(Mutex::new(MockHidLog::default()));
        let transport = Box::new(MockHidTransport {
            log: Arc::clone(&log),
            read_reply: None,
            input_report_reply: None,
        });
        let mut dev = RazerUsbDevice::from_transport(
            RAZER_VID,
            0x0099,
            "Razer Basilisk V3".to_owned(),
            13,
            0x3F,
            transport,
            false,
        );

        dev.apply(&[Rgb::new(255, 0, 128), Rgb::new(0, 255, 64)])
            .unwrap();

        let features = &log.lock().unwrap().features;
        assert_eq!(features.len(), 2);
        assert_eq!(features[0][2], 0x3F);
        assert_eq!(features[0][7], 0x0F);
        assert_eq!(features[0][8], 0x02);
        assert_eq!(features[0][9], 0x00); // volatile varstore
        assert_eq!(features[1][8], 0x03);
        assert_eq!(features[1][12], 1);
        let expected_crc = features[1][3..89].iter().fold(0u8, |acc, &b| acc ^ b);
        assert_eq!(features[1][89], expected_crc);
    }
}
