use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 1024 * 1024; // 1 MiB

static LOGGER: OnceLock<Mutex<LogState>> = OnceLock::new();

struct LogState {
    path: PathBuf,
}

pub fn default_log_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("APPDATA"))
            .map(|dir| PathBuf::from(dir).join("klar-rgb").join("klar-rgb.log"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
            .map(|dir| dir.join("klar-rgb").join("klar-rgb.log"))
    }
}

pub fn init(log_path: impl AsRef<Path>) -> std::io::Result<()> {
    let path = log_path.as_ref().to_path_buf();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    rotate_if_large(&path);
    let _ = LOGGER.set(Mutex::new(LogState { path }));
    install_panic_hook();
    Ok(())
}

pub fn info(msg: &str) {
    write_entry("INFO", msg, false);
}

pub fn error(msg: &str) {
    write_entry("ERROR", msg, false);
}

fn rotate_if_large(path: &Path) {
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= MAX_LOG_BYTES
    {
        let backup = path.with_extension("log.1");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(path, &backup);
    }
}

fn write_entry(level: &str, msg: &str, non_blocking: bool) {
    let Some(lock) = LOGGER.get() else {
        return;
    };
    let guard = if non_blocking {
        lock.try_lock().ok()
    } else {
        lock.lock().ok()
    };
    let Some(state) = guard else {
        return;
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = crate::schedule::local_time_hm()
        .map(|(h, m)| format!(" {h:02}:{m:02}"))
        .unwrap_or_default();
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&state.path)
    {
        let _ = writeln!(file, "[{ts}{local}] [{level}] {msg}");
        let _ = file.flush();
    }
}

fn install_panic_hook() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".to_owned());
            let payload = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("<non-string panic>");
            write_entry("PANIC", &format!("{loc}: {payload}"), true);
            prev(info);
        }));
    });
}
