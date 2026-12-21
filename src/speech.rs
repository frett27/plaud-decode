use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::archive::{Archive, ArchivedRecording, Memo};
use crate::error::{Error, Result};

const TRANSCRIBE_PY: &str = include_str!("../speech/transcribe.py");
const REQUIREMENTS: &str = include_str!("../speech/requirements.txt");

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
            model: std::env::var("PLAUD_WHISPER_MODEL").unwrap_or_else(|_| "small".into()),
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
    if let Some(dirs) = ProjectDirs::from("ai", "plaud", "plaud-decode") {
        return dirs.data_dir().join("speech");
    }
    PathBuf::from(".plaud-speech")
}

pub fn venv_python() -> PathBuf {
    let unix = speech_home().join("venv/bin/python");
    if unix.exists() {
        return unix;
    }
    speech_home().join("venv/Scripts/python.exe")
}

pub fn setup_speech() -> Result<PathBuf> {
    let home = speech_home();
    fs::create_dir_all(&home)?;
    fs::write(home.join("transcribe.py"), TRANSCRIBE_PY)?;
    fs::write(home.join("requirements.txt"), REQUIREMENTS)?;

    let venv_dir = home.join("venv");
    if !venv_python().exists() {
        create_venv(&venv_dir)?;
    }

    let requirements = home.join("requirements.txt");
    if command_exists("uv") {
        let status = Command::new("uv")
            .args([
                "pip",
                "install",
                "--python",
                venv_python().to_str().unwrap_or("python"),
                "-r",
                requirements.to_str().unwrap_or("requirements.txt"),
            ])
            .status()
            .map_err(|err| Error::Message(format!("speech dependency install failed: {err}")))?;
        if !status.success() {
            return Err(Error::Message(
                "could not install Whisper speech dependencies with uv".into(),
            ));
        }
        return Ok(home);
    }

    let pip = venv_python();
    let status = Command::new(&pip)
        .args(["-m", "pip", "install", "--upgrade", "pip"])
        .status()
        .map_err(|err| Error::Message(format!("pip upgrade failed: {err}")))?;
    if !status.success() {
        return Err(Error::Message("pip upgrade failed".into()));
    }

    let status = Command::new(&pip)
        .args([
            "-m",
            "pip",
            "install",
            "-r",
            requirements.to_str().unwrap_or("requirements.txt"),
        ])
        .status()
        .map_err(|err| Error::Message(format!("speech dependency install failed: {err}")))?;
    if !status.success() {
        return Err(Error::Message(
            "could not install Whisper speech dependencies".into(),
        ));
    }
    Ok(home)
}

fn create_venv(venv_dir: &Path) -> Result<()> {
    if command_exists("uv") {
        let status = Command::new("uv")
            .args([
                "venv",
                "--python",
                "3.12",
                venv_dir.to_str().unwrap_or("venv"),
            ])
            .status()
            .map_err(|err| Error::Message(format!("failed to create speech venv: {err}")))?;
        if status.success() {
            return Ok(());
        }
    }

    let python = find_bootstrap_python()?;
    let status = Command::new(&python)
        .args(["-m", "venv", venv_dir.to_str().unwrap_or("venv")])
        .status()
        .map_err(|err| Error::Message(format!("failed to create speech venv: {err}")))?;
    if !status.success() {
        return Err(Error::Message(
            "failed to create the speech virtualenv; install Python 3.12 and venv support".into(),
        ));
    }
    Ok(())
}

