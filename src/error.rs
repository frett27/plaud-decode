use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("no Plaud device found; plug it in over USB or pass --device PATH")]
    DeviceNotFound,

    #[error("path is not a Plaud Note volume: {0}")]
    NotADevice(PathBuf),

    #[error("ASR file is empty: {0}")]
    EmptyAsr(PathBuf),

    #[error("ASR file size {size} is not a multiple of {frame} bytes: {path}")]
    BadAsrSize {
        path: PathBuf,
        size: u64,
        frame: usize,
    },

    #[error("file looks like an encrypted PLAUD.AI container, not a USB ASR dump: {0}")]
    EncryptedContainer(PathBuf),

    #[error("recording {0} is not in the archive")]
    NotArchived(String),

    #[error("{0}")]
    Message(String),
}

pub type Result<T> = std::result::Result<T, Error>;
