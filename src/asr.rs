use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// Plaud Note USB `.ASR` dumps are concatenated Opus packets.
pub const FRAME_SIZE: usize = 80;
pub const FRAME_DURATION_MS: u32 = 20;
pub const SAMPLE_RATE_HZ: u32 = 16_000;
pub const CHANNELS: u8 = 1;
pub const OPUS_PRESKIP: u16 = 312;
/// Ogg granule positions are always expressed at 48 kHz.
pub const GRANULE_SAMPLES_PER_FRAME: u64 = 960;

#[derive(Debug, Clone)]
pub struct AsrAudio {
    pub frames: Vec<Vec<u8>>,
    pub sha256: String,
    pub size_bytes: u64,
}

impl AsrAudio {
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn duration_secs(&self) -> f64 {
        self.frames.len() as f64 * (FRAME_DURATION_MS as f64) / 1000.0
    }
}

pub fn looks_like_plaud_ai(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PLAUD.AI")
}

pub fn looks_like_asr_frames(bytes: &[u8]) -> bool {
    if bytes.len() < FRAME_SIZE || !bytes.len().is_multiple_of(FRAME_SIZE) {
        return false;
    }
    let frames = bytes.len() / FRAME_SIZE;
    let sample = frames.min(32);
    let mut celt = 0usize;
    for i in 0..sample {
        let toc = bytes[i * FRAME_SIZE];
        // CELT-only configs occupy TOC values 0x80..=0xFF; Plaud Note uses 0xB8/0xB9.
        if toc & 0x80 != 0 {
            celt += 1;
        }
    }
    celt * 4 >= sample * 3
}

pub fn decode_asr_bytes(bytes: &[u8], path_for_errors: &Path) -> Result<AsrAudio> {
    if bytes.is_empty() {
        return Err(Error::EmptyAsr(path_for_errors.to_path_buf()));
    }
    if looks_like_plaud_ai(bytes) {
        return Err(Error::EncryptedContainer(path_for_errors.to_path_buf()));
    }
    if !bytes.len().is_multiple_of(FRAME_SIZE) {
        return Err(Error::BadAsrSize {
            path: path_for_errors.to_path_buf(),
            size: bytes.len() as u64,
            frame: FRAME_SIZE,
        });
    }

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let sha256 = hex::encode(hasher.finalize());

    let frames = bytes
        .as_chunks::<FRAME_SIZE>()
        .0
        .iter()
        .map(|chunk| chunk.to_vec())
        .collect();

    Ok(AsrAudio {
        frames,
        sha256,
        size_bytes: bytes.len() as u64,
    })
}

pub fn decode_asr_file(path: &Path) -> Result<AsrAudio> {
    let bytes = fs::read(path)?;
    decode_asr_bytes(&bytes, path)
}

pub fn inspect_asr_file(path: &Path) -> Result<(u64, u64, f64)> {
    let meta = fs::metadata(path)?;
    let size = meta.len();
    if size == 0 {
        return Err(Error::EmptyAsr(path.to_path_buf()));
    }
    if !size.is_multiple_of(FRAME_SIZE as u64) {
        let mut header = [0u8; 8];
        if let Ok(mut file) = fs::File::open(path) {
            use std::io::Read;
            let _ = file.read(&mut header);
        }
        if looks_like_plaud_ai(&header) {
            return Err(Error::EncryptedContainer(path.to_path_buf()));
        }
        return Err(Error::BadAsrSize {
            path: path.to_path_buf(),
            size,
            frame: FRAME_SIZE,
        });
    }
    let frames = size / FRAME_SIZE as u64;
    let duration = frames as f64 * (FRAME_DURATION_MS as f64) / 1000.0;
    Ok((size, frames, duration))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fake_frame(toc: u8) -> Vec<u8> {
        let mut frame = vec![0u8; FRAME_SIZE];
        frame[0] = toc;
        frame
    }

    #[test]
    fn decodes_checked_in_fixture() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/sample.asr");
        let audio = decode_asr_file(&path).unwrap();
        assert_eq!(audio.frame_count(), 3);
        assert!((audio.duration_secs() - 0.06).abs() < f64::EPSILON);
        assert_eq!(audio.frames[0][0], 0xB8);
    }

    #[test]
    fn splits_concatenated_opus_frames() {
        let mut bytes = Vec::new();
        bytes.extend(fake_frame(0xB8));
        bytes.extend(fake_frame(0xB9));
        let audio = decode_asr_bytes(&bytes, Path::new("sample.ASR")).unwrap();
        assert_eq!(audio.frame_count(), 2);
        assert!((audio.duration_secs() - 0.04).abs() < f64::EPSILON);
        assert!(looks_like_asr_frames(&bytes));
    }

    #[test]
    fn rejects_encrypted_container() {
        let mut bytes = b"PLAUD.AI".to_vec();
        bytes.resize(512, 0);
        let err = decode_asr_bytes(&bytes, Path::new("secret.bin")).unwrap_err();
        assert!(matches!(err, Error::EncryptedContainer(_)));
    }

    #[test]
    fn device_smallest_file_if_mounted() {
        let Ok(info) = crate::device::discover_first() else {
            return;
        };
        let Ok(recordings) = crate::device::list_recordings(&info) else {
            return;
        };
        let Some(smallest) = recordings.iter().min_by_key(|r| r.size_bytes) else {
            return;
        };
        let audio = decode_asr_file(&smallest.source_path).unwrap();
        assert_eq!(audio.frame_count() as u64, smallest.frame_count);
        assert!((audio.duration_secs() - smallest.duration_secs).abs() < 0.001);
        assert!(!audio.frames.is_empty());
        assert_eq!(audio.frames[0].len(), FRAME_SIZE);
    }
}
