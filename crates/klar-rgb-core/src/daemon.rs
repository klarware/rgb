//! Headless RGB daemon — the sole owner of USB HID hardware, background script
//! workers, `state.json`, hot-reload, and time-based profile schedules.
//!
//! Serves local JSON-lines RPC over `127.0.0.1:<ephemeral>` so the `wgpu` GUI
//! client can connect/disconnect on demand without ever touching USB hardware
//! or flickering any LEDs.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use crate::device::{
    AsyncRgbWorker, DeviceInfo, DeviceKind, DryRunDevice, list_hid_devices, open_device,
};
use crate::error::CoreError;
use crate::rpc::{DaemonSnapshot, DeviceSlotView, RpcRequest, RpcResponse, default_addr_path};
use crate::schedule::{ProfileScheduler, local_time_hm};
use crate::script::{ScriptRunner, ensure_scripts_dir, list_scripts};
use crate::state::{
    AppState, DeviceState, default_state_path, encode_script_path, resolve_script_path,
};

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub scripts_dir: PathBuf,
    pub dry_run: bool,
    pub led_count: usize,
}

struct ManagedSlot {
    info: DeviceInfo,
    worker: Option<AsyncRgbWorker>,
    script_path: Option<PathBuf>,
    script_mtime: Option<SystemTime>,
    runner: Option<Arc<ScriptRunner>>,
    script_error: Option<String>,
    led_count: usize,
    playing: bool,
}

impl ManagedSlot {
    fn new(
        info: DeviceInfo,
        led_count: usize,
        auto_connect: bool,
        start_time: Instant,
    ) -> (Self, Option<String>) {
        let count = led_count.clamp(1, 120);
        let (worker, playing, err_msg) = if auto_connect {
            if info.is_dry_run {
                let w = AsyncRgbWorker::spawn_with_clock(
                    Box::new(DryRunDevice::new(count)),
                    start_time,
                    count,
                );
                w.set_playing(true);
                (Some(w), true, None)
            } else {
                match open_device(&info) {
                    Ok(dev) => {
                        let w = AsyncRgbWorker::spawn_with_clock(dev, start_time, count);
                        w.set_playing(true);
                        (Some(w), true, None)
                    }
                    Err(e) => (None, false, Some(format!("{}: {e}", info.name))),
                }
            }
        } else {
            (None, false, None)
        };

        (
            Self {
                info,
                worker,
                script_path: None,
                script_mtime: None,
                runner: None,
                script_error: None,
                led_count: count,
                playing,
            },
            err_msg,
        )
    }

    fn ensure_connected(&mut self, start_time: Instant) -> Result<(), String> {
        if self.worker.is_some() {
            return Ok(());
        }
        let w = if self.info.is_dry_run {
            AsyncRgbWorker::spawn_with_clock(
                Box::new(DryRunDevice::new(self.led_count)),
                start_time,
                self.led_count,
            )
        } else {
            let dev = open_device(&self.info).map_err(|e| format!("Open failed: {e}"))?;
            AsyncRgbWorker::spawn_with_clock(dev, start_time, self.led_count)
        };
        if let Some(ref runner) = self.runner {
            w.set_script(Arc::clone(runner));
        }
        w.set_playing(self.playing);
        self.worker = Some(w);
        Ok(())
    }

