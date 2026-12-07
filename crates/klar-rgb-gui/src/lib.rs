mod autostart;
mod tray;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use tray::{SystemTray, TrayEvent, trim_working_set};

use iced::event::{self, Event};
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::canvas::{self, Geometry, Path, Program};
use iced::widget::{
    button, column, container, horizontal_rule, horizontal_space, row, scrollable, text,
    text_editor, text_input, vertical_rule,
};
use iced::{
    Background, Border, Color, Element, Font, Length, Point, Rectangle, Renderer, Size,
    Subscription, Task, Theme, mouse, time, window,
};
use klar_rgb_core::{
    AppState, AsyncRgbWorker, DeviceInfo, DeviceKind, DeviceState, DryRunDevice, LedStrip,
    ProfileScheduler, Rgb, ScriptRunner, default_state_path, encode_script_path,
    ensure_scripts_dir, list_hid_devices, list_scripts, local_time_hm, open_device, parse_hhmm,
    resolve_script_path,
};

const ICON_RGBA_64: &[u8] = include_bytes!("../assets/klar-rgb-64.rgba");

// Shared Klarware dark palette
const BG_SIDEBAR: Color = Color::from_rgb(0.137, 0.141, 0.157); // #232428
const BG_CHROME: Color = Color::from_rgb(0.149, 0.153, 0.169); // #26272B
const BG_HOVER: Color = Color::from_rgb(0.235, 0.251, 0.286); // #3C4049
const BG_SELECTED: Color = Color::from_rgb(0.180, 0.357, 0.600); // #2E5B99
const BG_DANGER: Color = Color::from_rgb(0.550, 0.190, 0.190);
const BG_OK: Color = Color::from_rgb(0.165, 0.440, 0.290);
const BORDER_SUBTLE: Color = Color::from_rgb(0.220, 0.231, 0.255); // #383B41
const FG_TEXT: Color = Color::from_rgb(0.902, 0.906, 0.918); // #E6E7EA
const FG_MUTED: Color = Color::from_rgb(0.600, 0.620, 0.667); // #999EAA

#[derive(Debug, Clone)]
pub struct GuiConfig {
    pub scripts_dir: PathBuf,
    pub initial_script: Option<PathBuf>,
    pub dry_run: bool,
    pub led_count: usize,
    pub start_minimized: bool,
}

#[derive(Debug, Clone)]
enum Message {
    Tick {
        slot_idx: usize,
        expected_gen: u64,
    },
    CheckHotReload,
    SelectScript(PathBuf),
    NewScript,
    RescanDevices,
    SelectDevice(usize),
    EditorAction(text_editor::Action),
    SaveAndReload,
    TogglePlay,
    ChangeLedCount(isize),
    ProfileNameChanged(String),
    SaveProfile,
    ApplyProfile(String),
    DeleteProfile(String),
    ScheduleTimeChanged(String),
    AddSchedule,
    RemoveSchedule(usize),
    ToggleAutostart,
    KeyEvent {
        key: Key,
        modified_key: Key,
        modifiers: Modifiers,
    },
    PollTray,
    HideToTray,
    ShowFromTray,
    CloseRequested,
    ExitApp,
}

struct DeviceSlot {
    info: DeviceInfo,
    worker: Option<AsyncRgbWorker>,
    script_path: Option<PathBuf>,
    script_mtime: Option<SystemTime>,
    runner: Option<ScriptRunner>,
    script_error: Option<String>,
    strip: LedStrip,
    preview: Vec<Rgb>,
    led_count: usize,
    last_interval: Option<Duration>,
    tick_gen: u64,
    playing: bool,
}

impl DeviceSlot {
    fn new(info: DeviceInfo, led_count: usize, auto_connect: bool) -> (Self, Option<String>) {
        let count = led_count.clamp(1, 120);
        let (worker, playing, err_msg) = if auto_connect {
            if info.is_dry_run {
                (
                    Some(AsyncRgbWorker::spawn(Box::new(DryRunDevice::new(count)))),
                    true,
                    None,
                )
            } else {
                match open_device(&info) {
                    Ok(dev) => (Some(AsyncRgbWorker::spawn(dev)), true, None),
                    Err(e) => (None, false, Some(format!("{}: {e}", info.name))),
                }
            }
        } else {
            (None, false, None)
        };

        let slot = Self {
            info,
            worker,
            script_path: None,
            script_mtime: None,
            runner: None,
            script_error: None,
            strip: LedStrip::new(count),
            preview: vec![Rgb::BLACK; count],
            led_count: count,
            last_interval: None,
            tick_gen: 0,
            playing,
        };
        (slot, err_msg)
    }

