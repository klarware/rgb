pub mod daemon;
pub mod device;
pub mod diag;
pub mod drivers;
pub mod error;
pub mod led;
pub mod rpc;
pub mod schedule;
pub mod script;
pub mod state;
pub mod transport;

pub use daemon::{DaemonConfig, DaemonServer, RgbDaemonCore};
pub use device::{
    AsyncRgbWorker, DeviceInfo, DeviceKind, DryRunDevice, RgbOutput, WorkerSnapshot,
    list_hid_devices, open_device,
};
pub use drivers::{AlienwareMonitorDevice, AsusAuraUsbDevice, DRIVERS, HidDriver, RazerUsbDevice};
pub use error::CoreError;
pub use led::{LedStrip, Rgb, hsv_to_rgb};
pub use rpc::{
    DaemonSnapshot, DeviceSlotView, RpcClient, RpcRequest, RpcResponse, default_addr_path,
    read_daemon_addr,
};
pub use schedule::{
    ProfileScheduler, ScheduleEntry, active_schedule_at, local_time_hm, parse_hhmm,
};
pub use script::{
    DEFAULT_TICK_INTERVAL, STARTER_SCRIPTS, ScriptRunner, default_scripts_dir, ensure_scripts_dir,
    list_scripts,
};
pub use state::{
    AppState, DeviceState, Profile, default_state_path, encode_script_path, resolve_script_path,
};
pub use transport::{HidDeviceMeta, HidTransport};
