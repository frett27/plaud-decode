use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::archive::{Archive, ArchivedRecording, Memo};
use crate::error::{Error, Result};
use crate::prefs::Preferences;
use crate::speech_engine;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TranscriptWord {
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default = "default_speaker")]
    pub speaker: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TranscriptSegment {
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default = "default_speaker")]
    pub speaker: String,
}

fn default_speaker() -> String {
    "Speaker 1".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transcript {
    pub language: String,
    pub model: String,
    pub speakers: Vec<String>,
    #[serde(default)]
    pub words: Vec<TranscriptWord>,
    pub segments: Vec<TranscriptSegment>,
    pub text: String,
    pub summary: Option<String>,
}

impl Transcript {
    /// Fill missing word timings and rebuild dialogue text from the segments.
    pub fn normalize(&mut self) {
        if self.words.is_empty() {
            self.words = interpolate_words(&self.segments);
        }
        self.rebuild_text();
        self.refresh_speakers();
    }

    pub fn rebuild_text(&mut self) {
        self.text = self
            .segments
            .iter()
            .filter(|segment| !segment.text.trim().is_empty())
            .map(|segment| format!("{}: {}", segment.speaker, segment.text.trim()))
            .collect::<Vec<_>>()
            .join("\n");
    }

    pub fn refresh_speakers(&mut self) {
        let mut speakers = Vec::new();
        for segment in &self.segments {
            if !segment.speaker.trim().is_empty()
                && !speakers.iter().any(|name| name == &segment.speaker)
            {
                speakers.push(segment.speaker.clone());
            }
        }
        if speakers.is_empty() {
            speakers.push(default_speaker());
        }
        self.speakers = speakers;
    }

    pub fn word_indices_for_segment(&self, index: usize) -> Vec<usize> {
        let Some(segment) = self.segments.get(index) else {
            return Vec::new();
        };
        self.words
            .iter()
            .enumerate()
            .filter(|(_, word)| word_belongs_to_segment(word, segment))
            .map(|(word_index, _)| word_index)
            .collect()
    }

    pub fn set_segment_text(&mut self, index: usize, text: String) {
        let Some(segment) = self.segments.get(index).cloned() else {
            return;
        };
        if segment.text == text {
            return;
        }
        if let Some(current) = self.segments.get_mut(index) {
            current.text = text;
        }
        self.retime_segment_words(index);
        self.rebuild_text();
    }

    pub fn set_segment_speaker(&mut self, index: usize, speaker: String) {
        let speaker = if speaker.trim().is_empty() {
            default_speaker()
        } else {
            speaker
        };
        let Some(segment) = self.segments.get_mut(index) else {
            return;
        };
        if segment.speaker == speaker {
            return;
        }
        segment.speaker = speaker.clone();
        let start = segment.start;
        let end = segment.end;
        for word in &mut self.words {
            if word_belongs_to_span(word, start, end) {
                word.speaker = speaker.clone();
            }
        }
        self.refresh_speakers();
        self.rebuild_text();
    }

    fn retime_segment_words(&mut self, index: usize) {
        let Some(segment) = self.segments.get(index).cloned() else {
            return;
        };
        self.words
            .retain(|word| !word_belongs_to_segment(word, &segment));
        let insert_at = self
            .words
            .iter()
            .position(|word| word.start >= segment.start)
            .unwrap_or(self.words.len());
        let replacement = interpolate_words(std::slice::from_ref(&segment));
        self.words.splice(insert_at..insert_at, replacement);
    }
}

fn word_belongs_to_segment(word: &TranscriptWord, segment: &TranscriptSegment) -> bool {
    word_belongs_to_span(word, segment.start, segment.end)
}

fn word_belongs_to_span(word: &TranscriptWord, start: f64, end: f64) -> bool {
    let mid = (word.start + word.end) / 2.0;
    mid + f64::EPSILON >= start && mid <= end + 0.001
}

fn interpolate_words(segments: &[TranscriptSegment]) -> Vec<TranscriptWord> {
    let mut words = Vec::new();
    for segment in segments {
        let tokens: Vec<&str> = segment.text.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        let duration = (segment.end - segment.start).max(0.01);
        let step = duration / tokens.len() as f64;
        for (index, token) in tokens.iter().enumerate() {
            let start = segment.start + index as f64 * step;
            words.push(TranscriptWord {
                start,
                end: start + step,
                text: (*token).to_string(),
                speaker: segment.speaker.clone(),
            });
        }
    }
    words
}

pub fn format_timestamp(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let millis = total_ms % 1000;
    let total_secs = total_ms / 1000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}.{millis:03}")
    } else {
        format!("{mins}:{secs:02}.{millis:03}")
    }
}