fn command_exists(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn apply_speech_library_path(command: &mut Command) {
    let mut paths = Vec::new();
    let site = speech_home().join("venv/lib");
    if let Ok(pythons) = fs::read_dir(&site) {
        for python in pythons.flatten() {
            let nvidia = python.path().join("site-packages/nvidia");
            if !nvidia.is_dir() {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&nvidia) {
                for entry in entries.flatten() {
                    let lib = entry.path().join("lib");
                    if lib.is_dir() {
                        paths.push(lib);
                    }
                    if let Ok(children) = fs::read_dir(entry.path()) {
                        for child in children.flatten() {
                            let nested = child.path().join("lib");
                            if nested.is_dir() {
                                paths.push(nested);
                            }
                        }
                    }
                }
            }
        }
    }
    for extra in [
        "/usr/local/lib/ollama/cuda_v12",
        "/usr/local/cuda/lib64",
        "/usr/lib/x86_64-linux-gnu",
    ] {
        let path = PathBuf::from(extra);
        if path.is_dir() {
            paths.push(path);
        }
    }
    if let Ok(existing) = std::env::var("LD_LIBRARY_PATH") {
        if !existing.is_empty() {
            paths.push(PathBuf::from(existing));
        }
    }
    if !paths.is_empty() {
        let joined = paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(":");
        command.env("LD_LIBRARY_PATH", joined);
    }
}

pub fn transcribe_archived(
    archive: &Archive,
    id: &str,
    options: &TranscribeOptions,
) -> Result<(ArchivedRecording, Transcript)> {
    ensure_speech_ready()?;
    let catalog = archive.load_catalog()?;
    let archived = archive.find(&catalog, id)?.clone();
    let dir = archive.recording_dir_for(&archived);
    let transcript_json = dir.join("transcript.json");
    if transcript_json.exists() && !options.force {
        let transcript = load_transcript(&transcript_json)?;
        return Ok((archived, transcript));
    }

    let audio = archive.audio_path(&archived);
    if !audio.exists() {
        return Err(Error::Message(format!(
            "missing decoded audio {}",
            audio.display()
        )));
    }

    let script = speech_home().join("transcribe.py");
    let mut command = Command::new(venv_python());
    apply_speech_library_path(&mut command);
    command
        .arg(&script)
        .arg("--audio")
        .arg(&audio)
        .arg("--out")
        .arg(&transcript_json)
        .arg("--model")
        .arg(&options.model);
    if let Some(language) = &options.language {
        command.arg("--language").arg(language);
    }
    if !options.diarize {
        command.arg("--no-diarize");
    }
    if options.summarize {
        command.arg("--summarize");
    }

    let output = command
        .output()
        .map_err(|err| Error::Message(format!("failed to start transcription: {err}")))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        eprint!("{stderr}");
    }
    if !output.status.success() {
        return Err(Error::Message(format!(
            "transcription failed for {id}: {stderr}"
        )));
    }

    let mut transcript = load_transcript(&transcript_json)?;
    transcript.normalize();
    write_transcript_json(&transcript_json, &transcript)?;
    write_transcript_markdown(&dir, &archived, &transcript)?;
    let updated = apply_transcript_to_memo(archive, &archived, &transcript)?;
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
    let dir = archive.recording_dir_for(&archived);
    write_transcript_json(&dir.join("transcript.json"), &transcript)?;
    write_transcript_markdown(&dir, &archived, &transcript)?;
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
) -> Result<ArchivedRecording> {
    let mut memo: Memo = archived.memo.clone();
    if memo.summary.trim().is_empty() {
        if let Some(summary) = &transcript.summary {
            memo.summary = summary.clone();
        }
    }
    if memo.notes.trim().is_empty() && !transcript.text.trim().is_empty() {
        memo.notes = transcript.text.clone();
    }
    if memo.people.is_empty() && !transcript.speakers.is_empty() {
        memo.people = transcript.speakers.clone();
    }
    archive.update_memo(&archived.id, memo)
}

fn write_transcript_markdown(
    dir: &Path,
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
    fs::write(dir.join("transcript.md"), body)?;
    Ok(())
}

fn ensure_speech_ready() -> Result<()> {
    if venv_python().exists() && speech_home().join("transcribe.py").exists() {
        fs::write(speech_home().join("transcribe.py"), TRANSCRIBE_PY)?;
        return Ok(());
    }
    Err(Error::Message(
        "speech tools are not installed; run `plaud speech setup` first".into(),
    ))
}

fn find_bootstrap_python() -> Result<PathBuf> {
    if let Ok(explicit) = std::env::var("PLAUD_SPEECH_PYTHON") {
        return Ok(PathBuf::from(explicit));
    }
    for candidate in ["python3.12", "python3.11", "python3", "python"] {
        if Command::new(candidate)
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
        {
            return Ok(PathBuf::from(candidate));
        }
    }
    Err(Error::Message(
        "no Python interpreter found for speech setup".into(),
    ))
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
}
