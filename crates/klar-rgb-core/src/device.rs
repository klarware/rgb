use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::drivers::DRIVERS;
use crate::error::CoreError;
use crate::led::{LedStrip, Rgb};
use crate::script::ScriptRunner;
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

/// Snapshot of a worker's latest rendered preview and status (single lock acquisition).
#[derive(Debug, Clone)]
pub struct WorkerSnapshot {
    pub preview: Vec<Rgb>,
    pub last_interval: Option<Duration>,
    pub script_error: Option<String>,
    pub hid_error: Option<String>,
}

struct WorkerState {
    pending_frame: Option<Vec<Rgb>>,
    script: Option<Arc<ScriptRunner>>,
    playing: bool,
    led_count: usize,
    script_version: u64,
    preview: Vec<Rgb>,
    last_interval: Option<Duration>,
    script_error: Option<String>,
    last_error: Option<String>,
    shutdown: bool,
}

struct WorkerShared {
    state: Mutex<WorkerState>,
    cvar: Condvar,
}

/// Non-blocking background thread that owns an `RgbOutput` (and optionally evaluates
/// a `ScriptRunner` against a shared monotonic `Instant` clock), keeping script
/// evaluation and USB HID I/O completely off the GUI thread.
pub struct AsyncRgbWorker {
    info: DeviceInfo,
    shared: Arc<WorkerShared>,
    handle: Option<JoinHandle<()>>,
}

impl AsyncRgbWorker {
    pub fn spawn(output: Box<dyn RgbOutput>) -> Self {
        let count = output.info().default_led_count.clamp(1, 120);
        Self::spawn_with_clock(output, Instant::now(), count)
    }

    pub fn spawn_with_clock(
        mut output: Box<dyn RgbOutput>,
        start_time: Instant,
        initial_led_count: usize,
    ) -> Self {
        let info = output.info().clone();
        let count = initial_led_count.clamp(1, 120);
        let shared = Arc::new(WorkerShared {
            state: Mutex::new(WorkerState {
                pending_frame: None,
                script: None,
                playing: false,
                led_count: count,
                script_version: 0,
                preview: vec![Rgb::BLACK; count],
                last_interval: None,
                script_error: None,
                last_error: None,
                shutdown: false,
            }),
            cvar: Condvar::new(),
        });
        let bg = Arc::clone(&shared);
        let handle = thread::spawn(move || {
            let strip = LedStrip::new(count);
            let mut seen_version = 0u64;
            let mut next_wake: Option<Instant> = None;

            loop {
                enum Work {
                    ManualFrame(Vec<Rgb>),
                    RunScript(Arc<ScriptRunner>, usize),
                    Exit,
                }

                let work = {
                    let Ok(mut guard) = bg.state.lock() else {
                        break;
                    };
                    loop {
                        if let Some(frame) = guard.pending_frame.take() {
                            break Work::ManualFrame(frame);
                        }
                        if guard.shutdown {
                            break Work::Exit;
                        }
                        if guard.playing
                            && let Some(ref runner) = guard.script
                        {
                            let version_changed = guard.script_version != seen_version;
                            let due = next_wake.is_some_and(|w| Instant::now() >= w);
                            if version_changed || due {
                                seen_version = guard.script_version;
                                break Work::RunScript(Arc::clone(runner), guard.led_count);
                            }
                            if let Some(deadline) = next_wake {
                                let wait_for = deadline.saturating_duration_since(Instant::now());
                                let Ok((g, _)) = bg.cvar.wait_timeout(guard, wait_for) else {
                                    return;
                                };
                                guard = g;
                                continue;
                            }
                        } else {
                            // Paused or no script: reset next_wake so resuming ticks immediately
                            next_wake = None;
                        }
                        let Ok(g) = bg.cvar.wait(guard) else {
                            return;
                        };
                        guard = g;
                    }
                };

                match work {
                    Work::Exit => break,
                    Work::ManualFrame(leds) => {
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
                    Work::RunScript(runner, led_count) => {
                        if strip.len() != led_count {
                            strip.resize(led_count);
                        }
                        let t = start_time.elapsed().as_secs_f64();
                        match runner.tick(t, &strip) {
                            Ok(next_delay) => {
                                let leds = strip.snapshot();
                                if let Ok(mut guard) = bg.state.lock() {
                                    guard.preview = leds.clone();
                                    guard.last_interval = next_delay;
                                    guard.script_error = None;
                                }
                                let res = output.apply(&leds);
                                let new_err = res.err().map(|e| e.to_string());
                                if let Ok(mut guard) = bg.state.lock() {
                                    if let Some(ref e) = new_err
                                        && guard.last_error.as_deref() != Some(e.as_str())
                                    {
                                        crate::diag::error(&format!(
                                            "[{}] {e}",
                                            output.info().name
                                        ));
                                    }
                                    guard.last_error = new_err;
                                }
                                next_wake = next_delay.map(|d| Instant::now() + d);
                            }
                            Err(e) => {
                                if let Ok(mut guard) = bg.state.lock() {
                                    guard.script_error = Some(e.to_string());
                                    guard.last_interval = None;
                                }
                                next_wake = None;
                            }
                        }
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

    /// Queue a manual frame for the background thread (used by CLI headless mode).
    pub fn send(&self, leds: Vec<Rgb>) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.pending_frame = Some(leds);
            self.shared.cvar.notify_one();
        }
    }

    /// Assign a compiled script to run on this worker's background thread.
    pub fn set_script(&self, runner: Arc<ScriptRunner>) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.script = Some(runner);
            guard.script_error = None;
            guard.script_version = guard.script_version.wrapping_add(1);
            self.shared.cvar.notify_one();
        }
    }

    /// Start or pause script execution on this worker's background thread.
    pub fn set_playing(&self, playing: bool) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.playing = playing;
            guard.script_version = guard.script_version.wrapping_add(1);
            self.shared.cvar.notify_one();
        }
    }

    /// Update LED strip length and trigger an immediate re-render.
    pub fn set_led_count(&self, count: usize) {
        let clamped = count.clamp(1, 120);
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.led_count = clamped;
            guard.preview.resize(clamped, Rgb::BLACK);
            guard.script_version = guard.script_version.wrapping_add(1);
            self.shared.cvar.notify_one();
        }
    }

    /// Read the latest preview and status without stalling the worker thread.
    pub fn snapshot(&self) -> WorkerSnapshot {
        self.shared
            .state
            .lock()
            .map(|g| WorkerSnapshot {
                preview: g.preview.clone(),
                last_interval: g.last_interval,
                script_error: g.script_error.clone(),
                hid_error: g.last_error.clone(),
            })
            .unwrap_or_else(|_| WorkerSnapshot {
                preview: Vec::new(),
                last_interval: None,
                script_error: None,
                hid_error: None,
            })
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
