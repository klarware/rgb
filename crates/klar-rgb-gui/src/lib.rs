use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use iced::event::{self, Event};
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::canvas::{self, Geometry, Path, Program};
use iced::widget::{
    button, column, container, horizontal_rule, horizontal_space, row, scrollable, text,
    text_editor, vertical_rule,
};
use iced::{
    Background, Border, Color, Element, Font, Length, Point, Rectangle, Renderer, Size,
    Subscription, Task, Theme, mouse, time, window,
};
use klar_rgb_core::{
    AsyncRgbWorker, DeviceInfo, DeviceKind, DryRunDevice, LedStrip, Rgb, RgbOutput, ScriptRunner,
    ensure_scripts_dir, list_hid_devices, list_scripts, open_device,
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
}

#[derive(Debug, Clone)]
enum Message {
    Tick(u64),
    CheckHotReload,
    SelectScript(PathBuf),
    NewScript,
    RescanDevices,
    SelectDevice(usize),
    EditorAction(text_editor::Action),
    SaveAndReload,
    TogglePlay,
    ChangeLedCount(isize),
    KeyEvent {
        key: Key,
        modified_key: Key,
        modifiers: Modifiers,
    },
    ExitApp,
}

struct GuiApp {
    scripts_dir: PathBuf,
    scripts: Vec<PathBuf>,
    active_script: Option<PathBuf>,
    active_mtime: Option<SystemTime>,
    editor_content: text_editor::Content,
    dirty: bool,
    runner: Option<ScriptRunner>,
    script_error: Option<String>,
    devices: Vec<DeviceInfo>,
    selected_device_idx: usize,
    worker: AsyncRgbWorker,
    strip: LedStrip,
    preview: Vec<Rgb>,
    led_count: usize,
    last_interval: Option<Duration>,
    tick_gen: u64,
    playing: bool,
    start_time: Instant,
    status_msg: String,
}

impl GuiApp {
    fn new(cfg: GuiConfig) -> (Self, Task<Message>) {
        let led_count = cfg.led_count.clamp(1, 120);
        let scripts = ensure_scripts_dir(&cfg.scripts_dir).unwrap_or_default();

        let mut devices = vec![DeviceInfo {
            id: "dry-run".to_owned(),
            name: "Dry Run (Preview Only)".to_owned(),
            kind: DeviceKind::DryRun,
            vid: 0,
            pid: 0,
            default_led_count: led_count,
            is_dry_run: true,
        }];
        devices.extend(list_hid_devices());

        let (selected_device_idx, output, status_msg): (usize, Box<dyn RgbOutput>, String) =
            if !cfg.dry_run && devices.len() > 1 {
                let d = &devices[1];
                match open_device(d) {
                    Ok(dev) => (1, dev, format!("Connected: {}", d.name)),
                    Err(e) => (
                        0,
                        Box::new(DryRunDevice::new(led_count)),
                        format!("Dry Run (device open failed: {e})"),
                    ),
                }
            } else {
                (
                    0,
                    Box::new(DryRunDevice::new(led_count)),
                    "Dry Run mode".to_owned(),
                )
            };

        let mut app = Self {
            scripts_dir: cfg.scripts_dir,
            scripts,
            active_script: None,
            active_mtime: None,
            editor_content: text_editor::Content::new(),
            dirty: false,
            runner: None,
            script_error: None,
            devices,
            selected_device_idx,
            worker: AsyncRgbWorker::spawn(output),
            strip: LedStrip::new(led_count),
            preview: vec![Rgb::BLACK; led_count],
            led_count,
            last_interval: None,
            tick_gen: 0,
            playing: true,
            start_time: Instant::now(),
            status_msg,
        };

        let initial = cfg
            .initial_script
            .filter(|p| p.is_file())
            .or_else(|| app.scripts.first().cloned());
        let task = if let Some(path) = initial {
            app.load_script_from_disk(path)
        } else {
            Task::none()
        };
        (app, task)
    }

    fn title(&self) -> String {
        match self
            .active_script
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
        {
            Some(name) if self.dirty => format!("*{name} — Klar RGB"),
            Some(name) => format!("{name} — Klar RGB"),
            None => "Klar RGB".to_owned(),
        }
    }

    fn load_script_from_disk(&mut self, path: PathBuf) -> Task<Message> {
        match fs::read_to_string(&path) {
            Ok(src) => {
                self.active_mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
                self.active_script = Some(path);
                self.editor_content = text_editor::Content::with_text(&src);
                self.dirty = false;
                self.compile_source(&src)
            }
            Err(e) => {
                self.script_error = Some(format!("Failed to read script: {e}"));
                Task::none()
            }
        }
    }