    fn ensure_connected(&mut self) -> Result<(), String> {
        if self.worker.is_some() {
            return Ok(());
        }
        if self.info.is_dry_run {
            self.worker = Some(AsyncRgbWorker::spawn(Box::new(DryRunDevice::new(
                self.led_count,
            ))));
            return Ok(());
        }
        match open_device(&self.info) {
            Ok(dev) => {
                self.worker = Some(AsyncRgbWorker::spawn(dev));
                Ok(())
            }
            Err(e) => Err(format!("Open failed: {e}")),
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
                self.runner = Some(runner);
                self.script_error = None;
                self.tick_gen = self.tick_gen.wrapping_add(1);
            }
            Err(e) => {
                self.script_error = Some(e.to_string());
            }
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

struct GuiApp {
    scripts_dir: PathBuf,
    state_path: PathBuf,
    persisted: AppState,
    scripts: Vec<PathBuf>,
    slots: Vec<DeviceSlot>,
    selected_slot: usize,
    editor_content: text_editor::Content,
    dirty: bool,
    start_time: Instant,
    status_msg: String,
    dry_run_only: bool,
    tray: Option<SystemTray>,
    autostart_enabled: bool,
    profile_name_input: String,
    schedule_time_input: String,
    scheduler: ProfileScheduler,
}

impl GuiApp {
    fn new(cfg: GuiConfig) -> (Self, Task<Message>) {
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

        // Always include Dry Run preview slot
        let dry_saved = persisted.devices.get("dry-run");
        let dry_leds = dry_saved.and_then(|d| d.led_count).unwrap_or(cfg.led_count);
        let dry_auto = if cfg.dry_run || hid_devices.is_empty() {
            dry_saved.and_then(|d| d.playing).unwrap_or(true)
        } else {
            dry_saved.and_then(|d| d.playing).unwrap_or(false)
        };
        let (dry_slot, _) = DeviceSlot::new(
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
        );
        slots.push(dry_slot);

        // Add every detected HID device and connect them in parallel (unless --dry-run or saved paused)
        for dev in hid_devices {
            let saved = persisted.devices.get(&dev.id);
            let default_count = if dev.kind == DeviceKind::AsusAura {
                cfg.led_count
            } else {
                dev.default_led_count
            };
            let count = saved.and_then(|d| d.led_count).unwrap_or(default_count);
            let auto_play = !cfg.dry_run && saved.and_then(|d| d.playing).unwrap_or(true);
            let (slot, err) = DeviceSlot::new(dev, count, auto_play);
            if let Some(e) = err {
                connect_errors.push(e);
            }
            slots.push(slot);
        }

        let selected_slot = if cfg.dry_run {
            0
        } else {
            persisted
                .selected_device_id
                .as_deref()
                .and_then(|id| slots.iter().position(|s| s.info.id == id))
                .unwrap_or(if slots.len() > 1 { 1 } else { 0 })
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

        let now_hm = local_time_hm();
        let scheduler = ProfileScheduler::new_seeded(&persisted.schedules, now_hm);
        let tray = SystemTray::spawn();
        let autostart_enabled = autostart::is_enabled();
        klar_rgb_core::diag::info(&format!(
            "gui init: minimized={}, dry_run={}, tray={}, autostart={}, devices={}, profiles={}, active_profile={:?}, schedules={}, seeded_rule={:?}",
            cfg.start_minimized,
            cfg.dry_run,
            tray.is_some(),
            autostart_enabled,
            slots.len().saturating_sub(1),
            persisted.profiles.len(),
            persisted.active_profile,
            persisted.schedules.len(),
            scheduler
                .effective()
                .map(|e| format!("{}->{}", e.time_label(), e.profile)),
        ));

        let mut app = Self {
            scripts_dir: cfg.scripts_dir,
            state_path,
            persisted,
            scripts,
            slots,
            selected_slot,
            editor_content: text_editor::Content::new(),
            dirty: false,
            start_time: Instant::now(),
            status_msg,
            dry_run_only: cfg.dry_run,
            tray,
            autostart_enabled,
            profile_name_input: String::new(),
            schedule_time_input: String::new(),
            scheduler,
        };

        let cli_script = cfg.initial_script.filter(|p| p.is_file());
        let fallback_script = app.scripts.first().cloned();

        let mut tasks = Vec::new();
        for idx in 0..app.slots.len() {
            let saved_script = app
                .persisted
                .devices
                .get(&app.slots[idx].info.id)
                .and_then(|d| d.script.as_deref())
                .and_then(|s| resolve_script_path(&app.scripts_dir, s));
            let path = cli_script
                .clone()
                .or(saved_script)
                .or_else(|| fallback_script.clone());
            if let Some(path) = path
                && let Ok(src) = fs::read_to_string(&path)
            {
                app.slots[idx].assign_script(path, &src);
                if app.slots[idx].playing {
                    tasks.push(app.run_slot_tick(idx));
                }
            }
        }
        app.load_editor_from_selected_slot();
        app.sync_tray_profiles();
        if cfg.start_minimized {
            trim_working_set();
        }

        (app, Task::batch(tasks))
    }

    fn sync_tray_profiles(&self) {
        if let Some(ref tray) = self.tray {
            tray.set_menu_state(
                self.persisted.profile_names(),
                self.persisted.active_profile.clone(),
                self.autostart_enabled,
            );
        }
    }

    fn apply_profile(&mut self, name: &str, source: &str) -> Task<Message> {
        if !self.persisted.apply_profile(name) {
            klar_rgb_core::diag::error(&format!(
                "profile apply failed (source={source}): unknown profile '{name}'"
            ));
            return Task::none();
        }
        let mut tasks = Vec::new();
        let mut applied_summary = Vec::new();
        for idx in 0..self.slots.len() {
            let dev_id = self.slots[idx].info.id.clone();
            let Some(saved) = self.persisted.devices.get(&dev_id).cloned() else {
                continue;
            };
            if let Some(count) = saved.led_count {
                let clamped = count.clamp(1, 120);
                if self.slots[idx].led_count != clamped {
                    self.slots[idx].led_count = clamped;
                    self.slots[idx].strip.resize(clamped);
                    self.slots[idx].preview.resize(clamped, Rgb::BLACK);
                }
            }
            if let Some(ref script_ref) = saved.script {
                match resolve_script_path(&self.scripts_dir, script_ref) {
                    Some(path) => match fs::read_to_string(&path) {
                        Ok(src) => self.slots[idx].assign_script(path, &src),
                        Err(e) => klar_rgb_core::diag::error(&format!(
                            "profile '{name}' failed reading '{}' for {dev_id}: {e}",
                            path.display()
                        )),
                    },
                    None => klar_rgb_core::diag::error(&format!(
                        "profile '{name}' script '{script_ref}' not found for {dev_id}"
                    )),
                }
            }
            let want_play = saved.playing.unwrap_or(self.slots[idx].playing);
            if want_play && (!self.dry_run_only || self.slots[idx].info.is_dry_run) {
                match self.slots[idx].ensure_connected() {
                    Ok(()) => {
                        self.slots[idx].playing = true;
                        self.slots[idx].tick_gen = self.slots[idx].tick_gen.wrapping_add(1);
                        tasks.push(self.run_slot_tick(idx));
                    }
                    Err(e) => klar_rgb_core::diag::error(&format!(
                        "profile '{name}' failed connecting {dev_id}: {e}"
                    )),
                }
            } else {
                self.slots[idx].playing = false;
                self.slots[idx].tick_gen = self.slots[idx].tick_gen.wrapping_add(1);
            }
            if !self.slots[idx].info.is_dry_run {
                applied_summary.push(format!(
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
        self.load_editor_from_selected_slot();
        self.save_state();
        self.sync_tray_profiles();
        klar_rgb_core::diag::info(&format!(
            "profile applied: '{name}' (source={source}) [{}]",
            applied_summary.join(", ")
        ));
        self.status_msg = format!("Profile: {name}");
        Task::batch(tasks)
    }

    fn save_state(&mut self) {
        self.persisted.selected_device_id = Some(self.slots[self.selected_slot].info.id.clone());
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
            klar_rgb_core::diag::error(&format!("Failed to save state: {e}"));
        }
    }

    fn active_slot(&self) -> &DeviceSlot {
        &self.slots[self.selected_slot]
    }

    fn title(&self) -> String {
        let slot = self.active_slot();
        let script = slot.script_label();
        let star = if self.dirty { "*" } else { "" };
        format!("{star}{script} ({}) — Klar RGB", slot.info.name)
    }

    fn load_editor_from_selected_slot(&mut self) {
        self.dirty = false;
        if let Some(ref path) = self.active_slot().script_path
            && let Ok(src) = fs::read_to_string(path)
        {
            self.editor_content = text_editor::Content::with_text(&src);
        } else {
            self.editor_content = text_editor::Content::new();
        }
    }

    fn run_slot_tick(&mut self, slot_idx: usize) -> Task<Message> {
        let t = self.start_time.elapsed().as_secs_f64();
        let Some(slot) = self.slots.get_mut(slot_idx) else {
            return Task::none();
        };
        let Some(ref runner) = slot.runner else {
            return Task::none();
        };
        match runner.tick(t, &slot.strip) {
            Ok(next_delay) => {
                slot.last_interval = next_delay;
                slot.preview = slot.strip.snapshot();
                if let Some(ref worker) = slot.worker {
                    worker.send(slot.preview.clone());
                    if let Some(err) = worker.last_error()
                        && slot_idx == self.selected_slot
                    {
                        self.status_msg = format!("HID error ({}): {err}", slot.info.name);
                    }
                }
                if slot.playing
                    && let Some(delay) = next_delay
                {
                    let expected_gen = slot.tick_gen;
                    return Task::perform(
                        async move {
                            tokio::time::sleep(delay).await;
                        },
                        move |_| Message::Tick {
                            slot_idx,
                            expected_gen,
                        },
                    );
                }
                Task::none()
            }
            Err(e) => {
                slot.script_error = Some(e.to_string());
                Task::none()
            }
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick {
                slot_idx,
                expected_gen,
            } => {
                if let Some(slot) = self.slots.get(slot_idx)
                    && slot.playing
                    && slot.tick_gen == expected_gen
                {
                    return self.run_slot_tick(slot_idx);
                }
            }
            Message::CheckHotReload => {
                let mut tasks = Vec::new();
                let mut reloaded_selected = false;
                for idx in 0..self.slots.len() {
                    if idx == self.selected_slot && self.dirty {
                        continue;
                    }
                    let changed_path = self.slots[idx].script_path.as_ref().and_then(|path| {
                        let mtime = fs::metadata(path).and_then(|m| m.modified()).ok()?;
                        if self.slots[idx].script_mtime != Some(mtime) {
                            Some((path.clone(), mtime))
                        } else {
                            None
                        }
                    });
                    if let Some((path, mtime)) = changed_path
                        && let Ok(src) = fs::read_to_string(&path)
                    {
                        self.slots[idx].script_mtime = Some(mtime);
                        self.slots[idx].compile_source(&src);
                        if self.slots[idx].playing {
                            tasks.push(self.run_slot_tick(idx));
                        }
                        if idx == self.selected_slot {
                            self.editor_content = text_editor::Content::with_text(&src);
                            reloaded_selected = true;
                        }
                    }
                }
                if reloaded_selected {
                    self.status_msg = "Hot-reloaded from disk".to_owned();
                } else if let Some(ref worker) = self.active_slot().worker
                    && let Some(err) = worker.last_error()
                {
                    self.status_msg =
                        format!("HID error ({}): {err}", self.active_slot().info.name);
                }
                if !self.persisted.schedules.is_empty()
                    && let Some(hm) = local_time_hm()
                    && let Some(profile) = self.scheduler.poll(&self.persisted.schedules, hm)
                {
                    klar_rgb_core::diag::info(&format!(
                        "schedule triggered at {:02}:{:02} -> '{profile}'",
                        hm.0, hm.1
                    ));
                    let switch_task = self.apply_profile(&profile, "schedule");
                    self.status_msg = format!("Scheduled → {profile}");
                    tasks.push(switch_task);
                }
                return Task::batch(tasks);
            }
            Message::SelectScript(path) => match fs::read_to_string(&path) {
                Ok(src) => {
                    let idx = self.selected_slot;
                    self.slots[idx].assign_script(path, &src);
                    self.editor_content = text_editor::Content::with_text(&src);
                    self.dirty = false;
                    self.status_msg = format!(
                        "Assigned {} to {}",
                        self.slots[idx].script_label(),
                        self.slots[idx].info.name
                    );
                    if !self.slots[idx].playing {
                        if let Err(e) = self.slots[idx].ensure_connected() {
                            self.status_msg = e;
                            self.save_state();
                            return Task::none();
                        }
                        self.slots[idx].playing = true;
                    }
                    self.save_state();
                    return self.run_slot_tick(idx);
                }
                Err(e) => {
                    self.slots[self.selected_slot].script_error =
                        Some(format!("Failed to read script: {e}"));
                }
            },
            Message::NewScript => {
                let mut n = 1usize;
                let path = loop {
                    let candidate = self.scripts_dir.join(format!("custom_{n}.rhai"));
                    if !candidate.exists() {
                        break candidate;
                    }
                    n += 1;
                };
                let template = "// Custom Klar RGB script\n// Return seconds until next tick (or 0.0 for static)\nfn tick(t, leds) {\n    let n = leds.len();\n    for i in 0..n {\n        leds.set_hsv(i, (t * 45.0 + i * 10.0) % 360.0, 1.0, 0.7);\n    }\n    1.0 / 30.0\n}\n";
                if let Err(e) = fs::write(&path, template) {
                    self.status_msg = format!("Create failed: {e}");
                } else {
                    self.scripts = list_scripts(&self.scripts_dir);
                    return self.update(Message::SelectScript(path));
                }
            }
            Message::RescanDevices => {
                self.scripts = list_scripts(&self.scripts_dir);
                if self.dry_run_only {
                    self.status_msg = "Dry Run mode (hardware scan disabled)".to_owned();
                    return Task::none();
                }
                let existing_ids: Vec<String> =
                    self.slots.iter().map(|s| s.info.id.clone()).collect();
                let mut added = 0usize;
                let mut tasks = Vec::new();
                let default_script = self.scripts.first().cloned();
                for dev in list_hid_devices() {
                    if !existing_ids.contains(&dev.id) {
                        let saved = self.persisted.devices.get(&dev.id);
                        let count = saved
                            .and_then(|d| d.led_count)
                            .unwrap_or(dev.default_led_count);
                        let auto_play =
                            !self.dry_run_only && saved.and_then(|d| d.playing).unwrap_or(true);
                        let script_path = saved
                            .and_then(|d| d.script.as_deref())
                            .and_then(|s| resolve_script_path(&self.scripts_dir, s))
                            .or_else(|| default_script.clone());
                        let (mut slot, _) = DeviceSlot::new(dev, count, auto_play);
                        if let Some(ref p) = script_path
                            && let Ok(src) = fs::read_to_string(p)
                        {
                            slot.assign_script(p.clone(), &src);
                        }
                        let idx = self.slots.len();
                        let should_run = slot.playing;
                        self.slots.push(slot);
                        if should_run {
                            tasks.push(self.run_slot_tick(idx));
                        }
                        added += 1;
                    }
                }
                self.status_msg = format!(
                    "{} HID device(s) total ({added} new)",
                    self.slots.len().saturating_sub(1)
                );
                return Task::batch(tasks);
            }
            Message::SelectDevice(idx) => {
                if idx < self.slots.len() {
                    self.selected_slot = idx;
                    self.load_editor_from_selected_slot();
                    self.status_msg = format!("Selected: {}", self.slots[idx].info.name);
                    self.save_state();
                }
            }
            Message::EditorAction(action) => {
                let is_edit = action.is_edit();
                self.editor_content.perform(action);
                if is_edit {
                    self.dirty = true;
                }
            }
            Message::SaveAndReload => {
                let src = self.editor_content.text();
                let active_path = self.slots[self.selected_slot].script_path.clone();
                if let Some(ref path) = active_path {
                    if let Err(e) = fs::write(path, &src) {
                        self.status_msg = format!("Save failed: {e}");
                        return Task::none();
                    }
                    let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
                    self.dirty = false;

                    // Reload this script on EVERY device currently using it!
                    let mut tasks = Vec::new();
                    for idx in 0..self.slots.len() {
                        if self.slots[idx].script_path.as_ref() == Some(path) {
                            self.slots[idx].script_mtime = mtime;
                            self.slots[idx].compile_source(&src);
                            if self.slots[idx].playing {
                                tasks.push(self.run_slot_tick(idx));
                            }
                        }
                    }
                    if self.slots[self.selected_slot].script_error.is_none() {
                        self.status_msg = "Saved & reloaded".to_owned();
                    }
                    return Task::batch(tasks);
                } else {
                    let idx = self.selected_slot;
                    self.slots[idx].compile_source(&src);
                    if self.slots[idx].playing {
                        return self.run_slot_tick(idx);
                    }
                }
            }
            Message::TogglePlay => {
                let idx = self.selected_slot;
                if self.slots[idx].playing {
                    self.slots[idx].playing = false;
                    self.slots[idx].tick_gen = self.slots[idx].tick_gen.wrapping_add(1);
                    self.status_msg = format!("Paused {}", self.slots[idx].info.name);
                    self.save_state();
                } else {
                    if let Err(e) = self.slots[idx].ensure_connected() {
                        self.status_msg = e;
                        return Task::none();
                    }
                    self.slots[idx].playing = true;
                    self.slots[idx].tick_gen = self.slots[idx].tick_gen.wrapping_add(1);
                    self.status_msg = format!("Running {}", self.slots[idx].info.name);
                    self.save_state();
                    return self.run_slot_tick(idx);
                }
            }
            Message::ChangeLedCount(delta) => {
                let idx = self.selected_slot;
                let next = (self.slots[idx].led_count as isize + delta).clamp(1, 120) as usize;
                self.slots[idx].led_count = next;
                self.slots[idx].strip.resize(next);
                self.slots[idx].preview.resize(next, Rgb::BLACK);
                self.slots[idx].tick_gen = self.slots[idx].tick_gen.wrapping_add(1);
                self.save_state();
                if self.slots[idx].playing {
                    return self.run_slot_tick(idx);
                }
            }
            Message::ProfileNameChanged(s) => {
                self.profile_name_input = s;
            }
            Message::SaveProfile => {
                // Flush current device slots into persisted.devices before snapshotting
                self.save_state();
                let raw = self.profile_name_input.clone();
                if let Some(name) = self.persisted.save_profile(&raw) {
                    self.profile_name_input.clear();
                    self.save_state();
                    self.sync_tray_profiles();
                    klar_rgb_core::diag::info(&format!("profile saved: '{name}'"));
                    self.status_msg = format!("Saved profile: {name}");
                }
            }
            Message::ApplyProfile(name) => {
                return self.apply_profile(&name, "gui");
            }
            Message::DeleteProfile(name) => {
                if self.persisted.delete_profile(&name) {
                    self.scheduler
                        .resync(&self.persisted.schedules, local_time_hm());
                    self.save_state();
                    self.sync_tray_profiles();
                    klar_rgb_core::diag::info(&format!("profile deleted: '{name}'"));
                    self.status_msg = format!("Deleted profile: {name}");
                }
            }
            Message::ScheduleTimeChanged(s) => {
                self.schedule_time_input = s;
            }
            Message::AddSchedule => {
                let Some((hour, minute)) = parse_hhmm(&self.schedule_time_input) else {
                    self.status_msg = "Enter time as HH:MM (24h, e.g. 23:00)".to_owned();
                    return Task::none();
                };
                let Some(profile) = self.persisted.active_profile.clone() else {
                    self.status_msg = "Select or save a profile first".to_owned();
                    return Task::none();
                };
                if self.persisted.add_schedule(hour, minute, &profile) {
                    self.schedule_time_input.clear();
                    self.scheduler
                        .resync(&self.persisted.schedules, local_time_hm());
                    self.save_state();
                    klar_rgb_core::diag::info(&format!(
                        "schedule added: {hour:02}:{minute:02} -> '{profile}'"
                    ));
                    self.status_msg = format!("Scheduled {hour:02}:{minute:02} → {profile}");
                }
            }
            Message::RemoveSchedule(idx) => {
                let removed = self.persisted.schedules.get(idx).cloned();
                if self.persisted.remove_schedule(idx) {
                    self.scheduler
                        .resync(&self.persisted.schedules, local_time_hm());
                    self.save_state();
                    if let Some(r) = removed {
                        klar_rgb_core::diag::info(&format!(
                            "schedule removed: {} -> '{}'",
                            r.time_label(),
                            r.profile
                        ));
                    }
                    self.status_msg = "Removed schedule".to_owned();
                }
            }
            Message::ToggleAutostart => {
                let target = !self.autostart_enabled;
                match autostart::set_enabled(target) {
                    Ok(()) => {
                        self.autostart_enabled = target;
                        self.sync_tray_profiles();
                        klar_rgb_core::diag::info(&format!("autostart set to {target}"));
                        self.status_msg = if target {
                            "Auto-start with Windows enabled (starts in tray)".to_owned()
                        } else {
                            "Auto-start with Windows disabled".to_owned()
                        };
                    }
                    Err(e) => {
                        klar_rgb_core::diag::error(&format!("autostart toggle failed: {e}"));
                        self.status_msg = format!("Auto-start error: {e}");
                    }
                }
            }
            Message::KeyEvent {
                key,
                modified_key,
                modifiers,
            } => {
                let cmd_mod = modifiers.command();
                let alt = modifiers.alt();
                let is_char = |target: char| -> bool {
                    let check = |k: &Key| -> bool {
                        let Key::Character(s) = k else {
                            return false;
                        };
                        let mut chars = s.chars();
                        let Some(ch) = chars.next() else {
                            return false;
                        };
                        if chars.next().is_some() {
                            return false;
                        }
                        let norm = if ('\x01'..='\x1a').contains(&ch) {
                            ((ch as u8) - 1 + b'a') as char
                        } else {
                            ch.to_ascii_lowercase()
                        };
                        norm == target
                    };
                    check(&key) || check(&modified_key)
                };
                if cmd_mod && !alt {
                    if is_char('s') {
                        return self.update(Message::SaveAndReload);
                    }
                    if is_char('q') {
                        return self.update(Message::ExitApp);
                    }
                }
                if matches!(key, Key::Named(Named::F5)) {
                    return self.update(Message::SaveAndReload);
                }
            }
            Message::PollTray => {
                if let Some(ref tray) = self.tray
                    && let Some(evt) = tray.poll_event()
                {
                    return match evt {
                        TrayEvent::Show => self.update(Message::ShowFromTray),
                        TrayEvent::SwitchProfile(name) => self.apply_profile(&name, "tray"),
                        TrayEvent::ToggleAutostart => self.update(Message::ToggleAutostart),
                        TrayEvent::Quit => self.update(Message::ExitApp),
                    };
                }
            }
            Message::HideToTray => {
                if self.tray.is_some() {
                    klar_rgb_core::diag::info("window hidden to tray");
                    trim_working_set();
                    return window::get_latest()
                        .and_then(|id| window::change_mode(id, window::Mode::Hidden));
                }
            }
            Message::ShowFromTray => {
                klar_rgb_core::diag::info("window restored from tray");
                return window::get_latest().and_then(|id| {
                    Task::batch([
                        window::change_mode(id, window::Mode::Windowed),
                        window::gain_focus(id),
                    ])
                });
            }
            Message::CloseRequested => {
                if self.tray.is_some() {
                    return self.update(Message::HideToTray);
                }
                return self.update(Message::ExitApp);
            }
            Message::ExitApp => {
                if let Some(ref tray) = self.tray {
                    tray.shutdown();
                }
                return fast_exit();
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        let hot_reload = time::every(Duration::from_secs(1)).map(|_| Message::CheckHotReload);
        let keys = event::listen_with(|evt, _status, _id| match evt {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modified_key,
                modifiers,
                ..
            }) => Some(Message::KeyEvent {
                key,
                modified_key,
                modifiers,
            }),
            _ => None,
        });
        let close = window::close_requests().map(|_| Message::CloseRequested);
        if self.tray.is_some() {
            let tray_poll = time::every(Duration::from_millis(200)).map(|_| Message::PollTray);
            Subscription::batch([hot_reload, keys, close, tray_poll])
        } else {
            Subscription::batch([hot_reload, keys, close])
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let slot = self.active_slot();
        let play_label = if slot.playing { "Pause" } else { "Play" };
        let play_bg = if slot.playing { BG_OK } else { BG_SELECTED };
        let pace_label = if !slot.playing {
            "Paused".to_owned()
        } else {
            match slot.last_interval {
                Some(d) if d.as_secs_f64() > 0.0 => {
                    format!("{:.0} FPS", (1.0 / d.as_secs_f64()).round())
                }
                _ => "Static".to_owned(),
            }
        };

        let toolbar = container(
            row![
                toolbar_button(play_label, play_bg, Message::TogglePlay),
                toolbar_button("Save & Run (Ctrl+S)", BG_SELECTED, Message::SaveAndReload),
                text("LEDs:").size(12).color(FG_MUTED),
                toolbar_button("-", BG_CHROME, Message::ChangeLedCount(-1)),
                text(format!("{}", slot.led_count)).size(12).color(FG_TEXT),
                toolbar_button("+", BG_CHROME, Message::ChangeLedCount(1)),
                text(format!("Pace: {pace_label}")).size(12).color(FG_MUTED),
                horizontal_space(),
                text(&self.status_msg).size(11).color(FG_MUTED),
                if autostart::is_supported() {
                    let label = if self.autostart_enabled {
                        "Auto-start: On"
                    } else {
                        "Auto-start: Off"
                    };
                    let bg = if self.autostart_enabled {
                        BG_OK
                    } else {
                        BG_CHROME
                    };
                    Element::from(toolbar_button(label, bg, Message::ToggleAutostart))
                } else {
                    Element::from(horizontal_space().width(Length::Fixed(0.0)))
                },
                if self.tray.is_some() {
                    Element::from(toolbar_button("Tray", BG_CHROME, Message::HideToTray))
                } else {
                    Element::from(horizontal_space().width(Length::Fixed(0.0)))
                },
            ]
            .spacing(6)
            .padding([5, 10]),
        )
        .width(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(BG_CHROME)),
            ..container::Style::default()
        });

        let preview_canvas = container(
            canvas::Canvas::new(LedPreviewCanvas {
                leds: &slot.preview,
            })
            .width(Length::Fill)
            .height(Length::Fixed(72.0)),
        )
        .width(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.08, 0.085, 0.095))),
            ..container::Style::default()
        });

        // Left sidebar: Devices (each showing its own running script) + Scripts
        let mut sidebar_items: Vec<Element<'_, Message>> = Vec::new();
        sidebar_items.push(
            row![
                text("DEVICES").size(10).color(FG_MUTED),
                horizontal_space(),
                toolbar_button("↻", BG_SIDEBAR, Message::RescanDevices),
            ]
            .padding([4, 8])
            .into(),
        );
        for (idx, s) in self.slots.iter().enumerate() {
            let active = idx == self.selected_slot;
            let dot = if s.playing { "●" } else { "○" };
            let sub = format!("{dot} {}", s.script_label());
            sidebar_items.push(device_button(
                &s.info.name,
                &sub,
                s.playing,
                active,
                Message::SelectDevice(idx),
            ));
        }

        sidebar_items.push(container(horizontal_rule(1)).padding([6, 8]).into());
        sidebar_items.push(
            row![text("PROFILES").size(10).color(FG_MUTED)]
                .padding([4, 8])
                .into(),
        );
        sidebar_items.push(
            row![
                text_input("Profile name...", &self.profile_name_input)
                    .on_input(Message::ProfileNameChanged)
                    .on_submit(Message::SaveProfile)
                    .size(11)
                    .padding([4, 6])
                    .width(Length::Fill),
                toolbar_button("Save", BG_SELECTED, Message::SaveProfile),
            ]
            .spacing(4)
            .padding([2, 8])
            .into(),
        );
        for name in self.persisted.profile_names() {
            let active = self.persisted.active_profile.as_deref() == Some(name.as_str());
            sidebar_items.push(
                row![
                    sidebar_button(&name, active, Message::ApplyProfile(name.clone())),
                    toolbar_button("×", BG_SIDEBAR, Message::DeleteProfile(name)),
                ]
                .spacing(2)
                .padding([0, 4])
                .into(),
            );
        }

        sidebar_items.push(container(horizontal_rule(1)).padding([6, 8]).into());
        sidebar_items.push(
            row![text("SCHEDULES (24h)").size(10).color(FG_MUTED)]
                .padding([4, 8])
                .into(),
        );
        sidebar_items.push(
            row![
                text_input("23:00", &self.schedule_time_input)
                    .on_input(Message::ScheduleTimeChanged)
                    .on_submit(Message::AddSchedule)
                    .size(11)
                    .padding([4, 6])
                    .width(Length::Fill),
                toolbar_button("+ Add", BG_SELECTED, Message::AddSchedule),
            ]
            .spacing(4)
            .padding([2, 8])
            .into(),
        );
        for (idx, sched) in self.persisted.schedules.iter().enumerate() {
            let label = format!("{} → {}", sched.time_label(), sched.profile);
            sidebar_items.push(
                row![
                    text(label).size(11).color(FG_TEXT).width(Length::Fill),
                    toolbar_button("×", BG_SIDEBAR, Message::RemoveSchedule(idx)),
                ]
                .spacing(2)
                .padding([2, 8])
                .into(),
            );
        }

        sidebar_items.push(container(horizontal_rule(1)).padding([6, 8]).into());
        sidebar_items.push(
            row![
                text("SCRIPTS (for selected)").size(10).color(FG_MUTED),
                horizontal_space(),
                toolbar_button("+ New", BG_SIDEBAR, Message::NewScript),
            ]
            .padding([4, 8])
            .into(),
        );
        for path in &self.scripts {
            let active = slot.script_path.as_ref() == Some(path);
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            sidebar_items.push(sidebar_button(
                &label,
                active,
                Message::SelectScript(path.clone()),
            ));
        }

        let sidebar = container(scrollable(column(sidebar_items).spacing(2).padding([4, 4])))
            .width(Length::Fixed(250.0))
            .height(Length::Fill)
            .style(|_theme| container::Style {
                background: Some(Background::Color(BG_SIDEBAR)),
                ..container::Style::default()
            });

        // Right pane: Script editor + optional error banner
        let editor = text_editor(&self.editor_content)
            .font(Font::MONOSPACE)
            .size(13)
            .height(Length::Fill)
            .on_action(Message::EditorAction);

        let mut right_col = column![editor].width(Length::Fill).height(Length::Fill);

        if let Some(ref err) = slot.script_error {
            let banner = container(text(err).size(12).color(FG_TEXT))
                .width(Length::Fill)
                .padding([6, 10])
                .style(|_theme| container::Style {
                    background: Some(Background::Color(BG_DANGER)),
                    ..container::Style::default()
                });
            right_col = right_col.push(banner);
        }

        let body = row![sidebar, vertical_rule(1), right_col]
            .width(Length::Fill)
            .height(Length::Fill);

        let running_count = self.slots.iter().filter(|s| s.playing).count();
        let dir_str = self.scripts_dir.display().to_string();
        let status_bar = container(
            row![
                text(format!("Scripts: {dir_str}")).size(11).color(FG_MUTED),
                horizontal_space(),
                text(format!(
                    "Active: {running_count}/{} device(s)  |  Editing: {}",
                    self.slots.len(),
                    slot.info.name
                ))
                .size(11)
                .color(FG_MUTED),
            ]
            .padding([3, 10]),
        )
        .width(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(BG_CHROME)),
            ..container::Style::default()
        });