    fn has_hid_error(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|w| w.snapshot().hid_error.is_some())
    }

    /// Re-open a disconnected USB HID device (e.g. after monitor sleep / wake).
    /// Drops the stale handle so it stops spamming errors while asleep, and restores
    /// the running script once the device comes back online.
    fn try_reconnect(&mut self, start_time: Instant) -> bool {
        if self.info.is_dry_run || !self.playing {
            return false;
        }
        self.worker = None;
        if self.ensure_connected(start_time).is_ok() {
            crate::diag::info(&format!(
                "reconnected {} after HID disconnect",
                self.info.name
            ));
            true
        } else {
            false
        }
    }

    fn assign_script(&mut self, path: PathBuf, src: &str) {
        self.script_mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
        self.script_path = Some(path);
        self.compile_source(src);
    }

    fn compile_source(&mut self, src: &str) {
        match ScriptRunner::compile(src) {
            Ok(runner) => {
                let arc = Arc::new(runner);
                if let Some(ref w) = self.worker {
                    w.set_script(Arc::clone(&arc));
                }
                self.runner = Some(arc);
                self.script_error = None;
            }
            Err(e) => {
                self.script_error = Some(e.to_string());
            }
        }
    }

    fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        if let Some(ref w) = self.worker {
            w.set_playing(playing);
        }
    }

    fn set_led_count(&mut self, count: usize) {
        let clamped = count.clamp(1, 120);
        self.led_count = clamped;
        if let Some(ref w) = self.worker {
            w.set_led_count(clamped);
        }
    }

    fn to_view(&self) -> DeviceSlotView {
        let (preview, last_interval_ms, worker_script_err, hid_error) = match self.worker {
            Some(ref w) => {
                let snap = w.snapshot();
                let preview = snap
                    .preview
                    .into_iter()
                    .map(|p| [p.r, p.g, p.b])
                    .collect::<Vec<_>>();
                let ms = snap.last_interval.map(|d| d.as_millis() as u64);
                (preview, ms, snap.script_error, snap.hid_error)
            }
            None => (vec![[0, 0, 0]; self.led_count], None, None, None),
        };
        DeviceSlotView {
            id: self.info.id.clone(),
            name: self.info.name.clone(),
            is_dry_run: self.info.is_dry_run,
            script_path: self.script_path.clone(),
            led_count: self.led_count,
            playing: self.playing,
            last_interval_ms,
            script_error: self.script_error.clone().or(worker_script_err),
            hid_error,
            preview,
        }
    }

    fn script_label(&self) -> String {
        self.script_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "none".to_owned())
    }
}

pub struct RgbDaemonCore {
    scripts_dir: PathBuf,
    state_path: PathBuf,
    persisted: AppState,
    slots: Vec<ManagedSlot>,
    selected_device_id: Option<String>,
    start_time: Instant,
    dry_run_only: bool,
    status_msg: String,
    scheduler: ProfileScheduler,
    last_reconnect_attempt: Option<Instant>,
    display_asleep: bool,
    reconnect_after: Option<Instant>,
}

