use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("script compile error: {0}")]
    ScriptCompile(String),

    #[error("script runtime error: {0}")]
    ScriptRuntime(String),

    #[error("HID device error: {0}")]
    Hid(String),

    #[error("device not found: {0}")]
    DeviceNotFound(String),
}