        column![
            toolbar,
            horizontal_rule(1),
            preview_canvas,
            horizontal_rule(1),
            body,
            horizontal_rule(1),
            status_bar,
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }
}

struct LedPreviewCanvas<'a> {
    leds: &'a [Rgb],
}

impl<'a> Program<Message> for LedPreviewCanvas<'a> {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        // Always fill the full canvas bounds so tiny-skia damage tracking never leaves stale pixels
        // when switching between devices with different LED counts.
        frame.fill_rectangle(
            Point::ORIGIN,
            bounds.size(),
            Color::from_rgb(0.08, 0.085, 0.095),
        );
        let n = self.leds.len();
        if n == 0 {
            return vec![frame.into_geometry()];
        }
        let pad_x = 24.0_f32;
        let usable_w = (bounds.width - pad_x * 2.0).max(1.0);
        let step = usable_w / n as f32;
        let radius = (step * 0.36).clamp(4.0, 14.0);
        let cy = bounds.height * 0.5;

        for (i, px) in self.leds.iter().enumerate() {
            let cx = pad_x + (i as f32 + 0.5) * step;
            let color = Color::from_rgb8(px.r, px.g, px.b);
            let glow = Color { a: 0.28, ..color };
            frame.fill(&Path::circle(Point::new(cx, cy), radius * 1.45), glow);
            frame.fill(&Path::circle(Point::new(cx, cy), radius), color);
            frame.stroke(
                &Path::circle(Point::new(cx, cy), radius),
                canvas::Stroke::default()
                    .with_width(1.0)
                    .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.18)),
            );
        }

        frame.stroke(
            &Path::rectangle(
                Point::new(8.0, 8.0),
                Size::new(
                    (bounds.width - 16.0).max(1.0),
                    (bounds.height - 16.0).max(1.0),
                ),
            ),
            canvas::Stroke::default()
                .with_width(1.0)
                .with_color(BORDER_SUBTLE),
        );

        vec![frame.into_geometry()]
    }
}

