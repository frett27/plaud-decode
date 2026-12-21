pub mod archive;
pub mod asr;
pub mod device;
pub mod error;
pub mod ogg;
pub mod playback;
pub mod speech;

pub use archive::{format_duration, Archive, ArchivedRecording, Catalog, Memo, MemoStatus};
pub use asr::{decode_asr_file, AsrAudio, FRAME_SIZE};
pub use device::{
    discover_devices, discover_first, list_recordings, open_device, DeviceInfo, DeviceRecording,
    RecordingKind,
};
pub use error::{Error, Result};
pub use playback::ClipPlayer;
pub use speech::{
    load_archived_transcript, save_transcript, setup_speech, transcribe_archived,
    TranscribeOptions, Transcript, TranscriptSegment, TranscriptWord,
};
