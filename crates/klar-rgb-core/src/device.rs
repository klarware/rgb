use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crate::drivers::DRIVERS;
use crate::error::CoreError;
use crate::led::Rgb;
use crate::transport::enumerate_hid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    DryRun,
    AsusAura,
    RazerChroma,
    AlienwareMonitor,
}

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

/// Output sink for rendered LED frames.
pub trait RgbOutput: Send {
    fn info(&self) -> &DeviceInfo;
    fn apply(&mut self, leds: &[Rgb]) -> Result<(), CoreError>;
}

/// Safe dry-run device that never touches hardware.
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

/// List all detected supported user-space USB HID RGB controllers via the driver registry.
pub fn list_hid_devices() -> Vec<DeviceInfo> {
    let mut found = Vec::new();
    let mut seen = Vec::new();
    for dev in enumerate_hid() {
        if seen.contains(&(dev.vid, dev.pid)) {
            continue;
        }
        if let Some(info) = DRIVERS.iter().find_map(|drv| drv.detect(&dev)) {
            seen.push((dev.vid, dev.pid));
            found.push(info);
        }
    }
    found
}

/// Open a detected device by `DeviceInfo` via the registered `HidDriver` table.
pub fn open_device(info: &DeviceInfo) -> Result<Box<dyn RgbOutput>, CoreError> {
    if info.kind == DeviceKind::DryRun {
        return Ok(Box::new(DryRunDevice::new(info.default_led_count)));
    }
    let driver = DRIVERS
        .iter()
        .find(|drv| drv.kind() == info.kind)
        .ok_or_else(|| CoreError::DeviceNotFound(info.name.clone()))?;
    driver.open(info)
}

// ---------------------------------------------------------------------------
// Non-blocking background RGB worker (latest-frame coalescing)
// ---------------------------------------------------------------------------

struct WorkerState {
    pending_frame: Option<Vec<Rgb>>,
    last_error: Option<String>,
    shutdown: bool,
}

struct WorkerShared {
    state: Mutex<WorkerState>,
    cvar: Condvar,
}

/// Non-blocking background thread that owns an `RgbOutput` and always sends only
/// the latest queued frame (dropping stale intermediate frames so the GUI never stutters).
pub struct AsyncRgbWorker {
    info: DeviceInfo,
    shared: Arc<WorkerShared>,
    handle: Option<JoinHandle<()>>,
}

impl AsyncRgbWorker {
    pub fn spawn(mut output: Box<dyn RgbOutput>) -> Self {
        let info = output.info().clone();
        let shared = Arc::new(WorkerShared {
            state: Mutex::new(WorkerState {
                pending_frame: None,
                last_error: None,
                shutdown: false,
            }),
            cvar: Condvar::new(),
        });
        let bg = Arc::clone(&shared);
        let handle = thread::spawn(move || {
            loop {
                let frame = {
                    let Ok(mut guard) = bg.state.lock() else {
                        break;
                    };
                    while guard.pending_frame.is_none() && !guard.shutdown {
                        let Ok(g) = bg.cvar.wait(guard) else {
                            return;
                        };
                        guard = g;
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
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn async_rgb_worker_delivers_frames_and_surfaces_errors() {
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
            thread::sleep(Duration::from_millis(5));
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
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            worker
                .last_error()
                .unwrap_or_default()
                .contains("simulated disconnect")
        );
    }
}
