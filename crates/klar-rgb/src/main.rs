#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use klar_rgb_core::{
    AsyncRgbWorker, DryRunDevice, LedStrip, RgbOutput, ScriptRunner, default_scripts_dir, diag,
    list_hid_devices, open_device,
};
use klar_rgb_gui::GuiConfig;

#[cfg(target_os = "windows")]
fn attach_parent_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    // SAFETY: Standard Win32 kernel32 call; returns 0 (no-op) if no parent console exists.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "klar-rgb",
    version,
    about = "Klar RGB — lightweight, scriptable, zero-telemetry RGB controller"
)]
struct Cli {
    /// Run in dry-run mode (preview only, never write to USB HID hardware)
    #[arg(long, global = true)]
    dry_run: bool,

    /// Number of LEDs in the strip (1..=120)
    #[arg(long, global = true, default_value_t = 30)]
    leds: usize,

    /// Start hidden in the system tray (used by Windows auto-start)
    #[arg(long)]
    minimized: bool,

    /// Custom directory for `.rhai` scripts
    #[arg(long, value_name = "DIR")]
    scripts_dir: Option<PathBuf>,

    /// Disable diagnostic file logging
    #[arg(long, global = true)]
    no_log: bool,

    /// Write diagnostic logs to a custom path
    #[arg(long, global = true, value_name = "PATH")]
    log: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Sub>,
}

#[derive(Debug, Subcommand)]
enum Sub {
    /// List detected user-space USB HID RGB controllers
    List,
    /// Run a `.rhai` lighting script headlessly from the CLI (hot-reloads on save)
    Run {
        /// Path to a `.rhai` script file
        script: PathBuf,
        /// Optional duration in seconds before exiting (runs until Ctrl+C if omitted)
        #[arg(long)]
        duration: Option<f64>,
    },
}

fn main() -> ExitCode {
    #[cfg(target_os = "windows")]
    attach_parent_console();

    let cli = Cli::parse();

    if !cli.no_log
        && let Some(log_path) = cli.log.or_else(diag::default_log_path)
    {
        let _ = diag::init(&log_path);
        diag::info(&format!(
            "startup version={} os={}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS
        ));
    }

    match cli.command {
        Some(Sub::List) => {
            let devices = list_hid_devices();
            if devices.is_empty() {
                println!("No supported USB HID RGB devices detected.");
            } else {
                for d in devices {
                    println!("{}  [{}]", d.name, d.id);
                }
            }
            ExitCode::SUCCESS
        }
        Some(Sub::Run { script, duration }) => {
            run_headless(script, cli.dry_run, cli.leds, duration)
        }
        None => {
            let scripts_dir = cli.scripts_dir.unwrap_or_else(default_scripts_dir);
            let cfg = GuiConfig {
                scripts_dir,
                initial_script: None,
                dry_run: cli.dry_run,
                led_count: cli.leds,
                start_minimized: cli.minimized,
            };
            if let Err(e) = klar_rgb_gui::run(cfg) {
                diag::error(&format!("gui exited with error: {e}"));
                eprintln!("klar-rgb: {e}");
                return ExitCode::FAILURE;
            }
            diag::info("clean exit");
            ExitCode::SUCCESS
        }
    }
}

fn run_headless(script: PathBuf, dry_run: bool, leds: usize, duration: Option<f64>) -> ExitCode {
    let led_count = leds.clamp(1, 120);
    let src = match fs::read_to_string(&script) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("klar-rgb: cannot read '{}': {e}", script.display());
            return ExitCode::FAILURE;
        }
    };
    let mut runner = match ScriptRunner::compile(&src) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("klar-rgb: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut last_mtime = fs::metadata(&script).and_then(|m| m.modified()).ok();

    let output: Box<dyn RgbOutput> = if dry_run {
        Box::new(DryRunDevice::new(led_count))
    } else {
        let devices = list_hid_devices();
        let Some(dev) = devices.first() else {
            eprintln!("klar-rgb: no supported USB HID RGB device found (use --dry-run to preview)");
            return ExitCode::FAILURE;
        };
        match open_device(dev) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("klar-rgb: {e}");
                return ExitCode::FAILURE;
            }
        }
    };

    let worker = AsyncRgbWorker::spawn(output);
    println!(
        "klar-rgb: running '{}' on {} ({led_count} LEDs, script-paced)",
        script.display(),
        worker.info().name
    );

    let strip = LedStrip::new(led_count);
    let start = Instant::now();
    let mut last_check = Instant::now();
    let mut needs_tick = true;

    loop {
        let t = start.elapsed().as_secs_f64();
        if let Some(max_s) = duration
            && t >= max_s
        {
            break;
        }

        if last_check.elapsed() >= Duration::from_secs(1) {
            last_check = Instant::now();
            if let Ok(mtime) = fs::metadata(&script).and_then(|m| m.modified())
                && last_mtime != Some(mtime)
            {
                last_mtime = Some(mtime);
                if let Ok(new_src) = fs::read_to_string(&script) {
                    match ScriptRunner::compile(&new_src) {
                        Ok(new_runner) => {
                            runner = new_runner;
                            needs_tick = true;
                            println!("klar-rgb: hot-reloaded '{}'", script.display());
                        }
                        Err(e) => eprintln!("klar-rgb: reload error: {e}"),
                    }
                }
            }
        }

        if !needs_tick {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }

        let next_delay = match runner.tick(t, &strip) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("klar-rgb: {e}");
                return ExitCode::FAILURE;
            }
        };
        let snap = strip.snapshot();
        worker.send(snap.clone());
        if let Some(err) = worker.last_error() {
            eprintln!("klar-rgb: HID error: {err}");
        }
        if dry_run
            && duration.is_some()
            && let Some(first) = snap.first()
        {
            println!(
                "t={t:.2}s  led[0]=({},{},{})  ({} LEDs)",
                first.r,
                first.g,
                first.b,
                snap.len()
            );
        }
        match next_delay {
            Some(delay) => std::thread::sleep(delay),
            None => needs_tick = false,
        }
    }

    ExitCode::SUCCESS
}
