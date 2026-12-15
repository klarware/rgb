mod autostart;
mod tray;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use iced::event::{self, Event};
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::canvas::{self, Geometry, Path, Program};
use iced::widget::{
    button, column, container, horizontal_rule, horizontal_space, row, scrollable, text,
    text_editor, text_input, vertical_rule,
};
use iced::{
    Alignment, Background, Border, Color, Element, Font, Length, Point, Rectangle, Renderer, Size,
    Subscription, Task, Theme, mouse, time, window,
};
use klar_rgb_core::{
    DaemonConfig, DaemonServer, DaemonSnapshot, DeviceSlotView, Rgb, RpcClient, RpcRequest,
    RpcResponse, list_scripts, parse_hhmm,
};
use tray::{SystemTray, TrayEvent};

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
pub struct GuiClientConfig {
    pub client: RpcClient,
    pub scripts_dir: PathBuf,
}

/// Run the headless system-tray daemon (zero `iced` / `wgpu` GPU memory loaded).
/// Spawns the `wgpu` GUI client process on demand when the user clicks the tray icon.
pub fn run_tray_daemon(cfg: DaemonConfig) -> Result<(), String> {
    let scripts_dir = cfg.scripts_dir.clone();
    let server = DaemonServer::start(cfg).map_err(|e| e.to_string())?;
    let tray = SystemTray::spawn();
    let mut autostart_enabled = autostart::is_enabled();
    let mut last_menu: Option<(Vec<String>, Option<String>, bool)> = None;
    let mut gui_child: Option<std::process::Child> = None;
    let mut last_gui_launch: Option<Instant> = None;

    klar_rgb_core::diag::info(&format!(
        "tray daemon started: addr={}, tray={}, autostart={}",
        server.addr(),
        tray.is_some(),
        autostart_enabled
    ));

    while !server.is_stopped() {
        // Reap GUI child if it exited
        if let Some(ref mut child) = gui_child
            && child.try_wait().ok().flatten().is_some()
        {
            gui_child = None;
        }
        autostart_enabled = autostart::is_enabled();

        if let Some(ref t) = tray {
            let (profiles, active) = server.profiles_and_active();
            let menu_state = (profiles, active, autostart_enabled);
            if last_menu.as_ref() != Some(&menu_state) {
                t.set_menu_state(menu_state.0.clone(), menu_state.1.clone(), menu_state.2);
                last_menu = Some(menu_state);
            }
            while let Some(evt) = t.poll_event() {
                match evt {
                    TrayEvent::Show => {
                        if gui_child.is_some()
                            || last_gui_launch
                                .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
                        {
                            klar_rgb_core::diag::info("tray: GUI client already open");
                            continue;
                        }
                        klar_rgb_core::diag::info("tray: launching GUI client");
                        last_gui_launch = Some(Instant::now());
                        if let Ok(exe) = std::env::current_exe() {
                            let mut cmd = Command::new(exe);
                            cmd.arg("--scripts-dir").arg(&scripts_dir);
                            if let Ok(child) = cmd.spawn() {
                                gui_child = Some(child);
                            }
                        }
                    }
                    TrayEvent::SwitchProfile(name) => {
                        server.apply_profile(&name, "tray");
                    }
                    TrayEvent::ToggleAutostart => {
                        let target = !autostart_enabled;
                        match autostart::set_enabled(target) {
                            Ok(()) => {
                                autostart_enabled = target;
                                klar_rgb_core::diag::info(&format!(
                                    "tray: autostart set to {target}"
                                ));
                            }
                            Err(e) => {
                                klar_rgb_core::diag::error(&format!(
                                    "tray: autostart toggle failed: {e}"
                                ));
                            }
                        }
                    }
                    TrayEvent::DisplaySleep(asleep) => {
                        server.set_display_asleep(asleep);
                    }
                    TrayEvent::Quit => {
                        klar_rgb_core::diag::info("tray: quit requested");
                        server.request_stop();
                        break;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }

    if let Some(ref t) = tray {
        t.shutdown();
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum Message {
    PreviewTick,
    SnapshotReceived(Result<DaemonSnapshot, String>),
    SelectScript(PathBuf),
    NewScript,
    RescanDevices,
    SelectDevice(String),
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
    CloseGuiToTray,
    QuitAll,
}

struct GuiApp {
    client: RpcClient,
    scripts_dir: PathBuf,
    scripts: Vec<PathBuf>,
    snap: DaemonSnapshot,
    editor_content: text_editor::Content,
    loaded_script_path: Option<PathBuf>,
    dirty: bool,
    status_override: Option<String>,
    autostart_enabled: bool,
    profile_name_input: String,
    schedule_time_input: String,
    poll_in_flight: bool,
    consecutive_rpc_errors: u32,
}

impl GuiApp {
    fn new(cfg: GuiClientConfig) -> (Self, Task<Message>) {
        let scripts = list_scripts(&cfg.scripts_dir);
        let snap = match cfg.client.call(&RpcRequest::GetSnapshot) {
            Ok(RpcResponse::Snapshot(s)) => s,
            Ok(RpcResponse::Err { message }) => fallback_snapshot(&cfg.scripts_dir, message),
            Ok(RpcResponse::Pong) => {
                fallback_snapshot(&cfg.scripts_dir, "Unexpected daemon response".to_owned())
            }
            Err(e) => fallback_snapshot(&cfg.scripts_dir, format!("Daemon unreachable: {e}")),
        };

        let mut app = Self {
            client: cfg.client,
            scripts_dir: cfg.scripts_dir,
            scripts,
            snap,
            editor_content: text_editor::Content::new(),
            loaded_script_path: None,
            dirty: false,
            status_override: None,
            autostart_enabled: autostart::is_enabled(),
            profile_name_input: String::new(),
            schedule_time_input: String::new(),
            poll_in_flight: false,
            consecutive_rpc_errors: 0,
        };
        app.sync_editor_to_selected(true);
        (app, Task::none())
    }

    fn active_slot(&self) -> Option<&DeviceSlotView> {
        if let Some(ref id) = self.snap.selected_device_id
            && let Some(slot) = self.snap.slots.iter().find(|s| &s.id == id)
        {
            return Some(slot);
        }
        self.snap.slots.first()
    }

    fn active_device_id(&self) -> Option<String> {
        self.active_slot().map(|s| s.id.clone())
    }

    fn send_rpc(&mut self, req: RpcRequest) {
        self.status_override = None;
        match self.client.call(&req) {
            Ok(RpcResponse::Snapshot(s)) => {
                self.snap = s;
                self.sync_editor_to_selected(false);
            }
            Ok(RpcResponse::Err { message }) => {
                self.status_override = Some(message);
            }
            Ok(RpcResponse::Pong) => {}
            Err(e) => {
                self.status_override = Some(format!("Daemon RPC error: {e}"));
            }
        }
    }

    fn sync_editor_to_selected(&mut self, force: bool) {
        if self.dirty && !force {
            return;
        }
        let target_path = self.active_slot().and_then(|s| s.script_path.clone());
        if !force && target_path == self.loaded_script_path {
            return;
        }
        self.dirty = false;
        self.loaded_script_path = target_path.clone();
        if let Some(ref path) = target_path
            && let Ok(src) = fs::read_to_string(path)
        {
            self.editor_content = text_editor::Content::with_text(&src);
        } else {
            self.editor_content = text_editor::Content::new();
        }
    }

    fn title(&self) -> String {
        let Some(slot) = self.active_slot() else {
            return "Klar RGB".to_owned();
        };
        let script = if self.dirty {
            self.loaded_script_path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| slot.script_label())
        } else {
            slot.script_label()
        };
        let star = if self.dirty { "*" } else { "" };
        format!("{star}{script} ({}) — Klar RGB", slot.name)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::PreviewTick => {
                if self.poll_in_flight {
                    return Task::none();
                }
                self.poll_in_flight = true;
                let client = self.client.clone();
                return Task::perform(
                    async move {
                        match client
                            .call_with_timeout(&RpcRequest::GetSnapshot, Duration::from_millis(400))
                        {
                            Ok(RpcResponse::Snapshot(s)) => Ok(s),
                            Ok(RpcResponse::Err { message }) => Err(message),
                            Ok(RpcResponse::Pong) => Err("unexpected pong".to_owned()),
                            Err(e) => Err(e.to_string()),
                        }
                    },
                    Message::SnapshotReceived,
                );
            }
            Message::SnapshotReceived(res) => {
                self.poll_in_flight = false;
                match res {
                    Ok(s) => {
                        self.consecutive_rpc_errors = 0;
                        self.snap = s;
                        self.sync_editor_to_selected(false);
                    }
                    Err(e) => {
                        self.consecutive_rpc_errors = self.consecutive_rpc_errors.saturating_add(1);
                        self.status_override = Some(format!("Daemon disconnected: {e}"));
                        // If daemon was shut down (e.g. Quit from tray), close GUI cleanly instead of hanging
                        if self.consecutive_rpc_errors >= 3 {
                            return fast_exit();
                        }
                    }
                }
            }
            Message::SelectScript(path) => {
                if let Some(device_id) = self.active_device_id() {
                    self.dirty = false;
                    self.loaded_script_path = None;
                    self.send_rpc(RpcRequest::SelectScript { device_id, path });
                    self.sync_editor_to_selected(true);
                }
            }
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
                    self.status_override = Some(format!("Create failed: {e}"));
                } else {
                    self.scripts = list_scripts(&self.scripts_dir);
                    return self.update(Message::SelectScript(path));
                }
            }
            Message::RescanDevices => {
                self.scripts = list_scripts(&self.scripts_dir);
                self.send_rpc(RpcRequest::RescanDevices);
            }
            Message::SelectDevice(device_id) => {
                self.dirty = false;
                self.loaded_script_path = None;
                self.send_rpc(RpcRequest::SelectDevice { device_id });
                self.sync_editor_to_selected(true);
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
                // Always save back to the file that was actually loaded into the editor
                // (never overwrite a different script if a schedule/tray profile switch occurred!)
                let target_path = self
                    .loaded_script_path
                    .clone()
                    .or_else(|| self.active_slot().and_then(|s| s.script_path.clone()));
                if let Some(path) = target_path {
                    if let Err(e) = fs::write(&path, &src) {
                        self.status_override = Some(format!("Save failed: {e}"));
                        return Task::none();
                    }
                    self.dirty = false;
                    self.send_rpc(RpcRequest::ReloadScript { path });
                }
            }
            Message::TogglePlay => {
                if let Some(slot) = self.active_slot() {
                    let device_id = slot.id.clone();
                    let playing = !slot.playing;
                    self.send_rpc(RpcRequest::SetPlaying { device_id, playing });
                }
            }
            Message::ChangeLedCount(delta) => {
                if let Some(slot) = self.active_slot() {
                    let device_id = slot.id.clone();
                    let count = (slot.led_count as isize + delta).clamp(1, 120) as usize;
                    self.send_rpc(RpcRequest::SetLedCount { device_id, count });
                }
            }
            Message::ProfileNameChanged(s) => {
                self.profile_name_input = s;
            }
            Message::SaveProfile => {
                let name = self.profile_name_input.trim().to_owned();
                if !name.is_empty() {
                    self.profile_name_input.clear();
                    self.send_rpc(RpcRequest::SaveProfile { name });
                }
            }
            Message::ApplyProfile(name) => {
                self.dirty = false;
                self.loaded_script_path = None;
                self.send_rpc(RpcRequest::ApplyProfile { name });
                self.sync_editor_to_selected(true);
            }
            Message::DeleteProfile(name) => {
                self.send_rpc(RpcRequest::DeleteProfile { name });
            }
            Message::ScheduleTimeChanged(s) => {
                self.schedule_time_input = s;
            }
            Message::AddSchedule => {
                let Some((hour, minute)) = parse_hhmm(&self.schedule_time_input) else {
                    self.status_override = Some("Enter time as HH:MM (24h, e.g. 23:00)".to_owned());
                    return Task::none();
                };
                let Some(profile) = self.snap.active_profile.clone() else {
                    self.status_override = Some("Select or save a profile first".to_owned());
                    return Task::none();
                };
                self.schedule_time_input.clear();
                self.send_rpc(RpcRequest::AddSchedule {
                    hour,
                    minute,
                    profile,
                });
            }
            Message::RemoveSchedule(index) => {
                self.send_rpc(RpcRequest::RemoveSchedule { index });
            }
            Message::ToggleAutostart => {
                let target = !self.autostart_enabled;
                match autostart::set_enabled(target) {
                    Ok(()) => {
                        self.autostart_enabled = target;
                        klar_rgb_core::diag::info(&format!("gui: autostart set to {target}"));
                        self.status_override = Some(if target {
                            "Auto-start with Windows enabled (starts in tray)".to_owned()
                        } else {
                            "Auto-start with Windows disabled".to_owned()
                        });
                    }
                    Err(e) => {
                        klar_rgb_core::diag::error(&format!("gui: autostart toggle failed: {e}"));
                        self.status_override = Some(format!("Auto-start error: {e}"));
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
                        return self.update(Message::QuitAll);
                    }
                }
                if matches!(key, Key::Named(Named::F5)) {
                    return self.update(Message::SaveAndReload);
                }
            }
            Message::CloseGuiToTray => {
                // Close ONLY the GUI client process — daemon keeps running in tray at ~5 MB RAM!
                return fast_exit();
            }
            Message::QuitAll => {
                let _ = self.client.call(&RpcRequest::Shutdown);
                return fast_exit();
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        let preview_tick = time::every(Duration::from_millis(40)).map(|_| Message::PreviewTick);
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
        let close = window::close_requests().map(|_| Message::CloseGuiToTray);
        Subscription::batch([preview_tick, keys, close])
    }

    fn view(&self) -> Element<'_, Message> {
        let Some(slot) = self.active_slot() else {
            return container(text("Connecting to Klar RGB daemon...").color(FG_TEXT))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(|_theme| container::Style {
                    background: Some(Background::Color(BG_CHROME)),
                    ..container::Style::default()
                })
                .into();
        };

        let play_label = if slot.playing { "Pause" } else { "Play" };
        let play_bg = if slot.playing { BG_OK } else { BG_SELECTED };
        let pace_label = if !slot.playing {
            "Paused".to_owned()
        } else {
            match slot.last_interval_ms {
                Some(ms) if ms > 0 => format!("{:.0} FPS", (1000.0 / ms as f64).round()),
                _ => "Static".to_owned(),
            }
        };

        let status_text = self
            .status_override
            .as_deref()
            .or(slot.hid_error.as_deref())
            .unwrap_or(&self.snap.status_msg);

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
                text(status_text).size(11).color(FG_MUTED),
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
                toolbar_button("Tray", BG_CHROME, Message::CloseGuiToTray),
            ]
            .spacing(6)
            .padding([5, 10]),
        )
        .width(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(BG_CHROME)),
            ..container::Style::default()
        });

        let preview_bar = container(
            canvas::Canvas::new(LedPreviewCanvas {
                leds: slot.preview_rgb(),
            })
            .width(Length::Fill)
            .height(Length::Fixed(72.0)),
        )
        .width(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.08, 0.085, 0.095))),
            ..container::Style::default()
        });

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
        for s in &self.snap.slots {
            let active = Some(&s.id) == self.snap.selected_device_id.as_ref();
            let dot = if s.playing { "●" } else { "○" };
            let sub = format!("{dot} {}", s.script_label());
            sidebar_items.push(device_button(
                &s.name,
                &sub,
                s.playing,
                active,
                Message::SelectDevice(s.id.clone()),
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
        for name in &self.snap.profiles {
            let active = self.snap.active_profile.as_deref() == Some(name.as_str());
            sidebar_items.push(
                row![
                    sidebar_button(name, active, Message::ApplyProfile(name.clone())),
                    toolbar_button("×", BG_SIDEBAR, Message::DeleteProfile(name.clone())),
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
        for (idx, sched) in self.snap.schedules.iter().enumerate() {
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

        let running_count = self.snap.slots.iter().filter(|s| s.playing).count();
        let dir_str = self.scripts_dir.display().to_string();
        let status_bar = container(
            row![
                text(format!("Scripts: {dir_str}")).size(11).color(FG_MUTED),
                horizontal_space(),
                text(format!(
                    "Daemon RPC: {}  |  Active: {running_count}/{}  |  Editing: {}",
                    self.client.addr(),
                    self.snap.slots.len(),
                    slot.name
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

        container(
            column![
                toolbar,
                horizontal_rule(1),
                preview_bar,
                horizontal_rule(1),
                body,
                horizontal_rule(1),
                status_bar,
            ]
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(BG_CHROME)),
            ..container::Style::default()
        })
        .into()
    }
}

struct LedPreviewCanvas {
    leds: Vec<Rgb>,
}

impl Program<Message> for LedPreviewCanvas {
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
        let n = self.leds.len();
        if n == 0 {
            return vec![frame.into_geometry()];
        }
        let pad_x = 24.0_f32;
        let usable_w = (bounds.width - pad_x * 2.0).max(1.0);
        let step = usable_w / n as f32;
        let radius = (step * 0.36).clamp(5.0, 16.0);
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

fn fallback_snapshot(scripts_dir: &std::path::Path, msg: String) -> DaemonSnapshot {
    DaemonSnapshot {
        scripts_dir: scripts_dir.to_path_buf(),
        dry_run_only: true,
        selected_device_id: None,
        active_profile: None,
        profiles: Vec::new(),
        schedules: Vec::new(),
        slots: Vec::new(),
        status_msg: msg,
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
                    radius: 3.0.into(),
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
            text(name.to_owned()).size(11).color(FG_TEXT),
            text(sub.to_owned()).size(10).color(sub_color),
        ]
        .spacing(1),
    )
    .width(Length::Fill)
    .padding([4, 8])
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
        klar_rgb_core::diag::info("gui client exit");
        std::process::exit(0);
    }
    #[cfg(test)]
    iced::exit()
}

/// Launch the on-demand `wgpu` GUI client connected to the running daemon over localhost RPC.
pub fn run_gui_client(cfg: GuiClientConfig) -> iced::Result {
    let icon = window::icon::from_rgba(ICON_RGBA_64.to_vec(), 64, 64).ok();
    iced::application(GuiApp::title, GuiApp::update, GuiApp::view)
        .subscription(GuiApp::subscription)
        .theme(|_| Theme::Dark)
        .window(window::Settings {
            icon,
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
    fn gui_client_controls_daemon_profiles_and_scripts_over_rpc() {
        let dir = TempDir::new().unwrap();
        let scripts_dir = dir.path().join("scripts");
        let server = DaemonServer::start(DaemonConfig {
            scripts_dir: scripts_dir.clone(),
            dry_run: true,
            led_count: 10,
        })
        .unwrap();

        let (mut app, _task) = GuiApp::new(GuiClientConfig {
            client: RpcClient::new(server.addr()),
            scripts_dir,
        });
        assert!(!app.scripts.is_empty());
        assert_eq!(app.active_slot().unwrap().led_count, 10);

        // Save Profile A with 12 LEDs
        let first = app.scripts.first().unwrap().clone();
        let last = app.scripts.last().unwrap().clone();
        let _ = app.update(Message::SelectScript(first.clone()));
        let _ = app.update(Message::ChangeLedCount(2));
        let _ = app.update(Message::ProfileNameChanged("Work".to_owned()));
        let _ = app.update(Message::SaveProfile);

        // Save Profile B with 20 LEDs
        let _ = app.update(Message::SelectScript(last));
        let _ = app.update(Message::ChangeLedCount(8));
        let _ = app.update(Message::ProfileNameChanged("Gaming".to_owned()));
        let _ = app.update(Message::SaveProfile);
        assert_eq!(app.active_slot().unwrap().led_count, 20);

        // Switch back to Work over RPC
        let _ = app.update(Message::ApplyProfile("Work".to_owned()));
        assert_eq!(app.active_slot().unwrap().script_path, Some(first));
        assert_eq!(app.active_slot().unwrap().led_count, 12);
        assert_eq!(app.snap.active_profile.as_deref(), Some("Work"));

        // Delete Work
        let _ = app.update(Message::DeleteProfile("Work".to_owned()));
        assert_eq!(app.snap.profiles, vec!["Gaming".to_owned()]);
    }

    #[test]
    fn dirty_editor_saves_to_loaded_script_even_after_external_profile_switch() {
        let dir = TempDir::new().unwrap();
        let scripts_dir = dir.path().join("scripts");
        let server = DaemonServer::start(DaemonConfig {
            scripts_dir: scripts_dir.clone(),
            dry_run: true,
            led_count: 10,
        })
        .unwrap();

        let (mut app, _task) = GuiApp::new(GuiClientConfig {
            client: RpcClient::new(server.addr()),
            scripts_dir,
        });
        let script_a = app.scripts.first().unwrap().clone();
        let script_b = app.scripts.last().unwrap().clone();
        let orig_b = fs::read_to_string(&script_b).unwrap();

        // Save profile B pointing to script_b
        let _ = app.update(Message::SelectScript(script_b.clone()));
        let _ = app.update(Message::ProfileNameChanged("ProfB".to_owned()));
        let _ = app.update(Message::SaveProfile);

        // Switch to script_a and make a dirty edit in the editor
        let _ = app.update(Message::SelectScript(script_a.clone()));
        app.editor_content =
            text_editor::Content::with_text("// edited A\nfn tick(t, leds) { 0.0 }\n");
        app.dirty = true;

        // External profile switch from tray/schedule changes daemon active script to script_b
        server.apply_profile("ProfB", "schedule");
        let RpcResponse::Snapshot(snap) = app.client.call(&RpcRequest::GetSnapshot).unwrap() else {
            panic!("expected snapshot");
        };
        let _ = app.update(Message::SnapshotReceived(Ok(snap)));

        // Ctrl+S must write to script_a (loaded_script_path), NEVER overwrite script_b!
        let _ = app.update(Message::SaveAndReload);
        assert!(
            fs::read_to_string(&script_a)
                .unwrap()
                .contains("// edited A")
        );
        assert_eq!(fs::read_to_string(&script_b).unwrap(), orig_b);
    }
}
