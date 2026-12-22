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

/// Delete one `.ASR` recording from the USB volume.
///
/// The path must sit under `NOTES/` or `CALLS/` on this mount. Empty date folders
/// left behind are removed; `NOTES/`, `CALLS/`, and `MODEL.txt` stay in place.
pub fn delete_recording(device: &DeviceInfo, recording: &DeviceRecording) -> Result<()> {
    assert_device_asr_path(device, &recording.source_path)?;
    fs::remove_file(&recording.source_path)?;
    remove_empty_date_dir(device, recording.source_path.parent());
    Ok(())
}

fn assert_device_asr_path(device: &DeviceInfo, path: &Path) -> Result<()> {
    let mount = device.mount.canonicalize()?;
    let canon = path
        .canonicalize()
        .map_err(|_| Error::UnsafeDevicePath(path.to_path_buf()))?;
    if !canon.starts_with(&mount) {
        return Err(Error::UnsafeDevicePath(path.to_path_buf()));
    }
    let relative = canon
        .strip_prefix(&mount)
        .map_err(|_| Error::UnsafeDevicePath(path.to_path_buf()))?;
    let mut components = relative.components();
    let Some(kind_dir) = components.next().and_then(|c| c.as_os_str().to_str()) else {
        return Err(Error::UnsafeDevicePath(path.to_path_buf()));
    };
    if RecordingKind::from_device_dir(kind_dir).is_none() {
        return Err(Error::UnsafeDevicePath(path.to_path_buf()));
    }
    let ext = canon
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_uppercase();
    if ext != "ASR" || !canon.is_file() {
        return Err(Error::UnsafeDevicePath(path.to_path_buf()));
    }
    Ok(())
}

fn remove_empty_date_dir(device: &DeviceInfo, parent: Option<&Path>) {
    let Some(parent) = parent else {
        return;
    };
    let notes = device.mount.join("NOTES");
    let calls = device.mount.join("CALLS");
    if parent == notes || parent == calls || parent == device.mount {
        return;
    }
    if parent
        .parent()
        .is_some_and(|grand| grand == notes || grand == calls)
    {
        let _ = fs::remove_dir(parent);
    }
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

    fn write_fake_volume(root: &Path) -> DeviceInfo {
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
        open_device(root).unwrap()
    }

    #[test]
    fn deletes_asr_file_and_empty_date_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let device = write_fake_volume(tmp.path());
        let recordings = list_recordings(&device).unwrap();
        assert_eq!(recordings.len(), 2);
        let note = recordings
            .iter()
            .find(|r| r.kind == RecordingKind::Note)
            .unwrap();
        delete_recording(&device, note).unwrap();
        assert!(!note.source_path.exists());
        assert!(!tmp.path().join("NOTES/20261110").exists());
        assert!(tmp.path().join("NOTES").is_dir());
        assert_eq!(list_recordings(&device).unwrap().len(), 1);
    }

    #[test]
    fn refuses_to_delete_outside_notes_or_calls() {
        let tmp = tempfile::tempdir().unwrap();
        let device = write_fake_volume(tmp.path());
        let outsider = DeviceRecording {
            id: "1".into(),
            kind: RecordingKind::Note,
            started_at: Utc::now(),
            source_path: tmp.path().join("MODEL.txt"),
            size_bytes: 1,
            frame_count: 0,
            duration_secs: 0.0,
        };
        let err = delete_recording(&device, &outsider).unwrap_err();
        assert!(matches!(err, Error::UnsafeDevicePath(_)));
        assert!(tmp.path().join("MODEL.txt").is_file());
    }
}
