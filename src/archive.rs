use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};

use crate::asr::decode_asr_file;
use crate::device::{delete_recording, DeviceInfo, DeviceRecording, RecordingKind};
use crate::error::{Error, Result};
use crate::ogg::write_ogg_opus;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memo {
    pub title: String,
    #[serde(default)]
    pub topic: String,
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
            topic: String::new(),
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
            self.memo.topic.as_str(),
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
    /// When set, new transcripts are written under `{transcripts_root}/{id}/`.
    pub transcripts_root: Option<PathBuf>,
}

impl Archive {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        Self::open_configured(root, None)
    }

    pub fn open_configured(
        root: impl Into<PathBuf>,
        transcripts_root: Option<PathBuf>,
    ) -> Result<Self> {
        let archive = Self {
            root: root.into(),
            transcripts_root,
        };
        fs::create_dir_all(archive.recordings_dir())?;
        if let Some(transcripts_root) = &archive.transcripts_root {
            fs::create_dir_all(transcripts_root)?;
        }
        if !archive.catalog_path().exists() {
            archive.save_catalog(&Catalog::default())?;
        }
        let _ = archive.ensure_index();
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

    pub fn index_path(&self) -> PathBuf {
        self.root.join("archive.sqlite")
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
        write_memo_markdown(&dir, &archived, None)?;

        catalog.recordings.push(archived.clone());
        self.save_catalog(&catalog)?;
        self.write_device_snapshot(device)?;
        let _ = self.index_recording(&archived);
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
        write_memo_markdown(&dir, &snapshot, None)?;
        self.save_catalog(&catalog)?;
        let _ = self.index_recording(&snapshot);
        Ok(snapshot)
    }

    pub fn timeline_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.recording_dir_for(archived).join("timeline.json")
    }

    pub fn rewrite_memo_files(&self, archived: &ArchivedRecording) -> Result<()> {
        let dir = self.recording_dir_for(archived);
        write_meta(&dir, archived)?;
        write_memo_markdown(&dir, archived, None)?;
        Ok(())
    }

    pub fn audio_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.root.join(&archived.relative_dir).join("audio.ogg")
    }

    pub fn source_asr_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.root.join(&archived.relative_dir).join("source.asr")
    }

    /// Remove archived recordings from the USB volume so the Note can record again.
    ///
    /// A device file is deleted only when the catalog still has that id, the local
    /// `source.asr` copy exists, and the device bytes match the archived SHA-256.
    /// Unarchived recordings stay on the device.
    pub fn remove_archived_from_device(
        &self,
        device: &DeviceInfo,
        recordings: &[DeviceRecording],
    ) -> Result<DeviceClearReport> {
        let catalog = self.load_catalog()?;
        let mut report = DeviceClearReport::default();
        for recording in recordings {
            match self.remove_one_archived_from_device(device, &catalog, recording) {
                Ok(RemoveOutcome::Removed) => report.removed.push(recording.id.clone()),
                Ok(RemoveOutcome::KeptUnarchived) => {
                    report.kept_unarchived.push(recording.id.clone())
                }
                Err(err) => report.failed.push((recording.id.clone(), err.to_string())),
            }
        }
        Ok(report)
    }

    fn remove_one_archived_from_device(
        &self,
        device: &DeviceInfo,
        catalog: &Catalog,
        recording: &DeviceRecording,
    ) -> Result<RemoveOutcome> {
        let Some(archived) = catalog.recordings.iter().find(|r| r.id == recording.id) else {
            return Ok(RemoveOutcome::KeptUnarchived);
        };
        let source = self.source_asr_path(archived);
        if !source.is_file() {
            return Err(Error::ArchiveCopyMissing(recording.id.clone()));
        }
        let audio = decode_asr_file(&recording.source_path)?;
        if audio.sha256 != archived.sha256 {
            return Err(Error::ArchiveMismatch(recording.id.clone()));
        }
        delete_recording(device, recording)?;
        Ok(RemoveOutcome::Removed)
    }

    pub fn recording_dir_for(&self, archived: &ArchivedRecording) -> PathBuf {
        self.root.join(&archived.relative_dir)
    }

    pub fn transcript_json_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.resolve_transcript_file(archived, "transcript.json")
    }

    pub fn transcript_markdown_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.resolve_transcript_file(archived, "transcript.md")
    }

    pub fn transcript_write_dir(&self, archived: &ArchivedRecording) -> PathBuf {
        if let Some(root) = &self.transcripts_root {
            root.join(&archived.id)
        } else {
            self.recording_dir_for(archived)
        }
    }

    pub fn transcript_write_json_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.transcript_write_dir(archived).join("transcript.json")
    }

    pub fn transcript_write_markdown_path(&self, archived: &ArchivedRecording) -> PathBuf {
        self.transcript_write_dir(archived).join("transcript.md")
    }

    fn resolve_transcript_file(&self, archived: &ArchivedRecording, name: &str) -> PathBuf {
        let preferred = self.transcript_write_dir(archived).join(name);
        if preferred.exists() {
            return preferred;
        }
        if self.transcripts_root.is_some() {
            let legacy = self.recording_dir_for(archived).join(name);
            if legacy.exists() {
                return legacy;
            }
        }
        preferred
    }

    fn write_device_snapshot(&self, device: &DeviceInfo) -> Result<()> {
        let path = self.root.join("device.json");
        fs::write(path, serde_json::to_string_pretty(device)?)?;
        Ok(())
    }

    pub fn ensure_index(&self) -> Result<crate::index::SearchIndex> {
        let index = crate::index::SearchIndex::open(&self.root)?;
        let catalog = self.load_catalog()?;
        let listed = index.list().unwrap_or_default();
        if listed.len() != catalog.recordings.len() || !self.index_path().exists() {
            index.rebuild(self)?;
        }
        Ok(index)
    }

    pub fn rebuild_index(&self) -> Result<usize> {
        crate::index::SearchIndex::open(&self.root)?.rebuild(self)
    }

    pub fn index_recording(&self, recording: &ArchivedRecording) -> Result<()> {
        crate::index::SearchIndex::open(&self.root)?.upsert(self, recording)
    }

    pub fn search_index(&self, query: &str, limit: usize) -> Result<Vec<crate::index::SearchHit>> {
        let index = self.ensure_index()?;
        index.search(query, limit)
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

fn write_memo_markdown(
    dir: &Path,
    archived: &ArchivedRecording,
    timeline: Option<&crate::timeline::Timeline>,
) -> Result<()> {
    let tags = archived.memo.tags.join(", ");
    let people = archived.memo.people.join(", ");
    let loaded;
    let timeline = if let Some(timeline) = timeline {
        timeline
    } else {
        loaded =
            crate::timeline::load_timeline_file(&dir.join("timeline.json")).unwrap_or_default();
        &loaded
    };
    let timeline_section = crate::timeline::timeline_markdown(timeline);
    let body = format!(
        "---\n\
id: {id}\n\
kind: {kind}\n\
started_at: {started}\n\
duration_secs: {duration:.2}\n\
status: {status}\n\
title: {title}\n\
topic: {topic}\n\
project: {project}\n\
tags: [{tags}]\n\
people: [{people}]\n\
---\n\n\
# {title}\n\n\
{summary}\n\n\
{notes}\n\n\
{timeline_section}",
        id = archived.id,
        kind = archived.kind,
        started = archived.started_at.to_rfc3339(),
        duration = archived.duration_secs,
        status = archived.memo.status,
        title = archived.memo.title,
        topic = archived.memo.topic,
        project = archived.memo.project,
        tags = tags,
        people = people,
        summary = archived.memo.summary,
        notes = archived.memo.notes,
        timeline_section = timeline_section,
    );
    fs::write(dir.join("memo.md"), body)?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct DeviceClearReport {
    pub removed: Vec<String>,
    pub kept_unarchived: Vec<String>,
    pub failed: Vec<(String, String)>,
}

impl DeviceClearReport {
    pub fn summary(&self) -> String {
        let mut parts = vec![format!(
            "removed {} archived recording(s) from the device",
            self.removed.len()
        )];
        if !self.kept_unarchived.is_empty() {
            parts.push(format!(
                "kept {} unarchived recording(s)",
                self.kept_unarchived.len()
            ));
        }
        if !self.failed.is_empty() {
            parts.push(format!("{} failed", self.failed.len()));
        }
        parts.join(" · ")
    }
}

enum RemoveOutcome {
    Removed,
    KeptUnarchived,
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

    #[test]
    fn custom_transcripts_dir_is_preferred_but_legacy_files_still_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        let transcripts = tmp.path().join("transcripts");
        let archive =
            Archive::open_configured(tmp.path().join("archive"), Some(transcripts.clone()))
                .unwrap();
        let archived = ArchivedRecording {
            id: "1795635608".into(),
            kind: crate::device::RecordingKind::Note,
            started_at: chrono::Utc::now(),
            duration_secs: 1.0,
            frame_count: 50,
            size_bytes: 4000,
            sha256: "abc".into(),
            source_name: "1795635608.ASR".into(),
            device_serial: "TEST".into(),
            relative_dir: "recordings/notes/2026/11/10/1795635608".into(),
            archived_at: chrono::Utc::now(),
            memo: Memo {
                title: "Note".into(),
                topic: String::new(),
                tags: Vec::new(),
                people: Vec::new(),
                project: String::new(),
                summary: String::new(),
                notes: String::new(),
                status: MemoStatus::Inbox,
            },
        };

        let write_path = archive.transcript_write_json_path(&archived);
        assert_eq!(
            write_path,
            transcripts.join("1795635608").join("transcript.json")
        );
        assert_eq!(archive.transcript_json_path(&archived), write_path);

        let legacy = archive.recording_dir_for(&archived).join("transcript.json");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, "{}").unwrap();
        assert_eq!(archive.transcript_json_path(&archived), legacy);

        fs::create_dir_all(write_path.parent().unwrap()).unwrap();
        fs::write(&write_path, "{}").unwrap();
        assert_eq!(archive.transcript_json_path(&archived), write_path);
    }

    fn write_fake_volume(root: &Path) -> crate::device::DeviceInfo {
        fs::create_dir_all(root.join("NOTES").join("20261110")).unwrap();
        fs::create_dir_all(root.join("CALLS").join("20261117")).unwrap();
        fs::write(
            root.join("MODEL.txt"),
            "PLAUD NOTE V1.0\nSerial No.: TEST\n",
        )
        .unwrap();
        let sample = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/sample.asr");
        fs::copy(&sample, root.join("NOTES/20261110/1794325208.ASR")).unwrap();
        fs::copy(&sample, root.join("CALLS/20261117/1794906455.ASR")).unwrap();
        crate::device::open_device(root).unwrap()
    }

    #[test]
    fn removes_only_archived_recordings_from_the_device() {
        let device_tmp = tempfile::tempdir().unwrap();
        let device = write_fake_volume(device_tmp.path());
        let recordings = list_recordings(&device).unwrap();
        assert_eq!(recordings.len(), 2);

        let archive_tmp = tempfile::tempdir().unwrap();
        let archive = Archive::open(archive_tmp.path()).unwrap();
        let note = recordings
            .iter()
            .find(|r| r.kind == crate::device::RecordingKind::Note)
            .cloned()
            .unwrap();
        archive.import_recording(&device, &note).unwrap();

        let report = archive
            .remove_archived_from_device(&device, &recordings)
            .unwrap();
        assert_eq!(report.removed, vec![note.id.clone()]);
        assert_eq!(report.kept_unarchived.len(), 1);
        assert!(report.failed.is_empty());
        assert!(!note.source_path.exists());
        assert!(archive
            .source_asr_path(&archive.load_catalog().unwrap().recordings[0])
            .is_file());

        let remaining = list_recordings(&device).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].kind, crate::device::RecordingKind::Call);
    }

    #[test]
    fn refuses_to_remove_when_archive_copy_is_missing() {
        let device_tmp = tempfile::tempdir().unwrap();
        let device = write_fake_volume(device_tmp.path());
        let recordings = list_recordings(&device).unwrap();
        let note = recordings
            .iter()
            .find(|r| r.kind == crate::device::RecordingKind::Note)
            .cloned()
            .unwrap();

        let archive_tmp = tempfile::tempdir().unwrap();
        let archive = Archive::open(archive_tmp.path()).unwrap();
        let imported = archive.import_recording(&device, &note).unwrap();
        fs::remove_file(archive.source_asr_path(&imported)).unwrap();

        let report = archive
            .remove_archived_from_device(&device, std::slice::from_ref(&note))
            .unwrap();
        assert!(report.removed.is_empty());
        assert_eq!(report.failed.len(), 1);
        assert!(note.source_path.exists());
    }
}