fn toolbar_button<'a>(label: &'a str, bg_color: Color, msg: Message) -> Element<'a, Message> {
    button(text(label).size(12).color(FG_TEXT))
        .padding([3, 10])
        .style(move |_theme, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => BG_HOVER,
                _ => bg_color,
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: FG_TEXT,
                border: Border {
                    color: BORDER_SUBTLE,
                    width: 1.0,
                    radius: 2.0.into(),
                },
                ..button::Style::default()
            }
        })
        .on_press(msg)
        .into()
}

fn device_button<'a>(
    name: &str,
    sub: &str,
    playing: bool,
    active: bool,
    msg: Message,
) -> Element<'a, Message> {
    let sub_color = if playing {
        Color::from_rgb(0.45, 0.85, 0.58)
    } else {
        FG_MUTED
    };
    button(
        column![
            text(name.to_owned()).size(12).color(FG_TEXT),
            text(sub.to_owned()).size(10).color(sub_color),
        ]
        .spacing(1),
    )
    .width(Length::Fill)
    .padding([5, 10])
    .style(move |_theme, status| {
        let bg = if active {
            BG_SELECTED
        } else {
            match status {
                button::Status::Hovered | button::Status::Pressed => BG_HOVER,
                _ => Color::TRANSPARENT,
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: FG_TEXT,
            border: Border {
                radius: 2.0.into(),
                ..Border::default()
            },
            ..button::Style::default()
        }
    })
    .on_press(msg)
    .into()
}