impl RgbDaemonCore {
    pub fn new(cfg: DaemonConfig) -> Self {
        let start_time = Instant::now();
        let scripts = ensure_scripts_dir(&cfg.scripts_dir).unwrap_or_default();
        let state_path = default_state_path(&cfg.scripts_dir);
        let persisted = AppState::load(&state_path);
        let hid_devices = if cfg.dry_run {
            Vec::new()
        } else {
            list_hid_devices()
        };

        let mut slots = Vec::new();
        let mut connect_errors = Vec::new();

        let dry_saved = persisted.devices.get("dry-run");
        let dry_leds = dry_saved.and_then(|d| d.led_count).unwrap_or(cfg.led_count);
        let dry_auto = if cfg.dry_run || hid_devices.is_empty() {
            dry_saved.and_then(|d| d.playing).unwrap_or(true)
        } else {
            dry_saved.and_then(|d| d.playing).unwrap_or(false)
        };
        let (dry_slot, _) = ManagedSlot::new(
            DeviceInfo {
                id: "dry-run".to_owned(),
                name: "Dry Run (Preview)".to_owned(),
                kind: DeviceKind::DryRun,
                vid: 0,
                pid: 0,
                default_led_count: cfg.led_count.clamp(1, 120),
                is_dry_run: true,
            },
            dry_leds,
            dry_auto,
            start_time,
        );
        slots.push(dry_slot);

        for dev in hid_devices {
            let saved = persisted.devices.get(&dev.id);
            let default_count = if dev.kind == DeviceKind::AsusAura {
                cfg.led_count
            } else {
                dev.default_led_count
            };
            let count = saved.and_then(|d| d.led_count).unwrap_or(default_count);
            let auto_play = !cfg.dry_run && saved.and_then(|d| d.playing).unwrap_or(true);
            let (slot, err) = ManagedSlot::new(dev, count, auto_play, start_time);
            if let Some(e) = err {
                connect_errors.push(e);
            }
            slots.push(slot);
        }

        let selected_device_id = if cfg.dry_run {
            Some("dry-run".to_owned())
        } else {
            persisted
                .selected_device_id
                .as_deref()
                .filter(|id| slots.iter().any(|s| s.info.id == *id))
                .map(str::to_owned)
                .or_else(|| {
                    slots
                        .get(1)
                        .or_else(|| slots.first())
                        .map(|s| s.info.id.clone())
                })
        };

        let connected_count = slots
            .iter()
            .filter(|s| !s.info.is_dry_run && s.worker.is_some())
            .count();

        let status_msg = if cfg.dry_run {
            "Dry Run mode".to_owned()
        } else if !connect_errors.is_empty() {
            format!(
                "Connected {connected_count} device(s) ({})",
                connect_errors[0]
            )
        } else if connected_count > 0 {
            format!("Running on {connected_count} device(s) simultaneously")
        } else {
            "No HID devices found — Dry Run".to_owned()
        };

        let scheduler = ProfileScheduler::new_seeded(&persisted.schedules, local_time_hm());
        crate::diag::info(&format!(
            "daemon init: dry_run={}, devices={}, profiles={}, active_profile={:?}, schedules={}, seeded_rule={:?}",
            cfg.dry_run,
            slots.len().saturating_sub(1),
            persisted.profiles.len(),
            persisted.active_profile,
            persisted.schedules.len(),
            scheduler.effective(&persisted.schedules).map(|e| format!(
                "{}->{}",
                e.time_label(),
                e.profile
            )),
        ));

        let mut core = Self {
            scripts_dir: cfg.scripts_dir,
            state_path,
            persisted,
            slots,
            selected_device_id,
            start_time,
            dry_run_only: cfg.dry_run,
            status_msg,
            scheduler,
            last_reconnect_attempt: None,
            display_asleep: false,
            reconnect_after: None,
        };

        let fallback = scripts.first().cloned();
        for idx in 0..core.slots.len() {
            let saved_script = core
                .persisted
                .devices
                .get(&core.slots[idx].info.id)
                .and_then(|d| d.script.as_deref())
                .and_then(|s| resolve_script_path(&core.scripts_dir, s));
            if let Some(path) = saved_script.or_else(|| fallback.clone())
                && let Ok(src) = fs::read_to_string(&path)
            {
                core.slots[idx].assign_script(path, &src);
            }
        }
        core
    }

    fn save_state(&mut self) {
        self.persisted.selected_device_id = self.selected_device_id.clone();
        for slot in &self.slots {
            self.persisted.devices.insert(
                slot.info.id.clone(),
                DeviceState {
                    script: slot
                        .script_path
                        .as_deref()
                        .map(|p| encode_script_path(&self.scripts_dir, p)),
                    led_count: Some(slot.led_count),
                    playing: Some(slot.playing),
                },
            );
        }
        if let Err(e) = self.persisted.save(&self.state_path) {
            crate::diag::error(&format!("Failed to save state: {e}"));
        }
    }

    pub fn snapshot(&self) -> DaemonSnapshot {
        DaemonSnapshot {
            scripts_dir: self.scripts_dir.clone(),
            dry_run_only: self.dry_run_only,
            selected_device_id: self.selected_device_id.clone(),
            active_profile: self.persisted.active_profile.clone(),
            profiles: self.persisted.profile_names(),
            schedules: self.persisted.schedules.clone(),
            slots: self.slots.iter().map(ManagedSlot::to_view).collect(),
            status_msg: self.status_msg.clone(),
        }
    }

