use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("no Plaud device found; plug it in over USB or pass --device PATH. Plaud documents USB file access for Note firmware earlier than V2.1, with Access via USB enabled in the Plaud App: https://support.plaud.ai/hc/en-us/articles/8127779432079-Why-can-t-I-see-my-recordings-after-I-plug-the-device-into-my-PC")]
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

    #[error("archive copy of {0} is missing; refusing to delete the device file")]
    ArchiveCopyMissing(String),

    #[error("device file for {0} does not match the archived copy")]
    ArchiveMismatch(String),

    #[error("refusing to delete a path outside the Plaud volume: {0}")]
    UnsafeDevicePath(PathBuf),

    #[error("{0}")]
    Message(String),
}

pub type Result<T> = std::result::Result<T, Error>;
