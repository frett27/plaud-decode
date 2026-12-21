use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};

use crate::asr::decode_asr_file;
use crate::device::{DeviceInfo, DeviceRecording, RecordingKind};
use crate::error::{Error, Result};
use crate::ogg::write_ogg_opus;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memo {
    pub title: String,
    pub tags: Vec<String>,
    pub people: Vec<String>,
    pub project: String,
    pub summary: String,
    pub notes: String,
    pub status: MemoStatus,
}

impl Memo {
    pub fn from_recording(recording: &DeviceRecording) -> Self {
        Self {
            title: recording.default_title(),
            tags: vec![recording.kind.as_str().to_string()],
            people: Vec::new(),
            project: String::new(),
            summary: String::new(),
            notes: String::new(),
            status: MemoStatus::Inbox,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoStatus {
    Inbox,
    Reviewed,
    Archived,
}

impl MemoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Reviewed => "reviewed",
            Self::Archived => "archived",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "reviewed" => Self::Reviewed,
            "archived" => Self::Archived,
            _ => Self::Inbox,
        }
    }
}

impl std::fmt::Display for MemoStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchivedRecording {
    pub id: String,
    pub kind: RecordingKind,
    pub started_at: DateTime<Utc>,
    pub duration_secs: f64,
    pub frame_count: u64,
    pub size_bytes: u64,
    pub sha256: String,
    pub source_name: String,
    pub device_serial: String,
    pub relative_dir: String,
    pub archived_at: DateTime<Utc>,
    pub memo: Memo,
}

impl ArchivedRecording {
    pub fn matches_query(&self, query: &str) -> bool {
        if query.trim().is_empty() {
            return true;
        }
        let q = query.to_ascii_lowercase();
        let haystacks = [
            self.id.as_str(),
            self.memo.title.as_str(),
            self.memo.project.as_str(),
            self.memo.summary.as_str(),
            self.memo.notes.as_str(),
            self.kind.as_str(),
            self.memo.status.as_str(),
        ];
        haystacks
            .iter()
            .any(|h| h.to_ascii_lowercase().contains(&q))
            || self
                .memo
                .tags
                .iter()
                .chain(self.memo.people.iter())
                .any(|v| v.to_ascii_lowercase().contains(&q))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub version: u32,
    pub updated_at: DateTime<Utc>,
    pub recordings: Vec<ArchivedRecording>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            version: 1,
            updated_at: Utc::now(),
            recordings: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Archive {
    pub root: PathBuf,
}

impl Archive {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let archive = Self { root: root.into() };
        fs::create_dir_all(archive.recordings_dir())?;
        if !archive.catalog_path().exists() {
            archive.save_catalog(&Catalog::default())?;
        }
        Ok(archive)
    }

    pub fn default_root() -> PathBuf {
        if let Some(dirs) = directories::UserDirs::new() {
            if let Some(docs) = dirs.document_dir() {
                return docs.join("PlaudArchive");
            }
            return dirs.home_dir().join("PlaudArchive");
        }
        PathBuf::from("PlaudArchive")
    }

    pub fn catalog_path(&self) -> PathBuf {
        self.root.join("catalog.json")
    }

    pub fn recordings_dir(&self) -> PathBuf {
        self.root.join("recordings")
    }

    pub fn load_catalog(&self) -> Result<Catalog> {
        if !self.catalog_path().exists() {
            return Ok(Catalog::default());
        }
        let text = fs::read_to_string(self.catalog_path())?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn save_catalog(&self, catalog: &Catalog) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        let mut catalog = catalog.clone();
        catalog.updated_at = Utc::now();
        catalog
            .recordings
            .sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));
        let text = serde_json::to_string_pretty(&catalog)?;
        fs::write(self.catalog_path(), text)?;
        Ok(())
    }

    pub fn recording_dir(&self, recording: &DeviceRecording) -> PathBuf {
        self.root.join(relative_dir(recording))
    }

    pub fn find<'a>(&self, catalog: &'a Catalog, id: &str) -> Result<&'a ArchivedRecording> {
        catalog
            .recordings
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| Error::NotArchived(id.to_string()))
    }

    pub fn import_recording(
        &self,
        device: &DeviceInfo,
        recording: &DeviceRecording,
    ) -> Result<ArchivedRecording> {
        let mut catalog = self.load_catalog()?;
        if let Some(existing) = catalog.recordings.iter().find(|r| r.id == recording.id) {
            return Ok(existing.clone());
        }

        let audio = decode_asr_file(&recording.source_path)?;
        if let Some(existing) = catalog.recordings.iter().find(|r| r.sha256 == audio.sha256) {
            return Ok(existing.clone());
        }

        let rel = relative_dir(recording);
        let dir = self.root.join(&rel);
        fs::create_dir_all(&dir)?;

        let asr_dest = dir.join("source.asr");
        fs::copy(&recording.source_path, &asr_dest)?;
        write_ogg_opus(&dir.join("audio.ogg"), &audio)?;

        let archived = ArchivedRecording {
            id: recording.id.clone(),
            kind: recording.kind,
            started_at: recording.started_at,
            duration_secs: audio.duration_secs(),
            frame_count: audio.frame_count() as u64,
            size_bytes: audio.size_bytes,
            sha256: audio.sha256,
            source_name: recording
                .source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("recording.ASR")
                .to_string(),
            device_serial: device.serial.clone(),
            relative_dir: rel,
            archived_at: Utc::now(),
            memo: Memo::from_recording(recording),
        };

        write_meta(&dir, &archived)?;
        write_memo_markdown(&dir, &archived)?;

        catalog.recordings.push(archived.clone());
        self.save_catalog(&catalog)?;
        self.write_device_snapshot(device)?;
        Ok(archived)
    }

    pub fn import_all(
        &self,
        device: &DeviceInfo,
        recordings: &[DeviceRecording],
    ) -> Result<Vec<ArchivedRecording>> {
        let mut imported = Vec::new();
        for recording in recordings {
            imported.push(self.import_recording(device, recording)?);
        }
        Ok(imported)
    }

    pub fn update_memo(&self, id: &str, memo: Memo) -> Result<ArchivedRecording> {
        let mut catalog = self.load_catalog()?;
        let archived = catalog
            .recordings
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| Error::NotArchived(id.to_string()))?;
        archived.memo = memo;
        let snapshot = archived.clone();
        let dir = self.root.join(&snapshot.relative_dir);
        write_meta(&dir, &snapshot)?;
        write_memo_markdown(&dir, &snapshot)?;
        self.save_catalog(&catalog)?;
        Ok(snapshot)
    }

    pub fn audio_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.root.join(&archived.relative_dir).join("audio.ogg")
    }

    pub fn recording_dir_for(&self, archived: &ArchivedRecording) -> PathBuf {
        self.root.join(&archived.relative_dir)
    }

    pub fn transcript_json_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.recording_dir_for(archived).join("transcript.json")
    }

    pub fn transcript_markdown_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.recording_dir_for(archived).join("transcript.md")
    }

    fn write_device_snapshot(&self, device: &DeviceInfo) -> Result<()> {
        let path = self.root.join("device.json");
        fs::write(path, serde_json::to_string_pretty(device)?)?;
        Ok(())
    }
}