#[derive(Debug, Clone)]
pub struct TranscribeOptions {
    pub model: String,
    pub language: Option<String>,
    pub diarize: bool,
    pub summarize: bool,
    pub force: bool,
}

impl Default for TranscribeOptions {
    fn default() -> Self {
        Self {
            model: std::env::var("PLAUD_WHISPER_MODEL").unwrap_or_else(|_| "large-v3-turbo".into()),
            language: std::env::var("PLAUD_WHISPER_LANGUAGE").ok(),
            diarize: true,
            summarize: true,
            force: false,
        }
    }
}

pub fn speech_home() -> PathBuf {
    if let Ok(path) = std::env::var("PLAUD_SPEECH_HOME") {
        return PathBuf::from(path);
    }
    Preferences::effective().speech_home()
}

pub fn setup_speech() -> Result<PathBuf> {
    let home = speech_home();
    fs::create_dir_all(home.join("models"))?;
    if !speech_engine::ffmpeg_available() {
        return Err(Error::Message(
            "ffmpeg is required to convert archive audio for transcription".into(),
        ));
    }
    let vendored = speech_engine::vendor_local_models(&home.join("models"))?;
    let project_models = PathBuf::from("speech/models");
    if PathBuf::from("speech").is_dir() {
        let _ = speech_engine::vendor_local_models(&project_models);
    }
    if vendored.is_empty() && speech_engine::resolve_model_dir("large-v3-turbo").is_err() {
        return Err(Error::Message(
            "no local Whisper model found; copy a CTranslate2 model into speech/models or the speech data directory".into(),
        ));
    }
    Ok(home)
}

pub fn transcribe_archived(
    archive: &Archive,
    id: &str,
    options: &TranscribeOptions,
) -> Result<(ArchivedRecording, Transcript)> {
    ensure_speech_ready()?;
    let catalog = archive.load_catalog()?;
    let archived = archive.find(&catalog, id)?.clone();
    let existing_json = archive.transcript_json_path(&archived);
    let previous_text = if existing_json.exists() {
        load_transcript(&existing_json)
            .ok()
            .map(|transcript| transcript.text)
    } else {
        None
    };
    if existing_json.exists() && !options.force {
        let transcript = load_transcript(&existing_json)?;
        return Ok((archived, transcript));
    }
    let transcript_json = archive.transcript_write_json_path(&archived);
    if let Some(parent) = transcript_json.parent() {
        fs::create_dir_all(parent)?;
    }

    let audio = archive.audio_path(&archived);
    if !audio.exists() {
        return Err(Error::Message(format!(
            "missing decoded audio {}",
            audio.display()
        )));
    }

    let mut transcript = speech_engine::transcribe_audio(
        &audio,
        &options.model,
        options.language.as_deref(),
        options.diarize,
        options.summarize,
    )?;
    transcript.normalize();
    write_transcript_json(&transcript_json, &transcript)?;
    write_transcript_markdown(
        &archive.transcript_write_markdown_path(&archived),
        &archived,
        &transcript,
    )?;
    let updated = apply_transcript_to_memo(
        archive,
        &archived,
        &transcript,
        options.force,
        previous_text.as_deref(),
    )?;
    Ok((updated, transcript))
}

pub fn load_transcript(path: &Path) -> Result<Transcript> {
    let text = fs::read_to_string(path)?;
    let mut transcript: Transcript = serde_json::from_str(&text)?;
    transcript.normalize();
    Ok(transcript)
}

pub fn load_archived_transcript(
    archive: &Archive,
    archived: &ArchivedRecording,
) -> Result<Option<Transcript>> {
    let path = archive.transcript_json_path(archived);
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(load_transcript(&path)?))
}

