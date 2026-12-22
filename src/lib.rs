pub mod archive;
pub mod asr;
pub mod debug;
pub mod device;
pub mod error;
pub mod i18n;
pub mod index;
pub mod mcp;
pub mod ogg;
pub mod playback;
pub mod prefs;
pub mod resume;
pub mod speech;
mod speech_engine;
pub mod timeline;

pub use archive::{
    format_duration, Archive, ArchivedRecording, Catalog, DeviceClearReport, Memo, MemoStatus,
};
pub use asr::{decode_asr_file, AsrAudio, FRAME_SIZE};
pub use device::{
    delete_recording, discover_devices, discover_first, list_recordings, open_device, DeviceInfo,
    DeviceRecording, RecordingKind,
};
pub use error::{Error, Result};
pub use i18n::{Language, Locale};
pub use index::{SearchHit, SearchIndex};
pub use playback::ClipPlayer;
pub use prefs::Preferences;
pub use resume::{MemoSynthesis, ResumeConfig, ResumeProvider};
pub use speech::{
    load_archived_transcript, save_transcript, setup_speech, transcribe_archived,
    TranscribeOptions, Transcript, TranscriptSegment, TranscriptWord,
};
pub use timeline::{
    load_archived_timeline, save_timeline, MarkerKind, MarkerState, Timeline, TimelineCounts,
    TimelineMarker,
};
