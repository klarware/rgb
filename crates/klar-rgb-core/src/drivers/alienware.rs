use std::thread;
use std::time::Duration;

use crate::device::{DeviceInfo, DeviceKind, RgbOutput};
use crate::error::CoreError;
use crate::led::Rgb;
use crate::transport::{HidDeviceMeta, HidTransport, enumerate_hid, open_hid};

use super::HidDriver;

/// Known Alienware / Dell Monitor AlienFX USB HID Product IDs (Vendor ID `0x187C`).
pub const ALIENWARE_VID: u16 = 0x187C;
const ALIENWARE_MONITOR_PIDS: &[u16] = &[
    0x1015, // AW2725QF
    0x100E, // AW3423DWF
    0x1013, // AW3225QF
    0x0550, 0x0551, 0x1001, 0x1002, 0x1008, 0x1010,
];

const ALIENFX_V9_REPORT_LEN: usize = 193;
const ALIENFX_V6_REPORT_LEN: usize = 65;
const ALIENFX_V4_REPORT_LEN: usize = 34;

const ALIENFX_V9_OEM_KEY_AW2725QF: &[u8] = &[
    0x1D, 0xC6, 0x32, 0x5A, 0x3F, 0xD1, 0x85, 0xCD, 0x57, 0x1A, 0xED, 0xB8, 0x62,
];

const ALIENFX_V9_OEM_KEY_AW3423DWF: &[u8] = &[
    0xF5, 0x3F, 0xC1, 0x39, 0x44, 0x3A, 0x31, 0x79, 0x0D, 0xB1, 0x82, 0x76,
];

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

pub struct AlienwareMonitorDriver;

impl HidDriver for AlienwareMonitorDriver {
    fn kind(&self) -> DeviceKind {
        DeviceKind::AlienwareMonitor
    }

    fn detect(&self, dev: &HidDeviceMeta) -> Option<DeviceInfo> {
        if dev.vid != ALIENWARE_VID || !ALIENWARE_MONITOR_PIDS.contains(&dev.pid) {
            return None;
        }
        let product = alienware_monitor_name(dev.pid, dev.product.as_deref());
        Some(DeviceInfo {
            id: format!("alienware:{:04x}:{:04x}", dev.vid, dev.pid),
            name: format!("{product} ({:04X}:{:04X})", dev.vid, dev.pid),
            kind: DeviceKind::AlienwareMonitor,
            vid: dev.vid,
            pid: dev.pid,
            default_led_count: 3,
            is_dry_run: false,
        })
    }

    fn open(&self, info: &DeviceInfo) -> Result<Box<dyn RgbOutput>, CoreError> {
        Ok(Box::new(AlienwareMonitorDevice::open(info.vid, info.pid)?))
    }
}