pub fn save_transcript(
    archive: &Archive,
    id: &str,
    mut transcript: Transcript,
) -> Result<(ArchivedRecording, Transcript)> {
    let catalog = archive.load_catalog()?;
    let archived = archive.find(&catalog, id)?.clone();
    transcript.normalize();
    let json_path = archive.transcript_write_json_path(&archived);
    if let Some(parent) = json_path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_transcript_json(&json_path, &transcript)?;
    write_transcript_markdown(
        &archive.transcript_write_markdown_path(&archived),
        &archived,
        &transcript,
    )?;
    let _ = archive.index_recording(&archived);
    Ok((archived, transcript))
}

pub fn consolidate_transcript_into_memo(
    archive: &Archive,
    id: &str,
    transcript: Transcript,
) -> Result<(ArchivedRecording, Transcript)> {
    let (archived, transcript) = save_transcript(archive, id, transcript)?;
    let mut memo = archived.memo.clone();
    memo.notes = transcript.text.clone();
    if memo.people.is_empty() && !transcript.speakers.is_empty() {
        memo.people = transcript.speakers.clone();
    }
    if memo.status == crate::archive::MemoStatus::Inbox {
        memo.status = crate::archive::MemoStatus::Reviewed;
    }
    let updated = archive.update_memo(id, memo)?;
    Ok((updated, transcript))
}

fn write_transcript_json(path: &Path, transcript: &Transcript) -> Result<()> {
    let text = serde_json::to_string_pretty(transcript)?;
    fs::write(path, text + "\n")?;
    Ok(())
}

fn apply_transcript_to_memo(
    archive: &Archive,
    archived: &ArchivedRecording,
    transcript: &Transcript,
    force: bool,
    previous_text: Option<&str>,
) -> Result<ArchivedRecording> {
    let mut memo: Memo = archived.memo.clone();
    let notes_are_previous = previous_text
        .map(|text| memo.notes.trim() == text.trim())
        .unwrap_or(false);
    if (force || memo.summary.trim().is_empty()) && transcript.summary.is_some() {
        if let Some(summary) = &transcript.summary {
            memo.summary = summary.clone();
        }
    }
    if transcript.summary.is_some() || force {
        let summary = transcript
            .summary
            .clone()
            .unwrap_or_else(|| memo.summary.clone());
        if let Ok(synthesis) = crate::resume::synthesize_memo_fields(
            &transcript.text,
            &transcript.language,
            &summary,
            Some(&memo),
        ) {
            crate::resume::apply_synthesis(&mut memo, &synthesis, force);
        }
    }
    if force || memo.notes.trim().is_empty() || notes_are_previous {
        memo.notes = transcript.text.clone();
    }
    let people_are_speakers = !memo.people.is_empty()
        && memo
            .people
            .iter()
            .all(|name| name.to_ascii_lowercase().starts_with("speaker "));
    if (force || memo.people.is_empty() || people_are_speakers) && !transcript.speakers.is_empty() {
        memo.people = transcript.speakers.clone();
    }
    archive.update_memo(&archived.id, memo)
}

