use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::archive::{Archive, ArchivedRecording};
use crate::error::{Error, Result};
use crate::speech::format_timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkerKind {
    Decision,
    Exchange,
    Status,
}

impl MarkerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Exchange => "exchange",
            Self::Status => "status",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "decision" | "decisions" => Ok(Self::Decision),
            "exchange" | "exchanges" => Ok(Self::Exchange),
            "status" => Ok(Self::Status),
            other => Err(Error::Message(format!(
                "unknown timeline mark kind {other}; use decision, exchange, or status"
            ))),
        }
    }
}

impl std::fmt::Display for MarkerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MarkerState {
    #[default]
    Open,
    Done,
}

impl MarkerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "done" | "closed" | "resolved" => Self::Done,
            _ => Self::Open,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Open => Self::Done,
            Self::Done => Self::Open,
        }
    }
}

impl std::fmt::Display for MarkerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimelineMarker {
    pub id: String,
    pub at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    pub kind: MarkerKind,
    pub title: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub state: MarkerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

impl TimelineMarker {
    pub fn span_end(&self) -> f64 {
        self.end.unwrap_or(self.at + 8.0).max(self.at + 0.4)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Timeline {
    pub version: u32,
    pub recording_id: String,
    #[serde(default)]
    pub markers: Vec<TimelineMarker>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            version: 1,
            recording_id: String::new(),
            markers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimelineCounts {
    pub decisions: usize,
    pub exchanges: usize,
    pub statuses: usize,
    pub open: usize,
}

impl Timeline {
    pub fn empty(recording_id: impl Into<String>) -> Self {
        Self {
            version: 1,
            recording_id: recording_id.into(),
            markers: Vec::new(),
        }
    }

    pub fn normalize(&mut self) {
        if self.version == 0 {
            self.version = 1;
        }
        for marker in &mut self.markers {
            if marker.at < 0.0 {
                marker.at = 0.0;
            }
            if let Some(end) = marker.end {
                if end < marker.at {
                    marker.end = Some(marker.at);
                }
            }
            if marker.title.trim().is_empty() {
                marker.title = marker.kind.as_str().to_string();
            }
        }
        self.markers
            .sort_by(|a, b| a.at.total_cmp(&b.at).then(a.id.cmp(&b.id)));
    }

    pub fn counts(&self) -> TimelineCounts {
        let mut counts = TimelineCounts::default();
        for marker in &self.markers {
            match marker.kind {
                MarkerKind::Decision => counts.decisions += 1,
                MarkerKind::Exchange => counts.exchanges += 1,
                MarkerKind::Status => counts.statuses += 1,
            }
            if marker.state == MarkerState::Open {
                counts.open += 1;
            }
        }
        counts
    }

    pub fn next_id(&self) -> String {
        let next = self
            .markers
            .iter()
            .filter_map(|marker| marker.id.strip_prefix('m')?.parse::<u32>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        format!("m{next}")
    }

    pub fn add_marker(&mut self, mut marker: TimelineMarker) -> String {
        if marker.id.trim().is_empty() {
            marker.id = self.next_id();
        }
        let id = marker.id.clone();
        self.markers.push(marker);
        self.normalize();
        id
    }

    pub fn marker_mut(&mut self, id: &str) -> Option<&mut TimelineMarker> {
        self.markers.iter_mut().find(|marker| marker.id == id)
    }

    pub fn remove_marker(&mut self, id: &str) -> bool {
        let before = self.markers.len();
        self.markers.retain(|marker| marker.id != id);
        before != self.markers.len()
    }
}

impl TimelineCounts {
    pub fn total(self) -> usize {
        self.decisions + self.exchanges + self.statuses
    }

    pub fn label(self) -> String {
        if self.total() == 0 {
            return "no marks".into();
        }
        format!(
            "{} decision{} · {} exchange{} · {} status",
            self.decisions,
            if self.decisions == 1 { "" } else { "s" },
            self.exchanges,
            if self.exchanges == 1 { "" } else { "s" },
            self.statuses
        )
    }
}

pub fn load_timeline_file(path: &Path) -> Result<Timeline> {
    if !path.exists() {
        return Ok(Timeline::default());
    }
    let text = fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Ok(Timeline::default());
    }
    let mut timeline: Timeline = serde_json::from_str(&text)?;
    timeline.normalize();
    Ok(timeline)
}

pub fn load_archived_timeline(archive: &Archive, archived: &ArchivedRecording) -> Result<Timeline> {
    let mut timeline = load_timeline_file(&archive.timeline_path(archived))?;
    if timeline.recording_id.is_empty() {
        timeline.recording_id = archived.id.clone();
    }
    Ok(timeline)
}

pub fn save_timeline(
    archive: &Archive,
    id: &str,
    mut timeline: Timeline,
) -> Result<(ArchivedRecording, Timeline)> {
    let catalog = archive.load_catalog()?;
    let archived = archive.find(&catalog, id)?.clone();
    timeline.recording_id = archived.id.clone();
    timeline.normalize();
    let path = archive.timeline_path(&archived);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&timeline)?;
    fs::write(&path, text + "\n")?;
    archive.rewrite_memo_files(&archived)?;
    let _ = archive.index_recording(&archived);
    Ok((archived, timeline))
}

pub fn timeline_markdown(timeline: &Timeline) -> String {
    if timeline.markers.is_empty() {
        return String::new();
    }
    let mut body = String::from("## Timeline\n\n");
    for marker in &timeline.markers {
        body.push_str(&format!(
            "- [{}] **{}** · {} · {} — {}",
            format_timestamp(marker.at),
            marker.kind,
            marker.state,
            marker
                .speaker
                .as_deref()
                .filter(|speaker| !speaker.is_empty())
                .unwrap_or("unassigned"),
            marker.title.trim()
        ));
        if !marker.note.trim().is_empty() {
            body.push_str(&format!(" ({})", marker.note.trim()));
        }
        body.push('\n');
    }
    body.push('\n');
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{Catalog, Memo, MemoStatus};
    use crate::device::RecordingKind;
    use chrono::{TimeZone, Utc};

    fn sample_archive() -> (tempfile::TempDir, Archive, ArchivedRecording) {
        let tmp = tempfile::tempdir().unwrap();
        let archive = Archive::open(tmp.path()).unwrap();
        let archived = ArchivedRecording {
            id: "42".into(),
            kind: RecordingKind::Note,
            started_at: Utc.with_ymd_and_hms(2026, 11, 10, 15, 40, 8).unwrap(),
            duration_secs: 120.0,
            frame_count: 6000,
            size_bytes: 480000,
            sha256: "abc".into(),
            source_name: "42.ASR".into(),
            device_serial: "serial".into(),
            relative_dir: "recordings/notes/2026/11/10/42".into(),
            archived_at: Utc::now(),
            memo: Memo {
                title: "Planning".into(),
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
        (tmp, archive, archived)
    }

    #[test]
    fn adds_sorts_and_counts_marks() {
        let mut timeline = Timeline::empty("42");
        timeline.add_marker(TimelineMarker {
            id: String::new(),
            at: 30.0,
            end: Some(36.0),
            kind: MarkerKind::Status,
            title: "Waiting on review".into(),
            note: String::new(),
            state: MarkerState::Open,
            speaker: None,
        });
        timeline.add_marker(TimelineMarker {
            id: String::new(),
            at: 12.5,
            end: None,
            kind: MarkerKind::Decision,
            title: "Ship the draft".into(),
            note: "Keep the Friday date".into(),
            state: MarkerState::Open,
            speaker: Some("Speaker 1".into()),
        });
        assert_eq!(timeline.markers[0].kind, MarkerKind::Decision);
        assert_eq!(timeline.markers[0].id, "m2");
        let counts = timeline.counts();
        assert_eq!(counts.decisions, 1);
        assert_eq!(counts.statuses, 1);
        assert_eq!(counts.open, 2);
        assert!(timeline.remove_marker("m1"));
        assert_eq!(timeline.markers.len(), 1);
    }

    #[test]
    fn save_and_load_roundtrip_writes_memo_section() {
        let (_tmp, archive, archived) = sample_archive();
        let mut timeline = Timeline::empty("42");
        timeline.add_marker(TimelineMarker {
            id: String::new(),
            at: 8.0,
            end: Some(14.0),
            kind: MarkerKind::Exchange,
            title: "Clarify the owner".into(),
            note: String::new(),
            state: MarkerState::Done,
            speaker: Some("Speaker 2".into()),
        });
        let (_, saved) = save_timeline(&archive, "42", timeline).unwrap();
        assert_eq!(saved.markers[0].id, "m1");
        let loaded = load_archived_timeline(&archive, &archived).unwrap();
        assert_eq!(loaded.markers[0].title, "Clarify the owner");
        let memo =
            fs::read_to_string(archive.recording_dir_for(&archived).join("memo.md")).unwrap();
        assert!(memo.contains("## Timeline"));
        assert!(memo.contains("Clarify the owner"));
    }

    #[test]
    fn parses_marker_kinds() {
        assert_eq!(MarkerKind::parse("Decision").unwrap(), MarkerKind::Decision);
        assert_eq!(
            MarkerKind::parse("exchanges").unwrap(),
            MarkerKind::Exchange
        );
        assert!(MarkerKind::parse("highlight").is_err());
    }
}