    pub fn profiles_and_active(&self) -> (Vec<String>, Option<String>) {
        (
            self.persisted.profile_names(),
            self.persisted.active_profile.clone(),
        )
    }

    /// Suppress USB HID reconnect polling while the display or system is asleep so
    /// disconnected monitor hubs are never poked awake, while keeping already-connected
    /// PC devices active for scheduled profiles (e.g. bedtime `all_off`).
    pub fn set_display_asleep(&mut self, asleep: bool) {
        if self.display_asleep == asleep {
            return;
        }
        self.display_asleep = asleep;
        if asleep {
            crate::diag::info(
                "display/system sleep — suppressing USB HID reconnects (keeping connected devices active)",
            );
            for slot in &mut self.slots {
                if !slot.info.is_dry_run && slot.has_hid_error() {
                    crate::diag::info(&format!(
                        "paused disconnected {} while display is asleep",
                        slot.info.name
                    ));
                    slot.worker = None;
                }
            }
            self.reconnect_after = None;
        } else {
            crate::diag::info("display/system wake — scheduling USB HID reconnect");
            self.reconnect_after = Some(Instant::now() + Duration::from_secs(2));
            self.last_reconnect_attempt = None;
        }
    }

    pub fn tick_housekeeping(&mut self) -> bool {
        let mut profiles_changed = false;
        // 1. Hot-reload any script modified on disk
        for idx in 0..self.slots.len() {
            let changed = self.slots[idx].script_path.as_ref().and_then(|path| {
                let mtime = fs::metadata(path).and_then(|m| m.modified()).ok()?;
                if self.slots[idx].script_mtime != Some(mtime) {
                    Some((path.clone(), mtime))
                } else {
                    None
                }
            });
            if let Some((path, mtime)) = changed
                && let Ok(src) = fs::read_to_string(&path)
            {
                self.slots[idx].script_mtime = Some(mtime);
                self.slots[idx].compile_source(&src);
            }
        }

        // 2. Handle disconnected USB HID devices:
        //    - While display is asleep: drop errored workers cleanly and do NOT probe/reopen USB.
        //    - While display is awake: auto-reconnect disconnected playing devices after wake delay.
        if self.display_asleep {
            for slot in &mut self.slots {
                if !slot.info.is_dry_run && slot.has_hid_error() {
                    crate::diag::info(&format!(
                        "paused disconnected {} while display is asleep",
                        slot.info.name
                    ));
                    slot.worker = None;
                }
            }
        } else {
            let now = Instant::now();
            let wake_ready = self.reconnect_after.is_none_or(|t| now >= t);
            let should_retry = wake_ready
                && self
                    .last_reconnect_attempt
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(5));
            if should_retry {
                self.reconnect_after = None;
                let mut attempted = false;
                let start_time = self.start_time;
                for slot in &mut self.slots {
                    if !slot.info.is_dry_run
                        && slot.playing
                        && (slot.worker.is_none() || slot.has_hid_error())
                    {
                        attempted = true;
                        slot.try_reconnect(start_time);
                    }
                }
                if attempted {
                    self.last_reconnect_attempt = Some(now);
                }
            }
        }