fn write_transcript_markdown(
    path: &Path,
    archived: &ArchivedRecording,
    transcript: &Transcript,
) -> Result<()> {
    let mut body = format!(
        "# Transcript — {}\n\nlanguage: {}\nmodel: {}\nspeakers: {}\n\n",
        archived.memo.title,
        transcript.language,
        transcript.model,
        transcript.speakers.join(", ")
    );
    if let Some(summary) = &transcript.summary {
        body.push_str("## Resume\n\n");
        body.push_str(summary);
        body.push_str("\n\n");
    }
    body.push_str("## Dialogue\n\n");
    if transcript.segments.is_empty() {
        body.push_str(&transcript.text);
        body.push('\n');
    } else {
        for segment in &transcript.segments {
            body.push_str(&format!(
                "[{} – {}] {}: {}\n",
                format_timestamp(segment.start),
                format_timestamp(segment.end),
                segment.speaker,
                segment.text.trim()
            ));
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, body)?;
    Ok(())
}

fn ensure_speech_ready() -> Result<()> {
    if !speech_engine::ffmpeg_available() {
        return Err(Error::Message(
            "ffmpeg is required to convert archive audio for transcription".into(),
        ));
    }
    let _ = speech_engine::vendor_local_models(&speech_home().join("models"));
    if PathBuf::from("speech").is_dir() {
        let _ = speech_engine::vendor_local_models(&PathBuf::from("speech/models"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_transcript_json() {
        let raw = r#"{
            "language": "en",
            "model": "small",
            "speakers": ["Speaker 1", "Speaker 2"],
            "segments": [
                {"start": 0.0, "end": 1.2, "text": "Hello there.", "speaker": "Speaker 1"},
                {"start": 1.3, "end": 2.4, "text": "Hi.", "speaker": "Speaker 2"}
            ],
            "text": "Speaker 1: Hello there.\nSpeaker 2: Hi.",
            "summary": "Two people greet each other."
        }"#;
        let mut transcript: Transcript = serde_json::from_str(raw).unwrap();
        transcript.normalize();
        assert_eq!(transcript.speakers.len(), 2);
        assert_eq!(transcript.segments[1].speaker, "Speaker 2");
        assert!(transcript.summary.as_ref().unwrap().contains("greet"));
        assert!(!transcript.words.is_empty());
        assert_eq!(transcript.word_indices_for_segment(0).len(), 2);
    }

    #[test]
    fn edits_rebuild_dialogue_and_words() {
        let mut transcript = Transcript {
            language: "en".into(),
            model: "small".into(),
            speakers: vec!["Speaker 1".into()],
            words: Vec::new(),
            segments: vec![TranscriptSegment {
                start: 0.0,
                end: 1.2,
                text: "Hello there.".into(),
                speaker: "Speaker 1".into(),
            }],
            text: String::new(),
            summary: None,
        };
        transcript.normalize();
        transcript.set_segment_text(0, "Hello friend.".into());
        transcript.set_segment_speaker(0, "Alex".into());
        assert_eq!(transcript.text, "Alex: Hello friend.");
        assert_eq!(transcript.speakers, vec!["Alex".to_string()]);
        assert_eq!(transcript.words[0].text, "Hello");
        assert_eq!(transcript.words[1].speaker, "Alex");
    }

    #[test]
    fn formats_timestamps() {
        assert_eq!(format_timestamp(1.2), "0:01.200");
        assert_eq!(format_timestamp(3661.5), "1:01:01.500");
    }

    #[test]
    fn save_and_consolidate_roundtrip() {
        use crate::archive::{Catalog, Memo, MemoStatus};
        use crate::device::RecordingKind;
        use chrono::{TimeZone, Utc};

        let tmp = tempfile::tempdir().unwrap();
        let archive = Archive::open(tmp.path()).unwrap();
        let archived = ArchivedRecording {
            id: "42".into(),
            kind: RecordingKind::Note,
            started_at: Utc.with_ymd_and_hms(2026, 11, 10, 15, 40, 8).unwrap(),
            duration_secs: 2.0,
            frame_count: 100,
            size_bytes: 8000,
            sha256: "abc".into(),
            source_name: "42.ASR".into(),
            device_serial: "serial".into(),
            relative_dir: "recordings/notes/2026/11/10/42".into(),
            archived_at: Utc::now(),
            memo: Memo {
                title: "Call notes".into(),
                topic: String::new(),
                tags: vec!["note".into()],
                people: Vec::new(),
                project: String::new(),
                summary: String::new(),
                notes: String::new(),
                status: MemoStatus::Inbox,
            },
        };
        let dir = archive.recording_dir_for(&archived);
        fs::create_dir_all(&dir).unwrap();
        archive
            .save_catalog(&Catalog {
                version: 1,
                updated_at: Utc::now(),
                recordings: vec![archived.clone()],
            })
            .unwrap();

        let mut transcript = Transcript {
            language: "en".into(),
            model: "small".into(),
            speakers: vec!["Speaker 1".into()],
            words: Vec::new(),
            segments: vec![TranscriptSegment {
                start: 0.0,
                end: 1.2,
                text: "Hello there.".into(),
                speaker: "Speaker 1".into(),
            }],
            text: String::new(),
            summary: None,
        };
        transcript.set_segment_text(0, "Hello friend.".into());
        let (_, saved) = save_transcript(&archive, "42", transcript).unwrap();
        assert_eq!(saved.text, "Speaker 1: Hello friend.");
        let loaded = load_archived_transcript(&archive, &archived)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.segments[0].text, "Hello friend.");
        assert!(dir.join("transcript.md").exists());

        let (updated, _) = consolidate_transcript_into_memo(&archive, "42", loaded).unwrap();
        assert_eq!(updated.memo.notes, "Speaker 1: Hello friend.");
        assert_eq!(updated.memo.status, MemoStatus::Reviewed);
    }
}
