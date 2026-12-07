use crate::device::{DeviceInfo, DeviceKind, RgbOutput};
use crate::error::CoreError;
use crate::led::Rgb;
use crate::transport::{HidDeviceMeta, HidTransport, enumerate_hid, open_hid};

use super::HidDriver;

/// Known ASUS AURA USB HID Product IDs (Vendor ID `0x0B05`).
/// All use the 65-byte `0xEC` HID Direct-Mode protocol (volatile, no EEPROM writes).
pub const ASUS_VID: u16 = 0x0B05;
const ASUS_AURA_USB_PIDS: &[u16] = &[
    0x1867, 0x1872, 0x18A3, 0x18A5, 0x18F3, 0x1939, 0x19AF, 0x1A52, 0x1AA6, 0x1B11,
];

const AURA_REPORT_ID: u8 = 0xEC;
const AURA_CMD_CONFIG: u8 = 0xB0;
const AURA_CMD_DIRECT_MODE: u8 = 0x35;
const AURA_CMD_DIRECT_SET: u8 = 0x40;
const AURA_PACKET_LEN: usize = 65;
const AURA_MAX_LEDS_PER_PACKET: usize = 20;

pub struct AsusAuraDriver;

impl HidDriver for AsusAuraDriver {
    fn kind(&self) -> DeviceKind {
        DeviceKind::AsusAura
    }

    fn detect(&self, dev: &HidDeviceMeta) -> Option<DeviceInfo> {
        if dev.vid != ASUS_VID || !ASUS_AURA_USB_PIDS.contains(&dev.pid) {
            return None;
        }
        // Windows exposes usage_page 0xFF72 (or interface 2); Linux hidraw leaves usage_page=0
        let is_aura_iface = dev.usage_page == 0xFF72
            || dev.interface == 2
            || dev.interface < 0
            || dev.usage_page == 0;
        if !is_aura_iface {
            return None;
        }
        let product = dev.product.as_deref().unwrap_or("ASUS AURA LED Controller");
        Some(DeviceInfo {
            id: format!("asus:{:04x}:{:04x}", dev.vid, dev.pid),
            name: format!("{product} ({:04X}:{:04X})", dev.vid, dev.pid),
            kind: DeviceKind::AsusAura,
            vid: dev.vid,
            pid: dev.pid,
            default_led_count: 30,
            is_dry_run: false,
        })
    }

    fn open(&self, info: &DeviceInfo) -> Result<Box<dyn RgbOutput>, CoreError> {
        Ok(Box::new(AsusAuraUsbDevice::open(info.vid, info.pid)?))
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

pub struct AsusAuraUsbDevice {
    info: DeviceInfo,
    transport: Box<dyn HidTransport>,
    channel_count: u8,
    direct_mode_initialized: bool,
}

impl AsusAuraUsbDevice {
    pub fn open(vid: u16, pid: u16) -> Result<Self, CoreError> {
        let devices = enumerate_hid();
        let target = devices
            .iter()
            .find(|d| d.vid == vid && d.pid == pid && (d.usage_page == 0xFF72 || d.interface == 2))
            .or_else(|| devices.iter().find(|d| d.vid == vid && d.pid == pid))
            .ok_or_else(|| CoreError::DeviceNotFound(format!("{vid:04X}:{pid:04X}")))?;

        let product = target
            .product
            .as_deref()
            .unwrap_or("ASUS AURA LED Controller")
            .to_owned();
        let transport = open_hid(&target.path)?;
        Ok(Self::from_transport(vid, pid, product, transport))
    }

    pub fn from_transport(
        vid: u16,
        pid: u16,
        product: String,
        mut transport: Box<dyn HidTransport>,
    ) -> Self {
        let channel_count = query_aura_channel_count(transport.as_mut())
            .unwrap_or(3)
            .clamp(1, 4);
        crate::diag::info(&format!(
            "opened ASUS Aura USB {vid:04X}:{pid:04X} ({channel_count} addressable channel(s))"
        ));
        Self {
            info: DeviceInfo {
                id: format!("asus:{vid:04x}:{pid:04x}"),
                name: format!("{product} ({vid:04X}:{pid:04X})"),
                kind: DeviceKind::AsusAura,
                vid,
                pid,
                default_led_count: 30,
                is_dry_run: false,
            },
            transport,
            channel_count,
            direct_mode_initialized: false,
        }
    }

    fn init_direct_mode(&mut self) -> Result<(), CoreError> {
        for ch in 0..self.channel_count {
            let pkt = build_direct_mode_packet(ch);
            self.transport
                .write(&pkt)
                .map_err(|e| CoreError::Hid(format!("direct mode init failed (ch {ch}): {e}")))?;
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
                let pkt =
                    build_direct_rgb_packet(ch, offset, &capped[offset..offset + count], is_last);
                self.transport
                    .write(&pkt)
                    .map_err(|e| CoreError::Hid(format!("HID write failed (ch {ch}): {e}")))?;
                offset += count;
            }
        }
        Ok(())
    }
}

fn query_aura_channel_count(transport: &mut dyn HidTransport) -> Option<u8> {
    let mut req = [0u8; AURA_PACKET_LEN];
    req[0] = AURA_REPORT_ID;
    req[1] = AURA_CMD_CONFIG;
    transport.write(&req).ok()?;
    let mut resp = [0u8; AURA_PACKET_LEN];
    let n = transport.read_timeout(&mut resp, 150).ok()?;
    if n >= 10 && resp[0] == AURA_REPORT_ID && resp[1] == 0x30 {
        let ch = resp[6];
        if (1..=4).contains(&ch) {
            return Some(ch);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::tests_support::{MockHidLog, MockHidTransport};
    use std::sync::{Arc, Mutex};

    #[test]
    fn aura_driver_queries_channels_and_chunks_direct_rgb() {
        let log = Arc::new(Mutex::new(MockHidLog::default()));
        let mut config_resp = vec![0u8; AURA_PACKET_LEN];
        config_resp[0] = AURA_REPORT_ID;
        config_resp[1] = 0x30;
        config_resp[6] = 2; // 2 addressable channels

        let transport = Box::new(MockHidTransport {
            log: Arc::clone(&log),
            read_reply: Some(config_resp),
            input_report_reply: None,
        });
        let mut dev =
            AsusAuraUsbDevice::from_transport(ASUS_VID, 0x19AF, "ASUS Aura".to_owned(), transport);

        let leds = vec![Rgb::new(10, 20, 30); 25];
        dev.apply(&leds).unwrap();

        let writes = &log.lock().unwrap().writes;
        assert_eq!(writes.len(), 1 + 2 + 4);
        assert_eq!(writes[0][1], AURA_CMD_CONFIG);
        assert_eq!(writes[1][1], AURA_CMD_DIRECT_MODE);
        assert_eq!(writes[2][1], AURA_CMD_DIRECT_MODE);
        assert_eq!(writes[3][2], 0x00);
        assert_eq!(writes[3][4], 20);
        assert_eq!(writes[4][2], 0x80);
        assert_eq!(writes[4][3], 20);
        assert_eq!(writes[4][4], 5);
    }
}