        // 3. Time-based profile scheduler
        if !self.persisted.schedules.is_empty()
            && let Some(hm) = local_time_hm()
            && let Some(profile) = self.scheduler.poll(&self.persisted.schedules, hm)
        {
            crate::diag::info(&format!(
                "schedule triggered at {:02}:{:02} -> '{profile}'",
                hm.0, hm.1
            ));
            self.apply_profile(&profile, "schedule");
            self.status_msg = format!("Scheduled → {profile}");
            profiles_changed = true;
        }
        profiles_changed
    }

    pub fn apply_profile(&mut self, name: &str, source: &str) -> bool {
        if !self.persisted.apply_profile(name) {
            crate::diag::error(&format!(
                "profile apply failed (source={source}): unknown profile '{name}'"
            ));
            return false;
        }
        let start_time = self.start_time;
        let mut summary = Vec::new();
        for idx in 0..self.slots.len() {
            let dev_id = self.slots[idx].info.id.clone();
            let Some(saved) = self.persisted.devices.get(&dev_id).cloned() else {
                continue;
            };
            if let Some(count) = saved.led_count
                && self.slots[idx].led_count != count.clamp(1, 120)
            {
                self.slots[idx].set_led_count(count);
            }
            if let Some(ref script_ref) = saved.script {
                match resolve_script_path(&self.scripts_dir, script_ref) {
                    Some(path) => match fs::read_to_string(&path) {
                        Ok(src) => self.slots[idx].assign_script(path, &src),
                        Err(e) => crate::diag::error(&format!(
                            "profile '{name}' failed reading '{}' for {dev_id}: {e}",
                            path.display()
                        )),
                    },
                    None => crate::diag::error(&format!(
                        "profile '{name}' script '{script_ref}' not found for {dev_id}"
                    )),
                }
            }
            let want_play = saved.playing.unwrap_or(self.slots[idx].playing);
            if want_play && (!self.dry_run_only || self.slots[idx].info.is_dry_run) {
                if self.display_asleep && !self.slots[idx].info.is_dry_run {
                    self.slots[idx].set_playing(true);
                } else {
                    match self.slots[idx].ensure_connected(start_time) {
                        Ok(()) => self.slots[idx].set_playing(true),
                        Err(e) => crate::diag::error(&format!(
                            "profile '{name}' failed connecting {dev_id}: {e}"
                        )),
                    }
                }
            } else {
                self.slots[idx].set_playing(false);
            }
            if !self.slots[idx].info.is_dry_run {
                summary.push(format!(
                    "{dev_id}={}({})",
                    self.slots[idx].script_label(),
                    if self.slots[idx].playing {
                        "play"
                    } else {
                        "pause"
                    }
                ));
            }
        }
        self.save_state();
        crate::diag::info(&format!(
            "profile applied: '{name}' (source={source}) [{}]",
            summary.join(", ")
        ));
        self.status_msg = format!("Profile: {name}");
        true
    }

    pub fn handle_request(&mut self, req: RpcRequest) -> (RpcResponse, bool) {
        let mut shutdown = false;
        match req {
            RpcRequest::Ping => return (RpcResponse::Pong, false),
            RpcRequest::GetSnapshot => return (RpcResponse::Snapshot(self.snapshot()), false),
            RpcRequest::SelectDevice { device_id } => {
                if let Some(slot) = self.slots.iter().find(|s| s.info.id == device_id) {
                    self.status_msg = format!("Selected: {}", slot.info.name);
                    self.selected_device_id = Some(device_id);
                    self.save_state();
                }
            }
            RpcRequest::SelectScript { device_id, path } => {
                let start_time = self.start_time;
                if let Some(slot) = self.slots.iter_mut().find(|s| s.info.id == device_id) {
                    match fs::read_to_string(&path) {
                        Ok(src) => {
                            slot.assign_script(path, &src);
                            self.status_msg =
                                format!("Assigned {} to {}", slot.script_label(), slot.info.name);
                            if !slot.playing {
                                if let Err(e) = slot.ensure_connected(start_time) {
                                    self.status_msg = e;
                                } else {
                                    slot.set_playing(true);
                                }
                            }
                            self.save_state();
                        }
                        Err(e) => {
                            slot.script_error = Some(format!("Failed to read script: {e}"));
                        }
                    }
                }
            }
            RpcRequest::ReloadScript { path } => {
                if let Ok(src) = fs::read_to_string(&path) {
                    let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
                    for slot in &mut self.slots {
                        if slot.script_path.as_ref() == Some(&path) {
                            slot.script_mtime = mtime;
                            slot.compile_source(&src);
                        }
                    }
                    self.status_msg = "Saved & reloaded".to_owned();
                }
            }
            RpcRequest::SetPlaying { device_id, playing } => {
                let start_time = self.start_time;
                if let Some(slot) = self.slots.iter_mut().find(|s| s.info.id == device_id) {
                    if playing {
                        if let Err(e) = slot.ensure_connected(start_time) {
                            self.status_msg = e;
                            return (RpcResponse::Snapshot(self.snapshot()), false);
                        }
                        slot.set_playing(true);
                        self.status_msg = format!("Running {}", slot.info.name);
                    } else {
                        slot.set_playing(false);
                        self.status_msg = format!("Paused {}", slot.info.name);
                    }
                    self.save_state();
                }
            }
            RpcRequest::SetLedCount { device_id, count } => {
                if let Some(slot) = self.slots.iter_mut().find(|s| s.info.id == device_id) {
                    slot.set_led_count(count);
                    self.save_state();
                }
            }
            RpcRequest::RescanDevices => {
                if self.dry_run_only {
                    self.status_msg = "Dry Run mode (hardware scan disabled)".to_owned();
                } else {
                    let detected = list_hid_devices();
                    let default_script = list_scripts(&self.scripts_dir).into_iter().next();
                    let start_time = self.start_time;
                    let mut added = 0usize;
                    let mut reconnected = 0usize;

                    // Reconnect existing slots that failed at startup or errored after unplug/replug
                    for slot in &mut self.slots {
                        if slot.info.is_dry_run {
                            continue;
                        }
                        let needs_reconnect = slot.worker.is_none()
                            || slot
                                .worker
                                .as_ref()
                                .is_some_and(|w| w.last_error().is_some());
                        if needs_reconnect && detected.iter().any(|d| d.id == slot.info.id) {
                            slot.worker = None;
                            if slot.ensure_connected(start_time).is_ok() {
                                reconnected += 1;
                            }
                        }
                    }

                    let existing_ids: Vec<String> =
                        self.slots.iter().map(|s| s.info.id.clone()).collect();
                    for dev in detected {
                        if !existing_ids.contains(&dev.id) {
                            let saved = self.persisted.devices.get(&dev.id);
                            let count = saved
                                .and_then(|d| d.led_count)
                                .unwrap_or(dev.default_led_count);
                            let auto_play = saved.and_then(|d| d.playing).unwrap_or(true);
                            let script_path = saved
                                .and_then(|d| d.script.as_deref())
                                .and_then(|s| resolve_script_path(&self.scripts_dir, s))
                                .or_else(|| default_script.clone());
                            let (mut slot, _) = ManagedSlot::new(dev, count, auto_play, start_time);
                            if let Some(ref p) = script_path
                                && let Ok(src) = fs::read_to_string(p)
                            {
                                slot.assign_script(p.clone(), &src);
                            }
                            self.slots.push(slot);
                            added += 1;
                        }
                    }
                    self.status_msg = format!(
                        "{} HID device(s) total ({added} new, {reconnected} reconnected)",
                        self.slots.len().saturating_sub(1)
                    );
                }
            }
            RpcRequest::SaveProfile { name } => {
                self.save_state();
                if let Some(saved_name) = self.persisted.save_profile(&name) {
                    self.save_state();
                    crate::diag::info(&format!("profile saved: '{saved_name}'"));
                    self.status_msg = format!("Saved profile: {saved_name}");
                }
            }
            RpcRequest::ApplyProfile { name } => {
                self.apply_profile(&name, "gui");
            }
            RpcRequest::DeleteProfile { name } => {
                if self.persisted.delete_profile(&name) {
                    self.scheduler
                        .resync(&self.persisted.schedules, local_time_hm());
                    self.save_state();
                    crate::diag::info(&format!("profile deleted: '{name}'"));
                    self.status_msg = format!("Deleted profile: {name}");
                }
            }
            RpcRequest::AddSchedule {
                hour,
                minute,
                profile,
            } => {
                if self.persisted.add_schedule(hour, minute, &profile) {
                    self.scheduler
                        .resync(&self.persisted.schedules, local_time_hm());
                    self.save_state();
                    crate::diag::info(&format!(
                        "schedule added: {hour:02}:{minute:02} -> '{profile}'"
                    ));
                    self.status_msg = format!("Scheduled {hour:02}:{minute:02} → {profile}");
                }
            }
            RpcRequest::RemoveSchedule { index } => {
                let removed = self.persisted.schedules.get(index).cloned();
                if self.persisted.remove_schedule(index) {
                    self.scheduler
                        .resync(&self.persisted.schedules, local_time_hm());
                    self.save_state();
                    if let Some(r) = removed {
                        crate::diag::info(&format!(
                            "schedule removed: {} -> '{}'",
                            r.time_label(),
                            r.profile
                        ));
                    }
                    self.status_msg = "Removed schedule".to_owned();
                }
            }
            RpcRequest::Shutdown => {
                crate::diag::info("daemon received RPC shutdown");
                shutdown = true;
            }
        }
        (RpcResponse::Snapshot(self.snapshot()), shutdown)
    }
}

