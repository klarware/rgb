//! Localhost JSON-lines RPC protocol between the headless `klar-rgb` tray daemon
//! (sole owner of USB HID hardware, scripts, profiles, and schedules) and the
//! on-demand `wgpu` GUI client.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::led::Rgb;
use crate::schedule::ScheduleEntry;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSlotView {
    pub id: String,
    pub name: String,
    pub is_dry_run: bool,
    pub script_path: Option<PathBuf>,
    pub led_count: usize,
    pub playing: bool,
    pub last_interval_ms: Option<u64>,
    pub script_error: Option<String>,
    pub hid_error: Option<String>,
    pub preview: Vec<[u8; 3]>,
}

impl DeviceSlotView {
    pub fn preview_rgb(&self) -> Vec<Rgb> {
        self.preview
            .iter()
            .map(|&[r, g, b]| Rgb::new(r, g, b))
            .collect()
    }

    pub fn script_label(&self) -> String {
        self.script_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "none".to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonSnapshot {
    pub scripts_dir: PathBuf,
    pub dry_run_only: bool,
    pub selected_device_id: Option<String>,
    pub active_profile: Option<String>,
    pub profiles: Vec<String>,
    pub schedules: Vec<ScheduleEntry>,
    pub slots: Vec<DeviceSlotView>,
    pub status_msg: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RpcRequest {
    Ping,
    GetSnapshot,
    SelectDevice {
        device_id: String,
    },
    SelectScript {
        device_id: String,
        path: PathBuf,
    },
    ReloadScript {
        path: PathBuf,
    },
    SetPlaying {
        device_id: String,
        playing: bool,
    },
    SetLedCount {
        device_id: String,
        count: usize,
    },
    RescanDevices,
    SaveProfile {
        name: String,
    },
    ApplyProfile {
        name: String,
    },
    DeleteProfile {
        name: String,
    },
    AddSchedule {
        hour: u8,
        minute: u8,
        profile: String,
    },
    RemoveSchedule {
        index: usize,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RpcResponse {
    Pong,
    Snapshot(DaemonSnapshot),
    Err { message: String },
}

/// Path where the running daemon publishes its loopback `127.0.0.1:<port>` address.
pub fn default_addr_path(scripts_dir: &Path) -> PathBuf {
    scripts_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(scripts_dir)
        .join("daemon.addr")
}

pub fn read_daemon_addr(addr_path: &Path) -> Option<SocketAddr> {
    let addr: SocketAddr = fs::read_to_string(addr_path).ok()?.trim().parse().ok()?;
    addr.ip().is_loopback().then_some(addr)
}

/// Thin synchronous JSON-lines RPC client (connects per request over loopback — <0.2ms).
#[derive(Debug, Clone)]
pub struct RpcClient {
    addr: SocketAddr,
}

impl RpcClient {
    pub fn new(addr: SocketAddr) -> Self {
        Self { addr }
    }

    pub fn from_addr_file(addr_path: &Path) -> Option<Self> {
        let addr = read_daemon_addr(addr_path)?;
        let client = Self::new(addr);
        if client.ping() { Some(client) } else { None }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn ping(&self) -> bool {
        matches!(
            self.call_with_timeout(&RpcRequest::Ping, Duration::from_millis(150)),
            Ok(RpcResponse::Pong)
        )
    }

    pub fn call(&self, req: &RpcRequest) -> Result<RpcResponse, CoreError> {
        self.call_with_timeout(req, Duration::from_millis(1500))
    }

    pub fn call_with_timeout(
        &self,
        req: &RpcRequest,
        timeout: Duration,
    ) -> Result<RpcResponse, CoreError> {
        let mut stream = TcpStream::connect_timeout(&self.addr, timeout)?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let mut line =
            serde_json::to_string(req).map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        reader.read_line(&mut resp_line)?;
        serde_json::from_str::<RpcResponse>(&resp_line)
            .map_err(|e| CoreError::Io(std::io::Error::other(e)))
    }
}