fn sidebar_button<'a>(label: &str, active: bool, msg: Message) -> Element<'a, Message> {
    button(text(label.to_owned()).size(12).color(FG_TEXT))
        .width(Length::Fill)
        .padding([4, 10])
        .style(move |_theme, status| {
            let bg = if active {
                BG_SELECTED
            } else {
                match status {
                    button::Status::Hovered | button::Status::Pressed => BG_HOVER,
                    _ => Color::TRANSPARENT,
                }
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: FG_TEXT,
                border: Border {
                    radius: 2.0.into(),
                    ..Border::default()
                },
                ..button::Style::default()
            }
        })
        .on_press(msg)
        .into()
}

fn fast_exit() -> Task<Message> {
    #[cfg(not(test))]
    {
        klar_rgb_core::diag::info("clean exit");
        std::process::exit(0);
    }
    #[cfg(test)]
    iced::exit()
}

/// Launch the cross-platform `iced` GUI frontend.
pub fn run(cfg: GuiConfig) -> iced::Result {
    let icon = window::icon::from_rgba(ICON_RGBA_64.to_vec(), 64, 64).ok();
    let visible = !cfg.start_minimized;
    iced::application(GuiApp::title, GuiApp::update, GuiApp::view)
        .subscription(GuiApp::subscription)
        .theme(|_| Theme::Dark)
        .window(window::Settings {
            icon,
            visible,
            exit_on_close_request: false,
            ..window::Settings::default()
        })
        .run_with(move || GuiApp::new(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn gui_seeds_starter_scripts_and_ticks_multiple_slots_independently() {
        let dir = TempDir::new().unwrap();
        let (mut app, _task) = GuiApp::new(GuiConfig {
            scripts_dir: dir.path().to_path_buf(),
            initial_script: None,
            dry_run: true,
            led_count: 10,
            start_minimized: false,
        });
        assert!(!app.scripts.is_empty());
        assert!(app.active_slot().script_error.is_none());
        let expected_gen = app.active_slot().tick_gen;
        let _ = app.update(Message::Tick {
            slot_idx: 0,
            expected_gen,
        });
        assert_eq!(app.active_slot().preview.len(), 10);
    }

    #[test]
    fn gui_persists_and_restores_script_led_count_and_play_state() {
        let dir = TempDir::new().unwrap();
        let scripts_dir = dir.path().join("scripts");

        // Session 1: change script, LED count, and pause
        let chosen_script = {
            let (mut app, _task) = GuiApp::new(GuiConfig {
                scripts_dir: scripts_dir.clone(),
                initial_script: None,
                dry_run: true,
                led_count: 10,
                start_minimized: false,
            });
            let target = app.scripts.last().unwrap().clone();
            let _ = app.update(Message::SelectScript(target.clone()));
            let _ = app.update(Message::ChangeLedCount(7)); // 10 -> 17
            let _ = app.update(Message::TogglePlay); // true -> false
            assert!(!app.active_slot().playing);
            assert_eq!(app.active_slot().led_count, 17);
            target
        };

        // Session 2: reopen and verify restoration from state.json
        let (app2, _task2) = GuiApp::new(GuiConfig {
            scripts_dir,
            initial_script: None,
            dry_run: true,
            led_count: 10,
            start_minimized: false,
        });
        assert_eq!(app2.active_slot().script_path, Some(chosen_script));
        assert_eq!(app2.active_slot().led_count, 17);
        assert!(!app2.active_slot().playing);
    }

    #[test]
    fn gui_saves_switches_and_deletes_profiles() {
        let dir = TempDir::new().unwrap();
        let scripts_dir = dir.path().join("scripts");
        let (mut app, _task) = GuiApp::new(GuiConfig {
            scripts_dir,
            initial_script: None,
            dry_run: true,
            led_count: 10,
            start_minimized: false,
        });
        let first = app.scripts.first().unwrap().clone();
        let last = app.scripts.last().unwrap().clone();

        // Save Profile A with first script & 12 LEDs
        let _ = app.update(Message::SelectScript(first.clone()));
        let _ = app.update(Message::ChangeLedCount(2)); // 10 -> 12
        let _ = app.update(Message::ProfileNameChanged("Work".to_owned()));
        let _ = app.update(Message::SaveProfile);

        // Save Profile B with last script & 20 LEDs
        let _ = app.update(Message::SelectScript(last.clone()));
        let _ = app.update(Message::ChangeLedCount(8)); // 12 -> 20
        let _ = app.update(Message::ProfileNameChanged("Gaming".to_owned()));
        let _ = app.update(Message::SaveProfile);
        assert_eq!(app.active_slot().led_count, 20);

        // Switch back to Work -> restores first script & 12 LEDs
        let _ = app.update(Message::ApplyProfile("Work".to_owned()));
        assert_eq!(app.active_slot().script_path, Some(first));
        assert_eq!(app.active_slot().led_count, 12);
        assert_eq!(app.persisted.active_profile.as_deref(), Some("Work"));

        // Delete Work
        let _ = app.update(Message::DeleteProfile("Work".to_owned()));
        assert_eq!(app.persisted.profile_names(), vec!["Gaming".to_owned()]);
    }
}