/// Running background RPC + housekeeping daemon handle.
pub struct DaemonServer {
    addr: SocketAddr,
    addr_path: PathBuf,
    core: Arc<Mutex<RgbDaemonCore>>,
    stop: Arc<AtomicBool>,
    stop_signal: Arc<(Mutex<bool>, Condvar)>,
    rpc_thread: Option<JoinHandle<()>>,
    housekeeping_thread: Option<JoinHandle<()>>,
}

impl DaemonServer {
    pub fn start(cfg: DaemonConfig) -> Result<Self, CoreError> {
        let addr_path = default_addr_path(&cfg.scripts_dir);
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;

        // Initialize all hardware workers BEFORE publishing `daemon.addr` so clients never race startup
        let core = Arc::new(Mutex::new(RgbDaemonCore::new(cfg)));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_signal = Arc::new((Mutex::new(false), Condvar::new()));

        let rpc_core = Arc::clone(&core);
        let rpc_stop = Arc::clone(&stop);
        let rpc_sig = Arc::clone(&stop_signal);
        let rpc_thread = thread::Builder::new()
            .name("klar-rgb-rpc".to_owned())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if rpc_stop.load(Ordering::Acquire) {
                        break;
                    }
                    if let Ok(stream) = incoming
                        && handle_rpc_connection(stream, &rpc_core)
                    {
                        rpc_stop.store(true, Ordering::Release);
                        let (lock, cvar) = &*rpc_sig;
                        if let Ok(mut g) = lock.lock() {
                            *g = true;
                            cvar.notify_all();
                        }
                        break;
                    }
                }
            })
            .map_err(CoreError::Io)?;

        let hk_core = Arc::clone(&core);
        let hk_stop = Arc::clone(&stop);
        let hk_sig = Arc::clone(&stop_signal);
        let housekeeping_thread = thread::Builder::new()
            .name("klar-rgb-housekeep".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*hk_sig;
                while !hk_stop.load(Ordering::Acquire) {
                    if let Ok(guard) = lock.lock() {
                        if *guard {
                            break;
                        }
                        let _ = cvar.wait_timeout(guard, Duration::from_secs(1));
                    }
                    if hk_stop.load(Ordering::Acquire) {
                        break;
                    }
                    if let Ok(mut guard) = hk_core.lock() {
                        guard.tick_housekeeping();
                    }
                }
            })
            .map_err(CoreError::Io)?;

        if let Some(parent) = addr_path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&addr_path, addr.to_string())?;
        crate::diag::info(&format!("daemon RPC listening on {addr}"));

        Ok(Self {
            addr,
            addr_path,
            core,
            stop,
            stop_signal,
            rpc_thread: Some(rpc_thread),
            housekeeping_thread: Some(housekeeping_thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        let (lock, cvar) = &*self.stop_signal;
        if let Ok(mut g) = lock.lock() {
            *g = true;
            cvar.notify_all();
        }
        // Unblock the blocking TcpListener::accept() immediately
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
    }

    pub fn profiles_and_active(&self) -> (Vec<String>, Option<String>) {
        self.core
            .lock()
            .map(|c| c.profiles_and_active())
            .unwrap_or_default()
    }

    pub fn apply_profile(&self, name: &str, source: &str) {
        if let Ok(mut c) = self.core.lock() {
            c.apply_profile(name, source);
        }
    }

    pub fn set_display_asleep(&self, asleep: bool) {
        if let Ok(mut c) = self.core.lock() {
            c.set_display_asleep(asleep);
        }
    }
}

impl Drop for DaemonServer {
    fn drop(&mut self) {
        self.request_stop();
        if let Some(h) = self.rpc_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.housekeeping_thread.take() {
            let _ = h.join();
        }
        // Only remove daemon.addr if it still points to this daemon instance
        if fs::read_to_string(&self.addr_path)
            .ok()
            .is_some_and(|s| s.trim() == self.addr.to_string())
        {
            let _ = fs::remove_file(&self.addr_path);
        }
    }
}

fn handle_rpc_connection(mut stream: TcpStream, core: &Mutex<RgbDaemonCore>) -> bool {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return false,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return false;
    }
    let req: RpcRequest = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = RpcResponse::Err {
                message: format!("invalid request: {e}"),
            };
            if let Ok(mut s) = serde_json::to_string(&resp) {
                s.push('\n');
                let _ = stream.write_all(s.as_bytes());
            }
            return false;
        }
    };
    let (resp, should_shutdown) = match core.lock() {
        Ok(mut guard) => guard.handle_request(req),
        Err(_) => (
            RpcResponse::Err {
                message: "daemon lock poisoned".to_owned(),
            },
            false,
        ),
    };
    if let Ok(mut s) = serde_json::to_string(&resp) {
        s.push('\n');
        let _ = stream.write_all(s.as_bytes());
        let _ = stream.flush();
    }
    should_shutdown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::RpcClient;

    #[test]
    fn daemon_rpc_handles_profiles_schedules_and_device_updates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scripts_dir = dir.path().join("scripts");
        let server = DaemonServer::start(DaemonConfig {
            scripts_dir: scripts_dir.clone(),
            dry_run: true,
            led_count: 10,
        })
        .expect("start daemon");

        let client = RpcClient::new(server.addr());
        assert!(client.ping());

        let RpcResponse::Snapshot(snap) = client.call(&RpcRequest::GetSnapshot).unwrap() else {
            panic!("expected snapshot");
        };
        assert_eq!(snap.slots.len(), 1);
        assert_eq!(snap.slots[0].led_count, 10);

        // Update LED count & save profile
        let _ = client
            .call(&RpcRequest::SetLedCount {
                device_id: "dry-run".to_owned(),
                count: 16,
            })
            .unwrap();
        let RpcResponse::Snapshot(snap) = client
            .call(&RpcRequest::SaveProfile {
                name: "Night".to_owned(),
            })
            .unwrap()
        else {
            panic!("expected snapshot");
        };
        assert_eq!(snap.active_profile.as_deref(), Some("Night"));
        assert_eq!(snap.profiles, vec!["Night".to_owned()]);

        // Add schedule
        let RpcResponse::Snapshot(snap) = client
            .call(&RpcRequest::AddSchedule {
                hour: 23,
                minute: 0,
                profile: "Night".to_owned(),
            })
            .unwrap()
        else {
            panic!("expected snapshot");
        };
        assert_eq!(snap.schedules.len(), 1);
        assert_eq!(snap.schedules[0].time_label(), "23:00");
    }
}