fn relative_dir(recording: &DeviceRecording) -> String {
    format!(
        "recordings/{}/{}/{:02}/{:02}/{}",
        recording.kind.folder(),
        recording.started_at.year(),
        recording.started_at.month(),
        recording.started_at.day(),
        recording.id
    )
}

fn write_meta(dir: &Path, archived: &ArchivedRecording) -> Result<()> {
    fs::write(
        dir.join("meta.json"),
        serde_json::to_string_pretty(archived)?,
    )?;
    Ok(())
}

fn write_memo_markdown(dir: &Path, archived: &ArchivedRecording) -> Result<()> {
    let tags = archived.memo.tags.join(", ");
    let people = archived.memo.people.join(", ");
    let body = format!(
        "---\n\
id: {id}\n\
kind: {kind}\n\
started_at: {started}\n\
duration_secs: {duration:.2}\n\
status: {status}\n\
title: {title}\n\
project: {project}\n\
tags: [{tags}]\n\
people: [{people}]\n\
---\n\n\
# {title}\n\n\
{summary}\n\n\
{notes}\n",
        id = archived.id,
        kind = archived.kind,
        started = archived.started_at.to_rfc3339(),
        duration = archived.duration_secs,
        status = archived.memo.status,
        title = archived.memo.title,
        project = archived.memo.project,
        tags = tags,
        people = people,
        summary = archived.memo.summary,
        notes = archived.memo.notes,
    );
    fs::write(dir.join("memo.md"), body)?;
    Ok(())
}

pub fn format_duration(seconds: f64) -> String {
    let total = seconds.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else {
        format!("{m}m {s:02}s")
    }
}

pub fn split_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::list_recordings;

    #[test]
    fn imports_smallest_device_file_if_present() {
        let Ok(device) = crate::device::discover_first() else {
            return;
        };
        let recordings = list_recordings(&device).unwrap();
        let Some(smallest) = recordings.iter().min_by_key(|r| r.size_bytes).cloned() else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let archive = Archive::open(tmp.path()).unwrap();
        let imported = archive.import_recording(&device, &smallest).unwrap();
        assert_eq!(imported.id, smallest.id);
        assert!(archive.audio_path(&imported).exists());
        let catalog = archive.load_catalog().unwrap();
        assert_eq!(catalog.recordings.len(), 1);

        let mut memo = imported.memo.clone();
        memo.title = "Short call".into();
        memo.tags = vec!["call".into(), "test".into()];
        let updated = archive.update_memo(&imported.id, memo).unwrap();
        assert_eq!(updated.memo.title, "Short call");
    }
}