    fn compile_source(&mut self, src: &str) -> Task<Message> {
        match ScriptRunner::compile(src) {
            Ok(runner) => {
                self.runner = Some(runner);
                self.script_error = None;
                self.tick_gen = self.tick_gen.wrapping_add(1);
                self.run_tick_and_schedule()
            }
            Err(e) => {
                self.script_error = Some(e.to_string());
                Task::none()
            }
        }
    }

    fn run_tick_and_schedule(&mut self) -> Task<Message> {
        let Some(ref runner) = self.runner else {
            return Task::none();
        };
        let t = self.start_time.elapsed().as_secs_f64();
        match runner.tick(t, &self.strip) {
            Ok(next_delay) => {
                self.last_interval = next_delay;
                self.preview = self.strip.snapshot();
                self.worker.send(self.preview.clone());
                if let Some(err) = self.worker.last_error() {
                    self.status_msg = format!("HID write error: {err}");
                }
                if self.playing
                    && let Some(delay) = next_delay
                {
                    let expected_gen = self.tick_gen;
                    return Task::perform(
                        async move {
                            tokio::time::sleep(delay).await;
                        },
                        move |_| Message::Tick(expected_gen),
                    );
                }
                Task::none()
            }
            Err(e) => {
                self.script_error = Some(e.to_string());
                Task::none()
            }
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick(expected_gen) => {
                if self.playing && expected_gen == self.tick_gen {
                    return self.run_tick_and_schedule();
                }
            }
            Message::CheckHotReload => {
                if !self.dirty
                    && let Some(ref path) = self.active_script
                    && let Ok(mtime) = fs::metadata(path).and_then(|m| m.modified())
                    && self.active_mtime != Some(mtime)
                {
                    let p = path.clone();
                    self.status_msg = "Hot-reloaded from disk".to_owned();
                    return self.load_script_from_disk(p);
                }
            }
            Message::SelectScript(path) => {
                self.status_msg = "Loaded script".to_owned();
                return self.load_script_from_disk(path);
            }
            Message::NewScript => {
                let mut idx = 1usize;
                let path = loop {
                    let candidate = self.scripts_dir.join(format!("custom_{idx}.rhai"));
                    if !candidate.exists() {
                        break candidate;
                    }
                    idx += 1;
                };
                let template = "// Custom Klar RGB script\n// Return seconds until next tick (or 0.0 for static)\nfn tick(t, leds) {\n    let n = leds.len();\n    for i in 0..n {\n        leds.set_hsv(i, (t * 45.0 + i * 10.0) % 360.0, 1.0, 0.7);\n    }\n    1.0 / 30.0\n}\n";
                if let Err(e) = fs::write(&path, template) {
                    self.status_msg = format!("Create failed: {e}");
                } else {
                    self.scripts = list_scripts(&self.scripts_dir);
                    self.status_msg = "Created new script".to_owned();
                    return self.load_script_from_disk(path);
                }
            }
            Message::RescanDevices => {
                let current_id = self
                    .devices
                    .get(self.selected_device_idx)
                    .map(|d| d.id.clone());
                let mut devices = vec![DeviceInfo {
                    id: "dry-run".to_owned(),
                    name: "Dry Run (Preview Only)".to_owned(),
                    kind: DeviceKind::DryRun,
                    vid: 0,
                    pid: 0,
                    default_led_count: self.led_count,
                    is_dry_run: true,
                }];
                devices.extend(list_hid_devices());
                self.devices = devices;
                self.selected_device_idx = current_id
                    .and_then(|id| self.devices.iter().position(|d| d.id == id))
                    .unwrap_or(0);
                self.scripts = list_scripts(&self.scripts_dir);
                self.status_msg = format!("Found {} HID device(s)", self.devices.len() - 1);
            }
            Message::SelectDevice(idx) => {
                if let Some(dev) = self.devices.get(idx).cloned() {
                    match open_device(&dev) {
                        Ok(hid) => {
                            self.selected_device_idx = idx;
                            self.led_count = dev.default_led_count.clamp(1, 120);
                            self.strip.resize(self.led_count);
                            self.preview.resize(self.led_count, Rgb::BLACK);
                            self.worker = AsyncRgbWorker::spawn(hid);
                            self.status_msg = if dev.is_dry_run {
                                "Switched to Dry Run".to_owned()
                            } else {
                                format!("Connected: {}", dev.name)
                            };
                            self.tick_gen = self.tick_gen.wrapping_add(1);
                            return self.run_tick_and_schedule();
                        }
                        Err(e) => {
                            self.status_msg = format!("Open failed: {e}");
                        }
                    }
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
                if let Some(ref path) = self.active_script {
                    match fs::write(path, &src) {
                        Ok(()) => {
                            self.active_mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
                            self.dirty = false;
                            let task = self.compile_source(&src);
                            if self.script_error.is_none() {
                                self.status_msg = "Saved & reloaded".to_owned();
                            }
                            return task;
                        }
                        Err(e) => {
                            self.status_msg = format!("Save failed: {e}");
                        }
                    }
                } else {
                    return self.compile_source(&src);
                }
            }
            Message::TogglePlay => {
                self.playing = !self.playing;
                self.tick_gen = self.tick_gen.wrapping_add(1);
                if self.playing {
                    self.status_msg = "Running".to_owned();
                    return self.run_tick_and_schedule();
                } else {
                    self.status_msg = "Paused".to_owned();
                }
            }
            Message::ChangeLedCount(delta) => {
                let next = (self.led_count as isize + delta).clamp(1, 120) as usize;
                self.led_count = next;
                self.strip.resize(next);
                self.preview.resize(next, Rgb::BLACK);
                self.tick_gen = self.tick_gen.wrapping_add(1);
                return self.run_tick_and_schedule();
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
            Message::ExitApp => return fast_exit(),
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
        let close = window::close_requests().map(|_| Message::ExitApp);
        Subscription::batch([hot_reload, keys, close])
    }

    fn view(&self) -> Element<'_, Message> {
        let play_label = if self.playing { "Pause" } else { "Play" };
        let play_bg = if self.playing { BG_OK } else { BG_SELECTED };
        let pace_label = match self.last_interval {
            Some(d) if d.as_secs_f64() > 0.0 => {
                format!("{:.0} FPS", (1.0 / d.as_secs_f64()).round())
            }
            _ => "Static".to_owned(),
        };

        let toolbar = container(
            row![
                toolbar_button(play_label, play_bg, Message::TogglePlay),
                toolbar_button("Save & Run (Ctrl+S)", BG_SELECTED, Message::SaveAndReload),
                text("LEDs:").size(12).color(FG_MUTED),
                toolbar_button("-", BG_CHROME, Message::ChangeLedCount(-1)),
                text(format!("{}", self.led_count)).size(12).color(FG_TEXT),
                toolbar_button("+", BG_CHROME, Message::ChangeLedCount(1)),
                text(format!("Pace: {pace_label}")).size(12).color(FG_MUTED),
                horizontal_space(),
                text(&self.status_msg).size(11).color(FG_MUTED),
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
                leds: &self.preview,
            })
            .width(Length::Fill)
            .height(Length::Fixed(72.0)),
        )
        .width(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.08, 0.085, 0.095))),
            ..container::Style::default()
        });

        // Left sidebar: Devices + Scripts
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
        for (idx, dev) in self.devices.iter().enumerate() {
            let active = idx == self.selected_device_idx;
            sidebar_items.push(sidebar_button(
                &dev.name,
                active,
                Message::SelectDevice(idx),
            ));
        }

        sidebar_items.push(container(horizontal_rule(1)).padding([6, 8]).into());
        sidebar_items.push(
            row![
                text("SCRIPTS").size(10).color(FG_MUTED),
                horizontal_space(),
                toolbar_button("+ New", BG_SIDEBAR, Message::NewScript),
            ]
            .padding([4, 8])
            .into(),
        );
        for path in &self.scripts {
            let active = self.active_script.as_ref() == Some(path);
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
            .width(Length::Fixed(230.0))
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

        if let Some(ref err) = self.script_error {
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

        let dir_str = self.scripts_dir.display().to_string();
        let status_bar = container(
            row![
                text(format!("Scripts: {dir_str}")).size(11).color(FG_MUTED),
                horizontal_space(),
                text(if self.worker.info().is_dry_run {
                    "Mode: Dry Run (no hardware writes)"
                } else {
                    "Mode: Live USB HID (background thread, volatile)"
                })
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

        // Subtle frame border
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
    fn gui_seeds_starter_scripts_and_ticks_in_dry_run() {
        let dir = TempDir::new().unwrap();
        let (mut app, _task) = GuiApp::new(GuiConfig {
            scripts_dir: dir.path().to_path_buf(),
            initial_script: None,
            dry_run: true,
            led_count: 10,
        });
        assert!(!app.scripts.is_empty());
        assert!(app.script_error.is_none());
        let expected_gen = app.tick_gen;
        let _ = app.update(Message::Tick(expected_gen));
        assert_eq!(app.preview.len(), 10);
    }
}
