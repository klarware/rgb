//! Modular RGB hardware driver registry.
//!
//! Adding support for a new vendor/protocol only requires implementing `HidDriver`
//! in a new submodule and registering a static instance in `DRIVERS`.

pub mod alienware;
pub mod asus_aura;
pub mod razer;

use crate::device::{DeviceInfo, DeviceKind, RgbOutput};
use crate::error::CoreError;
use crate::transport::HidDeviceMeta;

pub use alienware::{ALIENWARE_VID, AlienwareMonitorDevice, AlienwareMonitorDriver};
pub use asus_aura::{ASUS_VID, AsusAuraDriver, AsusAuraUsbDevice};
pub use razer::{RAZER_VID, RazerChromaDriver, RazerUsbDevice};

/// Vendor/protocol driver abstraction for user-space USB HID RGB devices.
pub trait HidDriver: Sync {
    /// Device kind owned by this driver.
    fn kind(&self) -> DeviceKind;
    /// Inspect an enumerated HID interface and return `Some(DeviceInfo)` if this driver owns it.
    fn detect(&self, dev: &HidDeviceMeta) -> Option<DeviceInfo>;
    /// Open and initialize the device for volatile direct RGB output.
    fn open(&self, info: &DeviceInfo) -> Result<Box<dyn RgbOutput>, CoreError>;
}

static ASUS_AURA: AsusAuraDriver = AsusAuraDriver;
static RAZER_CHROMA: RazerChromaDriver = RazerChromaDriver;
static ALIENWARE_MONITOR: AlienwareMonitorDriver = AlienwareMonitorDriver;

/// All registered user-space USB HID RGB drivers.
pub const DRIVERS: &[&dyn HidDriver] = &[&ASUS_AURA, &RAZER_CHROMA, &ALIENWARE_MONITOR];

#[cfg(test)]
pub(crate) mod tests_support {
    use crate::error::CoreError;
    use crate::transport::HidTransport;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct MockHidLog {
        pub writes: Vec<Vec<u8>>,
        pub features: Vec<Vec<u8>>,
    }

    pub struct MockHidTransport {
        pub log: Arc<Mutex<MockHidLog>>,
        pub read_reply: Option<Vec<u8>>,
        pub input_report_reply: Option<Vec<u8>>,
    }

    impl HidTransport for MockHidTransport {
        fn write(&mut self, data: &[u8]) -> Result<usize, CoreError> {
            self.log.lock().unwrap().writes.push(data.to_vec());
            Ok(data.len())
        }

        fn read_timeout(&mut self, buf: &mut [u8], _timeout_ms: i32) -> Result<usize, CoreError> {
            if let Some(ref reply) = self.read_reply {
                let n = reply.len().min(buf.len());
                buf[..n].copy_from_slice(&reply[..n]);
                Ok(n)
            } else {
                Ok(0)
            }
        }

        fn send_feature_report(&mut self, data: &[u8]) -> Result<(), CoreError> {
            self.log.lock().unwrap().features.push(data.to_vec());
            Ok(())
        }

        fn get_input_report(&mut self, buf: &mut [u8]) -> Result<usize, CoreError> {
            if let Some(ref reply) = self.input_report_reply {
                let n = reply.len().min(buf.len());
                buf[..n].copy_from_slice(&reply[..n]);
                Ok(n)
            } else {
                Err(CoreError::Hid("no mock input report".to_owned()))
            }
        }

        fn set_output_report(&mut self, data: &[u8]) -> Result<(), CoreError> {
            self.log.lock().unwrap().writes.push(data.to_vec());
            Ok(())
        }

        fn report_descriptor(&mut self, _buf: &mut [u8]) -> Result<usize, CoreError> {
            Ok(0)
        }
    }
}