/// Build an AlienFX v9 193-byte direct-color packet for Alienware monitors (`0xFFDA/0x00DA`).
fn build_alienfx_v9_color_packet(
    led_id: u8,
    color: Rgb,
    brightness: u8,
) -> [u8; ALIENFX_V9_REPORT_LEN] {
    let mut pkt = [0u8; ALIENFX_V9_REPORT_LEN];
    pkt[0] = 0x00;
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

fn build_alienfx_v6_color_packet(zone_mask: u8, color: Rgb) -> [u8; ALIENFX_V6_REPORT_LEN] {
    let mut pkt = [0xFFu8; ALIENFX_V6_REPORT_LEN];
    pkt[0] = 0x00;
    pkt[1] = 0x92;
    pkt[2] = 0x37;
    pkt[3] = 0x0A;
    pkt[4] = 0x00;
    pkt[5] = 0x51;
    pkt[6] = 0x87;
    pkt[7] = 0xD0;
    pkt[8] = 0x04;
    pkt[9] = zone_mask;
    pkt[10] = color.r;
    pkt[11] = color.g;
    pkt[12] = color.b;
    pkt[13] = 0x64;
    pkt[14] = color.r ^ color.g ^ color.b ^ zone_mask ^ 0x08;
    pkt
}

fn build_alienfx_v4_color_packet(zone_id: u8, color: Rgb) -> [u8; ALIENFX_V4_REPORT_LEN] {
    let mut pkt = [0u8; ALIENFX_V4_REPORT_LEN];
    pkt[0] = 0x00;
    pkt[1] = 0x03;
    pkt[2] = 0x27;
    pkt[3] = color.r;
    pkt[4] = color.g;
    pkt[5] = color.b;
    pkt[6] = 0x00;
    pkt[7] = 1;
    pkt[8] = zone_id;
    pkt
}

fn build_alienfx_v4_control_packet(ctrl: u8) -> [u8; ALIENFX_V4_REPORT_LEN] {
    let mut pkt = [0u8; ALIENFX_V4_REPORT_LEN];
    pkt[0] = 0x00;
    pkt[1] = 0x03;
    pkt[2] = 0x21;
    pkt[3] = 0x00;
    pkt[4] = ctrl;
    pkt
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AlienFxProto {
    Unknown,
    V9,
    V6,
    V4,
}

pub struct AlienwareMonitorDevice {
    info: DeviceInfo,
    transport: Box<dyn HidTransport>,
    proto: AlienFxProto,
    last_v9_zones: [Option<Rgb>; 3],
    v9_pace: Duration,
}

impl AlienwareMonitorDevice {
    pub fn open(vid: u16, pid: u16) -> Result<Self, CoreError> {
        let devices = enumerate_hid();
        let target = devices
            .iter()
            .find(|d| d.vid == vid && d.pid == pid && d.usage_page == 0xFFDA)
            .or_else(|| devices.iter().find(|d| d.vid == vid && d.pid == pid))
            .ok_or_else(|| CoreError::DeviceNotFound(format!("{vid:04X}:{pid:04X}")))?;
        let product = alienware_monitor_name(pid, target.product.as_deref()).to_owned();
        let mut transport = open_hid(&target.path)?;
        let mut desc = [0u8; 256];
        let desc_info = match transport.report_descriptor(&mut desc) {
            Ok(n) if n > 0 => {
                let hex: Vec<String> = desc[..n.min(64)]
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect();
                format!("desc({n}B)={}", hex.join(" "))
            }
            Ok(_) => "desc(0B)".to_owned(),
            Err(e) => format!("desc_err={e}"),
        };
        crate::diag::info(&format!(
            "opened {product} ({vid:04X}:{pid:04X}, iface={}, usage_page=0x{:04X}, usage=0x{:04X}, {desc_info})",
            target.interface, target.usage_page, target.usage,
        ));
        Ok(Self::from_transport(
            vid,
            pid,
            product,
            transport,
            Duration::from_millis(50),
        ))
    }

    pub fn from_transport(
        vid: u16,
        pid: u16,
        product: String,
        transport: Box<dyn HidTransport>,
        v9_pace: Duration,
    ) -> Self {
        Self {
            info: DeviceInfo {
                id: format!("alienware:{vid:04x}:{pid:04x}"),
                name: format!("{product} ({vid:04X}:{pid:04X})"),
                kind: DeviceKind::AlienwareMonitor,
                vid,
                pid,
                default_led_count: 3,
                is_dry_run: false,
            },
            transport,
            proto: AlienFxProto::Unknown,
            last_v9_zones: [None; 3],
            v9_pace,
        }
    }

    fn send_output(&mut self, step: &str, pkt: &[u8]) -> Result<(), CoreError> {
        let write_err = match self.transport.write(pkt) {
            Ok(_) => return Ok(()),
            Err(e) => e.to_string(),
        };
        self.transport.set_output_report(pkt).map_err(|e| {
            CoreError::Hid(format!(
                "[{step}] {e}; hid_write({}B)={write_err}",
                pkt.len(),
            ))
        })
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

    fn perform_v9_login(&mut self, oem_key: &[u8]) -> Result<(), CoreError> {
        let mut init_pkt = [0u8; ALIENFX_V9_REPORT_LEN];
        init_pkt[0] = 0x00;
        init_pkt[1] = 0x40;
        init_pkt[2] = 0xE1;
        init_pkt[3] = 0x01;
        self.send_output("v9_init", &init_pkt)?;

        let mut resp = [0u8; ALIENFX_V9_REPORT_LEN];
        resp[0] = 0x00;
        let n = self
            .transport
            .get_input_report(&mut resp)
            .map_err(|e| CoreError::Hid(format!("[v9_challenge] {e}")))?;
        if n < 17 {
            return Err(CoreError::Hid(format!(
                "[v9_challenge] short read ({n} bytes, expected >= 17)"
            )));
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
            if !self.v9_pace.is_zero() {
                thread::sleep(self.v9_pace);
            }
        } else {
            for (i, (zone_id, px)) in zone_ids.into_iter().zip(target).enumerate() {
                if self.last_v9_zones[i] == Some(px) {
                    continue;
                }
                self.perform_v9_login(oem_key)?;
                let pkt = build_alienfx_v9_color_packet(zone_id, px, brightness);
                self.send_output("v9_color_zone", &pkt)?;
                self.last_v9_zones[i] = Some(px);
                if !self.v9_pace.is_zero() {
                    thread::sleep(self.v9_pace);
                }
            }
        }
        Ok(())
    }

    fn apply_v6(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
        for (zone, px) in leds.iter().take(4).enumerate() {
            let mask = 1u8 << zone;
            let pkt = build_alienfx_v6_color_packet(mask, *px);
            self.send_output("v6_color", &pkt)?;
        }
        Ok(())
    }

    fn apply_v4(&mut self, leds: &[Rgb]) -> Result<(), CoreError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::tests_support::{MockHidLog, MockHidTransport};
    use std::sync::{Arc, Mutex};

    #[test]
    fn alienware_aw2725qf_driver_performs_v9_login_and_skips_unchanged_zones() {
        let log = Arc::new(Mutex::new(MockHidLog::default()));
        let mut challenge = vec![0u8; ALIENFX_V9_REPORT_LEN];
        challenge[1..17].copy_from_slice(&[
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60,
            0x02, 0x00,
        ]);
        let expected_key = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW2725QF, &challenge[1..17]);

        let transport = Box::new(MockHidTransport {
            log: Arc::clone(&log),
            read_reply: None,
            input_report_reply: Some(challenge),
        });
        let mut dev = AlienwareMonitorDevice::from_transport(
            ALIENWARE_VID,
            0x1015,
            "Alienware AW2725QF".to_owned(),
            transport,
            Duration::ZERO,
        );

        let red = Rgb::new(255, 0, 0);
        dev.apply(&[red, red, red]).unwrap();
        {
            let writes = &log.lock().unwrap().writes;
            assert_eq!(writes.len(), 3);
            assert_eq!(&writes[0][0..4], &[0x00, 0x40, 0xE1, 0x01]);
            assert_eq!(&writes[1][0..4], &[0x00, 0x40, 0xE1, 0x02]);
            assert_eq!(&writes[1][65..73], &expected_key);
            assert_eq!(writes[2][69], 0x07);
            assert_eq!(writes[2][73], 0xFF);
        }

        // Identical frame -> 0 additional writes
        dev.apply(&[red, red, red]).unwrap();
        assert_eq!(log.lock().unwrap().writes.len(), 3);

        // Change only zone 1 (Number = 0x01) -> 1 login + 1 color packet
        let blue = Rgb::new(0, 0, 255);
        dev.apply(&[red, blue, red]).unwrap();
        let writes = &log.lock().unwrap().writes;
        assert_eq!(writes.len(), 6);
        assert_eq!(writes[5][69], 0x01);
        assert_eq!(&writes[5][70..73], &[0, 0, 255]);
    }

    #[test]
    fn alienfx_v9_key_generation_handles_odd_even_parity_and_short_response() {
        let odd_resp: [u8; 16] = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60,
            0x02, 0x00,
        ];
        let k_aw27_odd = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW2725QF, &odd_resp);
        let k_aw34_odd = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW3423DWF, &odd_resp);
        assert_ne!(k_aw27_odd, k_aw34_odd);
        assert_ne!(k_aw27_odd, [0u8; 8]);

        let mut even_resp = odd_resp;
        even_resp[0] = 0x03;
        let k_aw27_even = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW2725QF, &even_resp);
        assert_ne!(k_aw27_odd, k_aw27_even);

        let short_key = generate_alienfx_v9_key(ALIENFX_V9_OEM_KEY_AW2725QF, &[0xAA; 4]);
        assert_ne!(short_key, [0u8; 8]);
    }
}
