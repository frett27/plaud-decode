use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::asr::inspect_asr_file;
use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordingKind {
    Note,
    Call,
}

impl RecordingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Call => "call",
        }
    }

    pub fn folder(self) -> &'static str {
        match self {
            Self::Note => "notes",
            Self::Call => "calls",
        }
    }

    pub fn from_device_dir(name: &str) -> Option<Self> {
        match name.to_ascii_uppercase().as_str() {
            "NOTES" => Some(Self::Note),
            "CALLS" => Some(Self::Call),
            _ => None,
        }
    }
}

impl std::fmt::Display for RecordingKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub mount: PathBuf,
    pub model: String,
    pub firmware: String,
    pub serial: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecording {
    pub id: String,
    pub kind: RecordingKind,
    pub started_at: DateTime<Utc>,
    pub source_path: PathBuf,
    pub size_bytes: u64,
    pub frame_count: u64,
    pub duration_secs: f64,
}

impl DeviceRecording {
    pub fn default_title(&self) -> String {
        format!(
            "{} {}",
            match self.kind {
                RecordingKind::Note => "Note",
                RecordingKind::Call => "Call",
            },
            self.started_at.format("%Y-%m-%d %H:%M")
        )
    }
}

pub fn discover_devices() -> Result<Vec<DeviceInfo>> {
    let mut found = Vec::new();
    for root in candidate_roots() {
        if !root.exists() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if let Ok(info) = open_device(&path) {
                        found.push(info);
                    }
                    if let Ok(children) = fs::read_dir(&path) {
                        for child in children.flatten() {
                            let child_path = child.path();
                            if child_path.is_dir() {
                                if let Ok(info) = open_device(&child_path) {
                                    found.push(info);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(info) = open_device(&root) {
            found.push(info);
        }
    }
    found.sort_by(|a, b| a.mount.cmp(&b.mount));
    found.dedup_by(|a, b| a.mount == b.mount);
    Ok(found)
}

pub fn discover_first() -> Result<DeviceInfo> {
    discover_devices()?
        .into_iter()
        .next()
        .ok_or(Error::DeviceNotFound)
}

pub fn open_device(path: &Path) -> Result<DeviceInfo> {
    if !is_plaud_volume(path) {
        return Err(Error::NotADevice(path.to_path_buf()));
    }
    let (model, firmware, serial) = read_model_txt(path);
    Ok(DeviceInfo {
        mount: path.to_path_buf(),
        model,
        firmware,
        serial,
    })
}

pub fn list_recordings(device: &DeviceInfo) -> Result<Vec<DeviceRecording>> {
    let mut recordings = Vec::new();
    for kind_dir in ["NOTES", "CALLS"] {
        let dir = device.mount.join(kind_dir);
        if !dir.is_dir() {
            continue;
        }
        let kind = RecordingKind::from_device_dir(kind_dir).unwrap();
        for entry in WalkDir::new(&dir).into_iter().filter_map(|e| e.ok()) {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_uppercase();
            if ext != "ASR" {
                continue;
            }
            if let Some(recording) = recording_from_path(path, kind)? {
                recordings.push(recording);
            }
        }
    }
    recordings.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));
    Ok(recordings)
}

fn recording_from_path(path: &Path, kind: RecordingKind) -> Result<Option<DeviceRecording>> {
    let stem = match path.file_stem().and_then(|s| s.to_str()) {
        Some(stem) => stem,
        None => return Ok(None),
    };
    let timestamp: i64 = match stem.parse() {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let started_at = Utc
        .timestamp_opt(timestamp, 0)
        .single()
        .unwrap_or_else(Utc::now);
    let (size_bytes, frame_count, duration_secs) = inspect_asr_file(path)?;
    Ok(Some(DeviceRecording {
        id: stem.to_string(),
        kind,
        started_at,
        source_path: path.to_path_buf(),
        size_bytes,
        frame_count,
        duration_secs,
    }))
}

fn is_plaud_volume(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let model = path.join("MODEL.txt");
    if model.is_file() {
        if let Ok(text) = fs::read_to_string(&model) {
            if text.to_ascii_uppercase().contains("PLAUD") {
                return true;
            }
        }
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_uppercase();
    name.contains("PLAUD") && (path.join("NOTES").is_dir() || path.join("CALLS").is_dir())
}

fn read_model_txt(path: &Path) -> (String, String, String) {
    let text = fs::read_to_string(path.join("MODEL.txt")).unwrap_or_default();
    let mut model = "PLAUD NOTE".to_string();
    let mut firmware = String::new();
    let mut serial = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Serial No.:") {
            serial = rest.trim().to_string();
            continue;
        }
        if line.to_ascii_uppercase().starts_with("PLAUD") {
            if let Some((name, version)) = line.split_once(" V") {
                model = name.trim().to_string();
                firmware = format!("V{version}").trim().to_string();
            } else {
                model = line.to_string();
            }
        }
    }
    if firmware.is_empty() {
        firmware = text.lines().next().unwrap_or("").trim().to_string();
    }
    (model, firmware, serial)
}

fn candidate_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/run/media"),
        PathBuf::from("/media"),
        PathBuf::from("/mnt"),
        PathBuf::from("/Volumes"),
    ];
    if let Ok(user) = std::env::var("USER") {
        roots.push(PathBuf::from(format!("/run/media/{user}")));
        roots.push(PathBuf::from(format!("/media/{user}")));
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connected_device_if_present() {
        let Ok(info) = discover_first() else {
            return;
        };
        assert!(!info.model.is_empty());
        let recordings = list_recordings(&info).unwrap();
        if recordings.is_empty() {
            return;
        }
        assert!(recordings
            .iter()
            .any(|r| r.kind == RecordingKind::Note || r.kind == RecordingKind::Call));
    }
}
