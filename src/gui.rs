use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Instant;

use anyhow::Result;
use eframe::egui::{self, Color32, RichText, ScrollArea, Vec2};
use plaud_decode::archive::{format_duration, split_csv};
use plaud_decode::debug::{self, DebugHub, FrameSample, GuiSnapshot};
use plaud_decode::device::{discover_first, list_recordings, open_device};
use plaud_decode::speech::{
    consolidate_transcript_into_memo, format_timestamp, load_archived_transcript, save_transcript,
    transcribe_archived, TranscribeOptions,
};
use plaud_decode::{
    Archive, ArchivedRecording, ClipPlayer, DeviceClearReport, DeviceInfo, DeviceRecording, Memo,
    MemoStatus, Preferences, RecordingKind, ResumeConfig, ResumeProvider, Transcript,
};

pub fn run(device_path: Option<PathBuf>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([960.0, 640.0])
            .with_title("Plaud Archive"),
        ..Default::default()
    };
    let hub = DebugHub::new();
    debug::start_server(hub.clone()).map_err(|err| anyhow::anyhow!("{err}"))?;
    eframe::run_native(
        "Plaud Archive",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            cc.egui_ctx.all_styles_mut(|style| {
                style.spacing.scroll.floating = false;
                style.spacing.scroll.bar_width = 10.0;
            });
            Ok(Box::new(PlaudApp::new(device_path, hub)))
        }),
    )
    .map_err(|err| anyhow::anyhow!("failed to start GUI: {err}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceTab {
    Device,
    Archive,
}

enum WorkerMsg {
    Imported(Box<std::result::Result<ArchivedRecording, String>>),
    ImportDone,
    Transcribed(Box<std::result::Result<ArchivedRecording, String>>),
    Cleared(Box<std::result::Result<DeviceClearReport, String>>),
    Status(String),
}

struct TranscriptDraft {
    id: String,
    transcript: Transcript,
    dirty: bool,
    selected_segment: Option<usize>,
    query: String,
}

struct PrefsDraft {
    data_dir: String,
    archive_dir: String,
    transcripts_with_archive: bool,
    transcripts_dir: String,
    resume_provider: ResumeProvider,
    resume_url: String,
    resume_model: String,
    resume_api_key: String,
}

impl PrefsDraft {
    fn from_preferences(prefs: &Preferences) -> Self {
        Self {
            data_dir: prefs.data_dir.display().to_string(),
            archive_dir: prefs.archive_dir.display().to_string(),
            transcripts_with_archive: prefs.transcripts_dir.is_none(),
            transcripts_dir: prefs
                .transcripts_dir
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| prefs.archive_dir.join("transcripts").display().to_string()),
            resume_provider: prefs.resume.provider,
            resume_url: prefs.resume.base_url.clone(),
            resume_model: prefs.resume.model.clone(),
            resume_api_key: prefs.resume.api_key.clone().unwrap_or_default(),
        }
    }
}

struct PlaudApp {
    archive: Archive,
    prefs: Preferences,
    prefs_open: bool,
    prefs_draft: PrefsDraft,
    device_path: Option<PathBuf>,
    device: Option<DeviceInfo>,
    device_recordings: Vec<DeviceRecording>,
    catalog: Vec<ArchivedRecording>,
    tab: SourceTab,
    query: String,
    selected_device: Option<String>,
    selected_archive: Option<String>,
    draft: MemoDraft,
    transcript: Option<TranscriptDraft>,
    player: ClipPlayer,
    status: String,
    busy: bool,
    confirm_clear: Option<Vec<String>>,
    worker_tx: Sender<WorkerMsg>,
    worker_rx: Receiver<WorkerMsg>,
    debug: DebugHub,
    frame_index: u64,
    last_frame_at: Instant,
}

#[derive(Clone)]
struct MemoDraft {
    title: String,
    tags: String,
    people: String,
    project: String,
    summary: String,
    notes: String,
    status: MemoStatus,
}

impl Default for MemoDraft {
    fn default() -> Self {
        Self {
            title: String::new(),
            tags: String::new(),
            people: String::new(),
            project: String::new(),
            summary: String::new(),
            notes: String::new(),
            status: MemoStatus::Inbox,
        }
    }
}

impl PlaudApp {
    fn new(device_path: Option<PathBuf>, debug: DebugHub) -> Self {
        let (worker_tx, worker_rx) = mpsc::channel();
        let prefs = Preferences::effective();
        let archive = open_archive_from_prefs(&prefs);
        let mut app = Self {
            archive,
            prefs_draft: PrefsDraft::from_preferences(&prefs),
            prefs,
            prefs_open: false,
            device_path,
            device: None,
            device_recordings: Vec::new(),
            catalog: Vec::new(),
            tab: SourceTab::Device,
            query: String::new(),
            selected_device: None,
            selected_archive: None,
            draft: MemoDraft::default(),
            transcript: None,
            player: ClipPlayer::default(),
            status: "Ready".into(),
            busy: false,
            confirm_clear: None,
            worker_tx,
            worker_rx,
            debug,
            frame_index: 0,
            last_frame_at: Instant::now(),
        };
        app.refresh();
        app
    }

    fn poll_debug(&mut self, ctx: &egui::Context) {
        let wake_ctx = ctx.clone();
        self.debug.set_waker(move || wake_ctx.request_repaint());
        if !self.debug.take_screenshot_request() {
            return;
        }
        let hub = self.debug.clone();
        ctx.request_screenshot(move |image| match encode_png(&image) {
            Ok(png) => hub.store_screenshot(png),
            Err(err) => hub.store_screenshot_error(err),
        });
        ctx.request_repaint();
    }

    fn debug_overlay(&self, ctx: &egui::Context) {
        if !self.debug.overlay_enabled() {
            return;
        }
        let summary = self.debug.summary();
        egui::Area::new(egui::Id::NULL.with("plaud-debug-overlay"))
            .anchor(egui::Align2::RIGHT_TOP, [-12.0, 48.0])
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(format!("FPS {:.1}", summary.fps_now));
                    ui.label(format!(
                        "avg {:.1}  min {:.1}",
                        summary.fps_avg, summary.fps_min
                    ));
                    ui.label(format!(
                        "frame {:.1} ms  p95 {:.1} ms",
                        summary.frame_ms_avg, summary.frame_ms_p95
                    ));
                    ui.label(format!(
                        "ui {:.1} ms  max {:.1} ms",
                        summary.ui_ms_avg, summary.ui_ms_max
                    ));
                    ui.label(format!("slow frames {}", summary.slow_frames));
                });
            });
    }

    fn finish_frame(&mut self, ctx: &egui::Context, ui_started: Instant) {
        let now = Instant::now();
        let frame_ms = now.duration_since(self.last_frame_at).as_secs_f32() * 1000.0;
        let ui_ms = now.duration_since(ui_started).as_secs_f32() * 1000.0;
        self.last_frame_at = now;
        self.frame_index += 1;
        let fps = if frame_ms > 0.0 {
            1000.0 / frame_ms
        } else {
            0.0
        };
        let predicted_dt_ms = ctx.input(|input| input.predicted_dt) * 1000.0;
        self.debug.record_frame(FrameSample {
            frame: self.frame_index,
            unix_ms: debug::now_unix_ms(),
            frame_ms,
            ui_ms,
            fps,
            predicted_dt_ms,
        });
        let rect = ctx.input(|input| input.viewport_rect());
        self.debug.publish_snapshot(GuiSnapshot {
            status: self.status.clone(),
            busy: self.busy,
            tab: match self.tab {
                SourceTab::Device => "device".into(),
                SourceTab::Archive => "archive".into(),
            },
            query: self.query.clone(),
            selected_device: self.selected_device.clone(),
            selected_archive: self.selected_archive.clone(),
            device_online: self.device.is_some(),
            device_model: self.device.as_ref().map(|device| device.model.clone()),
            device_firmware: self.device.as_ref().map(|device| device.firmware.clone()),
            device_recordings: self.device_recordings.len(),
            catalog_len: self.catalog.len(),
            prefs_open: self.prefs_open,
            overlay: self.debug.overlay_enabled(),
            window: [rect.width(), rect.height()],
            pixels_per_point: ctx.pixels_per_point(),
        });
    }

    fn refresh(&mut self) {
        match self.archive.load_catalog() {
            Ok(catalog) => self.catalog = catalog.recordings,
            Err(err) => self.status = format!("catalog error: {err}"),
        }

        let device = if let Some(path) = &self.device_path {
            open_device(path).ok()
        } else {
            discover_first().ok()
        };

        match device {
            Some(info) => match list_recordings(&info) {
                Ok(recordings) => {
                    self.status = format!(
                        "Device {} · {} recordings · archive {}",
                        info.model,
                        recordings.len(),
                        self.archive.root.display()
                    );
                    if self.selected_device.is_none() {
                        self.selected_device = recordings.first().map(|r| r.id.clone());
                    }
                    self.device_recordings = recordings;
                    self.device = Some(info);
                }
                Err(err) => {
                    self.device = Some(info);
                    self.device_recordings.clear();
                    self.status = format!("device list error: {err}");
                }
            },
            None => {
                self.device = None;
                self.device_recordings.clear();
                self.status = format!(
                    "No Plaud USB volume found · archive {} · USB access needs Note firmware earlier than V2.1 and Access via USB in the Plaud App",
                    self.archive.root.display()
                );
            }
        }
        self.sync_draft();
        self.sync_transcript();
    }

    fn poll_worker(&mut self) {
        while let Ok(msg) = self.worker_rx.try_recv() {
            match msg {
                WorkerMsg::Imported(result) => match *result {
                    Ok(rec) => {
                        self.status = format!("Archived {} — {}", rec.id, rec.memo.title);
                        self.selected_archive = Some(rec.id.clone());
                    }
                    Err(err) => {
                        self.status = format!("import failed: {err}");
                    }
                },
                WorkerMsg::ImportDone => {
                    self.busy = false;
                    self.refresh();
                    self.tab = SourceTab::Archive;
                }
                WorkerMsg::Transcribed(result) => {
                    self.busy = false;
                    match *result {
                        Ok(rec) => {
                            self.status = format!("Transcribed {} — {}", rec.id, rec.memo.title);
                            self.selected_archive = Some(rec.id.clone());
                            self.tab = SourceTab::Archive;
                            self.refresh();
                        }
                        Err(err) => self.status = format!("transcription failed: {err}"),
                    }
                }
                WorkerMsg::Cleared(result) => {
                    self.busy = false;
                    match *result {
                        Ok(report) => {
                            self.status = report.summary();
                            if let Some(selected) = &self.selected_device {
                                if report.removed.iter().any(|id| id == selected) {
                                    self.selected_device = None;
                                }
                            }
                            self.refresh();
                            self.tab = SourceTab::Device;
                        }
                        Err(err) => self.status = format!("could not clear device: {err}"),
                    }
                }
                WorkerMsg::Status(text) => self.status = text,
            }
        }
    }

    fn selected_device_recording(&self) -> Option<&DeviceRecording> {
        let id = self.selected_device.as_ref()?;
        self.device_recordings.iter().find(|r| &r.id == id)
    }

    fn selected_archived(&self) -> Option<&ArchivedRecording> {
        let id = self.selected_archive.as_ref()?;
        self.catalog.iter().find(|r| &r.id == id)
    }

    fn archived_by_id(&self, id: &str) -> Option<&ArchivedRecording> {
        self.catalog.iter().find(|r| r.id == id)
    }

    fn sync_draft(&mut self) {
        if let Some(archived) = self.current_memo_target() {
            self.draft = MemoDraft {
                title: archived.memo.title.clone(),
                tags: archived.memo.tags.join(", "),
                people: archived.memo.people.join(", "),
                project: archived.memo.project.clone(),
                summary: archived.memo.summary.clone(),
                notes: archived.memo.notes.clone(),
                status: archived.memo.status,
            };
        } else if let Some(device) = self.selected_device_recording() {
            let memo = Memo::from_recording(device);
            self.draft = MemoDraft {
                title: memo.title,
                tags: memo.tags.join(", "),
                people: String::new(),
                project: String::new(),
                summary: String::new(),
                notes: String::new(),
                status: MemoStatus::Inbox,
            };
        }
    }

    fn current_memo_target(&self) -> Option<ArchivedRecording> {
        if self.tab == SourceTab::Archive {
            return self.selected_archived().cloned();
        }
        self.selected_device
            .as_ref()
            .and_then(|id| self.archived_by_id(id).cloned())
    }

    fn import_ids(&mut self, ids: Vec<String>) {
        let Some(device) = self.device.clone() else {
            self.status = "Connect the Plaud Note over USB first. USB file access needs Note firmware earlier than V2.1 and Access via USB in the Plaud App.".into();
            return;
        };
        let recordings: Vec<_> = self
            .device_recordings
            .iter()
            .filter(|r| ids.iter().any(|id| id == &r.id))
            .cloned()
            .collect();
        if recordings.is_empty() {
            self.status = "Nothing selected to import".into();
            return;
        }
        self.busy = true;
        self.status = format!("Importing {} recording(s)…", recordings.len());
        let archive_root = self.archive.root.clone();
        let transcripts_root = self.archive.transcripts_root.clone();
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let archive = match Archive::open_configured(&archive_root, transcripts_root) {
                Ok(archive) => archive,
                Err(err) => {
                    let _ = tx.send(WorkerMsg::Imported(Box::new(Err(err.to_string()))));
                    let _ = tx.send(WorkerMsg::ImportDone);
                    return;
                }
            };
            for rec in recordings {
                let _ = tx.send(WorkerMsg::Status(format!(
                    "Decoding {} ({})…",
                    rec.id,
                    format_duration(rec.duration_secs)
                )));
                match archive.import_recording(&device, &rec) {
                    Ok(archived) => {
                        let _ = tx.send(WorkerMsg::Imported(Box::new(Ok(archived))));
                    }
                    Err(err) => {
                        let _ = tx.send(WorkerMsg::Imported(Box::new(Err(err.to_string()))));
                    }
                }
            }
            let _ = tx.send(WorkerMsg::ImportDone);
        });
    }

    fn archived_device_ids(&self) -> Vec<String> {
        self.device_recordings
            .iter()
            .filter(|recording| self.archived_by_id(&recording.id).is_some())
            .map(|recording| recording.id.clone())
            .collect()
    }

    fn request_clear(&mut self, ids: Vec<String>) {
        if self.device.is_none() {
            self.status = "Connect the Plaud Note over USB first. USB file access needs Note firmware earlier than V2.1 and Access via USB in the Plaud App.".into();
            return;
        }
        let archived: Vec<_> = ids
            .into_iter()
            .filter(|id| self.archived_by_id(id).is_some())
            .collect();
        if archived.is_empty() {
            self.status = "Import recordings before removing them from the device".into();
            return;
        }
        self.confirm_clear = Some(archived);
    }

    fn clear_confirmed(&mut self) {
        let Some(ids) = self.confirm_clear.take() else {
            return;
        };
        let Some(device) = self.device.clone() else {
            self.status = "Connect the Plaud Note over USB first.".into();
            return;
        };
        let recordings: Vec<_> = self
            .device_recordings
            .iter()
            .filter(|recording| ids.iter().any(|id| id == &recording.id))
            .cloned()
            .collect();
        if recordings.is_empty() {
            self.status = "Nothing selected to remove from the device".into();
            return;
        }
        self.busy = true;
        self.status = format!(
            "Removing {} archived recording(s) from the device…",
            recordings.len()
        );
        let archive_root = self.archive.root.clone();
        let transcripts_root = self.archive.transcripts_root.clone();
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let archive = match Archive::open_configured(&archive_root, transcripts_root) {
                Ok(archive) => archive,
                Err(err) => {
                    let _ = tx.send(WorkerMsg::Cleared(Box::new(Err(err.to_string()))));
                    return;
                }
            };
            match archive.remove_archived_from_device(&device, &recordings) {
                Ok(report) => {
                    let _ = tx.send(WorkerMsg::Cleared(Box::new(Ok(report))));
                }
                Err(err) => {
                    let _ = tx.send(WorkerMsg::Cleared(Box::new(Err(err.to_string()))));
                }
            }
        });
    }

    fn confirm_clear_window(&mut self, ctx: &egui::Context) {
        let Some(ids) = self.confirm_clear.clone() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let unarchived = self
            .device_recordings
            .iter()
            .filter(|recording| self.archived_by_id(&recording.id).is_none())
            .count();
        egui::Window::new("Remove archived recordings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "Delete {} archived recording(s) from the Plaud Note?",
                    ids.len()
                ));
                ui.add_space(6.0);
                ui.label(
                    "Local archive copies stay on this computer. The Note can then record new notes and calls.",
                );
                if unarchived > 0 {
                    ui.add_space(6.0);
                    ui.label(format!(
                        "{unarchived} unarchived recording(s) will stay on the device."
                    ));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Remove from device").clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if confirm {
            self.clear_confirmed();
        } else if cancel || !open {
            self.confirm_clear = None;
        }
    }

    fn save_memo(&mut self) {
        let Some(target) = self.current_memo_target() else {
            self.status = "Import the recording before saving a memo".into();
            return;
        };
        let memo = Memo {
            title: self.draft.title.clone(),
            tags: split_csv(&self.draft.tags),
            people: split_csv(&self.draft.people),
            project: self.draft.project.clone(),
            summary: self.draft.summary.clone(),
            notes: self.draft.notes.clone(),
            status: self.draft.status,
        };
        match self.archive.update_memo(&target.id, memo) {
            Ok(updated) => {
                self.status = format!("Saved memo for {}", updated.memo.title);
                self.refresh();
            }
            Err(err) => self.status = format!("save failed: {err}"),
        }
    }

    fn transcribe_selected(&mut self) {
        let Some(archived) = self.current_memo_target() else {
            self.status = "Import the recording before transcription".into();
            return;
        };
        self.busy = true;
        self.status = format!("Transcribing {}…", archived.memo.title);
        let archive_root = self.archive.root.clone();
        let transcripts_root = self.archive.transcripts_root.clone();
        let id = archived.id.clone();
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let archive = match Archive::open_configured(&archive_root, transcripts_root) {
                Ok(archive) => archive,
                Err(err) => {
                    let _ = tx.send(WorkerMsg::Transcribed(Box::new(Err(err.to_string()))));
                    return;
                }
            };
            let _ = tx.send(WorkerMsg::Status(format!(
                "Running Whisper and speaker clustering for {id}…"
            )));
            match transcribe_archived(&archive, &id, &TranscribeOptions::default()) {
                Ok((updated, _)) => {
                    let _ = tx.send(WorkerMsg::Transcribed(Box::new(Ok(updated))));
                }
                Err(err) => {
                    let _ = tx.send(WorkerMsg::Transcribed(Box::new(Err(err.to_string()))));
                }
            }
        });
    }

    fn play_selected(&mut self) {
        let Some(archived) = self.current_memo_target() else {
            self.status = "Import the recording before playback".into();
            return;
        };
        let path = self.archive.audio_path(&archived);
        match self.player.play_file(&path) {
            Ok(()) => self.status = format!("Playing {}", archived.memo.title),
            Err(err) => self.status = err.to_string(),
        }
    }

    fn play_clip(&mut self, start: f64, end: f64) {
        let Some(archived) = self.current_memo_target() else {
            self.status = "Import the recording before playback".into();
            return;
        };
        let path = self.archive.audio_path(&archived);
        match self.player.play_clip(&path, start, end) {
            Ok(()) => {
                self.status = format!(
                    "Playing {} – {}",
                    format_timestamp(start),
                    format_timestamp(end)
                );
            }
            Err(err) => self.status = err.to_string(),
        }
    }

    fn stop_playback(&mut self) {
        self.player.stop();
        self.status = "Playback stopped".into();
    }

    fn sync_transcript(&mut self) {
        let Some(archived) = self.current_memo_target() else {
            self.transcript = None;
            return;
        };
        if let Some(draft) = &self.transcript {
            if draft.id == archived.id && draft.dirty {
                return;
            }
        }
        match load_archived_transcript(&self.archive, &archived) {
            Ok(Some(transcript)) => {
                let selected = self
                    .transcript
                    .as_ref()
                    .filter(|draft| draft.id == archived.id)
                    .and_then(|draft| draft.selected_segment)
                    .filter(|index| *index < transcript.segments.len());
                let query = self
                    .transcript
                    .as_ref()
                    .filter(|draft| draft.id == archived.id)
                    .map(|draft| draft.query.clone())
                    .unwrap_or_default();
                let selected_segment = selected.or(if transcript.segments.is_empty() {
                    None
                } else {
                    Some(0)
                });
                self.transcript = Some(TranscriptDraft {
                    id: archived.id,
                    transcript,
                    dirty: false,
                    selected_segment,
                    query,
                });
            }
            Ok(None) => self.transcript = None,
            Err(err) => {
                self.transcript = None;
                self.status = format!("transcript error: {err}");
            }
        }
    }

    fn save_transcript_draft(&mut self) {
        let Some(draft) = self.transcript.as_ref() else {
            self.status = "No transcript to save".into();
            return;
        };
        let id = draft.id.clone();
        let transcript = draft.transcript.clone();
        match save_transcript(&self.archive, &id, transcript) {
            Ok((_, saved)) => {
                if let Some(draft) = self.transcript.as_mut() {
                    draft.transcript = saved;
                    draft.dirty = false;
                }
                self.status = format!("Saved transcript for {id}");
            }
            Err(err) => self.status = format!("transcript save failed: {err}"),
        }
    }

    fn consolidate_transcript(&mut self) {
        let Some(draft) = self.transcript.as_ref() else {
            self.status = "No transcript to consolidate".into();
            return;
        };
        let id = draft.id.clone();
        let transcript = draft.transcript.clone();
        match consolidate_transcript_into_memo(&self.archive, &id, transcript) {
            Ok((updated, saved)) => {
                if let Some(draft) = self.transcript.as_mut() {
                    draft.transcript = saved;
                    draft.dirty = false;
                }
                self.status = format!(
                    "Consolidated transcript into memo for {}",
                    updated.memo.title
                );
                self.refresh();
            }
            Err(err) => self.status = format!("consolidate failed: {err}"),
        }
    }

    fn open_preferences(&mut self) {
        self.prefs_draft = PrefsDraft::from_preferences(&self.prefs);
        self.prefs_open = true;
    }

    fn apply_preferences(&mut self) {
        let data_dir = PathBuf::from(self.prefs_draft.data_dir.trim());
        let archive_dir = PathBuf::from(self.prefs_draft.archive_dir.trim());
        if data_dir.as_os_str().is_empty() || archive_dir.as_os_str().is_empty() {
            self.status = "Local data and archive folders are required".into();
            return;
        }
        let transcripts_dir = if self.prefs_draft.transcripts_with_archive {
            None
        } else {
            let path = PathBuf::from(self.prefs_draft.transcripts_dir.trim());
            if path.as_os_str().is_empty() {
                self.status =
                    "Choose a transcriptions folder, or keep them with the archive".into();
                return;
            }
            Some(path)
        };
        let prefs = Preferences {
            data_dir,
            archive_dir,
            transcripts_dir,
            resume: ResumeConfig {
                provider: self.prefs_draft.resume_provider,
                base_url: self.prefs_draft.resume_url.clone(),
                model: self.prefs_draft.resume_model.clone(),
                api_key: {
                    let key = self.prefs_draft.resume_api_key.trim();
                    if key.is_empty() {
                        None
                    } else {
                        Some(key.to_string())
                    }
                },
            },
        };
        if let Err(err) = prefs.save() {
            self.status = format!("could not save preferences: {err}");
            return;
        }
        Preferences::set_runtime_overrides(
            Some(prefs.data_dir.clone()),
            Some(prefs.archive_dir.clone()),
            Some(prefs.transcripts_dir.clone()),
        );
        self.archive = open_archive_from_prefs(&prefs);
        self.prefs = prefs;
        self.selected_archive = None;
        self.transcript = None;
        self.prefs_open = false;
        self.refresh();
        self.status = format!(
            "Preferences saved · archive {} · transcriptions {}",
            self.prefs.archive_dir.display(),
            self.prefs.transcripts_label()
        );
    }

    fn preferences_window(&mut self, ctx: &egui::Context) {
        if !self.prefs_open {
            return;
        }
        let mut open = self.prefs_open;
        let mut save = false;
        let mut cancel = false;
        let mut reset = false;
        egui::Window::new("Preferences")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .show(ctx, |ui| {
                pane_scroll(ui, "preferences-scroll", |ui| {
                ui.label("Choose where Plaud Decode keeps local data on this computer.");
                ui.add_space(8.0);
                folder_field(
                    ui,
                    "Local data",
                    "Speech models and other application data.",
                    &mut self.prefs_draft.data_dir,
                );
                ui.add_space(8.0);
                folder_field(
                    ui,
                    "Archives",
                    "Imported recordings, decoded audio, memos, and catalog.json.",
                    &mut self.prefs_draft.archive_dir,
                );
                ui.add_space(8.0);
                ui.label(RichText::new("Transcriptions").strong());
                ui.label("Timed transcript.json and transcript.md files.");
                ui.checkbox(
                    &mut self.prefs_draft.transcripts_with_archive,
                    "Store with each archived recording",
                );
                ui.add_enabled_ui(!self.prefs_draft.transcripts_with_archive, |ui| {
                    folder_field(
                        ui,
                        "Transcriptions folder",
                        "Each recording id gets its own folder under this path.",
                        &mut self.prefs_draft.transcripts_dir,
                    );
                });
                ui.add_space(12.0);
                ui.label(RichText::new("Resume AI").strong());
                ui.label("Transcription stays local. The resume can use local Ollama or any OpenAI-compatible API.");
                ui.horizontal(|ui| {
                    ui.label("Provider");
                    let previous = self.prefs_draft.resume_provider;
                    egui::ComboBox::from_id_salt("resume-provider")
                        .selected_text(match self.prefs_draft.resume_provider {
                            ResumeProvider::Ollama => "Ollama (local)",
                            ResumeProvider::Openai => "OpenAI-compatible API",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.prefs_draft.resume_provider,
                                ResumeProvider::Ollama,
                                "Ollama (local)",
                            );
                            ui.selectable_value(
                                &mut self.prefs_draft.resume_provider,
                                ResumeProvider::Openai,
                                "OpenAI-compatible API",
                            );
                        });
                    if self.prefs_draft.resume_provider != previous {
                        if self.prefs_draft.resume_url.trim() == previous.default_url()
                            || self.prefs_draft.resume_url.trim().is_empty()
                        {
                            self.prefs_draft.resume_url =
                                self.prefs_draft.resume_provider.default_url().into();
                        }
                        if self.prefs_draft.resume_model.trim() == previous.default_model()
                            || self.prefs_draft.resume_model.trim().is_empty()
                        {
                            self.prefs_draft.resume_model =
                                self.prefs_draft.resume_provider.default_model().into();
                        }
                    }
                });
                ui.label("API base URL");
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs_draft.resume_url)
                        .desired_width(f32::INFINITY)
                        .hint_text(self.prefs_draft.resume_provider.default_url()),
                );
                ui.label("Model");
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs_draft.resume_model)
                        .desired_width(f32::INFINITY)
                        .hint_text(self.prefs_draft.resume_provider.default_model()),
                );
                ui.label("API key");
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs_draft.resume_api_key)
                        .desired_width(f32::INFINITY)
                        .password(true)
                        .hint_text("optional for local servers"),
                );
                ui.label(
                    RichText::new(
                        "Examples: https://api.openai.com/v1, https://openrouter.ai/api/v1, http://127.0.0.1:1234/v1. PLAUD_RESUME_API_KEY overrides the saved key.",
                    )
                    .weak(),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "Existing files stay in their current folders. New imports and transcripts use the paths above.",
                    )
                    .weak(),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                    if ui.button("Reset defaults").clicked() {
                        reset = true;
                    }
                });
                });
            });
        self.prefs_open = open && !cancel;
        if reset {
            self.prefs_draft = PrefsDraft::from_preferences(&Preferences::default());
            self.prefs_open = true;
        }
        if save {
            self.apply_preferences();
        }
    }
}

impl eframe::App for PlaudApp {
    fn on_exit(&mut self) {
        self.player.stop();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ui_started = Instant::now();
        self.poll_debug(ui.ctx());
        self.poll_worker();
        if self.busy || self.player.is_playing() || self.debug.overlay_enabled() {
            ui.ctx().request_repaint();
        }
        if ui.input(|input| input.key_pressed(egui::Key::F3)) {
            self.debug.set_overlay(!self.debug.overlay_enabled());
        }

        egui::Panel::top("top").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Preferences…").clicked() {
                        self.open_preferences();
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !self.busy && !self.archived_device_ids().is_empty(),
                            egui::Button::new("Clear archived from device…"),
                        )
                        .clicked()
                    {
                        let ids = self.archived_device_ids();
                        self.request_clear(ids);
                        ui.close();
                    }
                    if ui.button("Quit").clicked() {
                        ui.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("Plaud Archive");
                ui.separator();
                if let Some(device) = &self.device {
                    ui.label(RichText::new(&device.model).strong());
                    ui.label(format!("serial {}", device.serial));
                    ui.label(RichText::new(&device.firmware).weak());
                } else {
                    ui.label(RichText::new("device offline").italics());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!self.busy, egui::Button::new("Import all"))
                        .clicked()
                    {
                        let ids = self
                            .device_recordings
                            .iter()
                            .map(|r| r.id.clone())
                            .collect();
                        self.import_ids(ids);
                    }
                    if ui
                        .add_enabled(
                            !self.busy && !self.archived_device_ids().is_empty(),
                            egui::Button::new("Clear archived"),
                        )
                        .on_hover_text(
                            "Remove archived notes and calls from the device so it can record again",
                        )
                        .clicked()
                    {
                        let ids = self.archived_device_ids();
                        self.request_clear(ids);
                    }
                    if ui.button("Refresh").clicked() {
                        self.refresh();
                    }
                    if ui.button("Preferences").clicked() {
                        self.open_preferences();
                    }
                });
            });
            ui.add_space(4.0);
        });

        self.preferences_window(ui.ctx());
        self.confirm_clear_window(ui.ctx());

        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if self.busy {
                    ui.spinner();
                }
                ui.label(&self.status);
            });
        });

        egui::Panel::left("library")
            .resizable(true)
            .default_size(340.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, SourceTab::Device, "On device");
                    ui.selectable_value(&mut self.tab, SourceTab::Archive, "Archive");
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Search title, tag, id…")
                        .desired_width(f32::INFINITY),
                );
                ui.separator();
                match self.tab {
                    SourceTab::Device => self.device_list(ui),
                    SourceTab::Archive => self.archive_list(ui),
                }
            });

        egui::Panel::right("memo")
            .resizable(true)
            .default_size(360.0)
            .show(ui, |ui| {
                pane_scroll(ui, "memo-scroll", |ui| {
                    self.memo_panel(ui);
                });
            });

        egui::CentralPanel::default().show(ui, |ui| {
            pane_scroll(ui, "detail-scroll", |ui| {
                self.detail_panel(ui);
            });
        });

        self.debug_overlay(ui.ctx());
        self.finish_frame(ui.ctx(), ui_started);
    }
}

impl PlaudApp {
    fn device_list(&mut self, ui: &mut egui::Ui) {
        let query = self.query.to_ascii_lowercase();
        pane_scroll(ui, "device-list", |ui| {
            let rows: Vec<_> = self
                .device_recordings
                .iter()
                .filter(|r| {
                    query.is_empty()
                        || r.id.contains(&query)
                        || r.kind.as_str().contains(&query)
                        || r.default_title().to_ascii_lowercase().contains(&query)
                })
                .cloned()
                .collect();
            if rows.is_empty() {
                ui.label("No recordings on the device.");
            }
            for rec in rows {
                let archived = self.archived_by_id(&rec.id).is_some();
                let selected = self.selected_device.as_deref() == Some(rec.id.as_str());
                let label = format!(
                    "{}  {}  {}\n{}{}",
                    rec.started_at.format("%Y-%m-%d %H:%M"),
                    rec.kind,
                    format_duration(rec.duration_secs),
                    rec.id,
                    if archived { "  · archived" } else { "" }
                );
                if ui
                    .add_sized(
                        Vec2::new(ui.available_width(), 44.0),
                        egui::Button::selectable(selected, label),
                    )
                    .clicked()
                {
                    self.selected_device = Some(rec.id.clone());
                    self.selected_archive = self
                        .archived_by_id(&rec.id)
                        .map(|archived| archived.id.clone());
                    self.sync_draft();
                    self.sync_transcript();
                }
            }
        });
    }

    fn archive_list(&mut self, ui: &mut egui::Ui) {
        let query = self.query.clone();
        pane_scroll(ui, "archive-list", |ui| {
            let rows: Vec<_> = self
                .catalog
                .iter()
                .filter(|r| r.matches_query(&query))
                .cloned()
                .collect();
            if rows.is_empty() {
                ui.label("Archive is empty. Import recordings from the device.");
            }
            for rec in rows {
                let selected = self.selected_archive.as_deref() == Some(rec.id.as_str());
                let label = format!(
                    "{}\n{} · {} · {}",
                    rec.memo.title,
                    rec.kind,
                    rec.memo.status,
                    format_duration(rec.duration_secs)
                );
                if ui
                    .add_sized(
                        Vec2::new(ui.available_width(), 44.0),
                        egui::Button::selectable(selected, label),
                    )
                    .clicked()
                {
                    self.selected_archive = Some(rec.id.clone());
                    self.selected_device = Some(rec.id.clone());
                    self.sync_draft();
                    self.sync_transcript();
                }
            }
        });
    }

    fn detail_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Recording");
        ui.add_space(8.0);

        if self.tab == SourceTab::Device {
            if let Some(rec) = self.selected_device_recording().cloned() {
                kind_chip(ui, rec.kind);
                ui.label(RichText::new(rec.default_title()).size(22.0).strong());
                ui.label(format!("id {}", rec.id));
                ui.label(format!(
                    "started {}",
                    rec.started_at.format("%Y-%m-%d %H:%M:%S UTC")
                ));
                ui.label(format!(
                    "duration {} · {} frames · {} bytes",
                    format_duration(rec.duration_secs),
                    rec.frame_count,
                    rec.size_bytes
                ));
                ui.label(format!("source {}", rec.source_path.display()));
                ui.add_space(12.0);
                let already = self.archived_by_id(&rec.id).is_some();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!self.busy && !already, egui::Button::new("Import & decode"))
                        .clicked()
                    {
                        self.import_ids(vec![rec.id.clone()]);
                    }
                    if ui
                        .add_enabled(already, egui::Button::new("Play archived audio"))
                        .clicked()
                    {
                        self.selected_archive = Some(rec.id.clone());
                        self.play_selected();
                    }
                    if ui.button("Stop").clicked() {
                        self.stop_playback();
                    }
                    if ui
                        .add_enabled(!self.busy && already, egui::Button::new("Transcribe"))
                        .clicked()
                    {
                        self.selected_archive = Some(rec.id.clone());
                        self.transcribe_selected();
                    }
                    if ui
                        .add_enabled(!self.busy && already, egui::Button::new("Remove from device"))
                        .on_hover_text(
                            "Delete this archived recording from the Plaud Note. The local copy stays.",
                        )
                        .clicked()
                    {
                        self.request_clear(vec![rec.id.clone()]);
                    }
                });
                already_archived_note(self, &rec.id, ui);
                ui.add_space(16.0);
                if already {
                    self.transcript_panel(ui);
                } else {
                    ui.label(
                        "USB ASR files on this Plaud Note are concatenated 80-byte Opus frames \
                         (16 kHz mono, 20 ms). Import wraps them as Ogg Opus and stores a personal memo.",
                    );
                }
                return;
            }
        }

        if let Some(rec) = self.selected_archived().cloned() {
            kind_chip(ui, rec.kind);
            ui.label(RichText::new(&rec.memo.title).size(22.0).strong());
            ui.label(format!("id {} · {}", rec.id, rec.memo.status));
            ui.label(format!(
                "started {}",
                rec.started_at.format("%Y-%m-%d %H:%M:%S UTC")
            ));
            ui.label(format!(
                "duration {} · sha256 {}",
                format_duration(rec.duration_secs),
                &rec.sha256[..12.min(rec.sha256.len())]
            ));
            ui.label(format!(
                "folder {}",
                self.archive.root.join(&rec.relative_dir).display()
            ));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("Play audio").clicked() {
                    self.play_selected();
                }
                if ui.button("Stop").clicked() {
                    self.stop_playback();
                }
                if ui
                    .add_enabled(!self.busy, egui::Button::new("Transcribe & resume"))
                    .clicked()
                {
                    self.transcribe_selected();
                }
            });
            if !rec.memo.summary.is_empty() {
                ui.add_space(12.0);
                ui.label(RichText::new("Resume").strong());
                ui.label(&rec.memo.summary);
            }
            ui.add_space(12.0);
            self.transcript_panel(ui);
        } else {
            ui.label("Select a recording from the device or the archive.");
            ui.add_space(12.0);
            ui.label(
                "Plaud Note records in-person conversations and phone calls. Official product \
                 details: https://www.plaud.ai/products/plaud-note-ai-voice-recorder",
            );
            ui.label(
                "This app reads USB .ASR dumps when the Note mounts as a disk. Plaud documents \
                 USB file access for firmware earlier than V2.1, with Access via USB enabled in \
                 the Plaud App.",
            );
        }
    }

    fn transcript_panel(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Transcript mastering").strong());
        ui.label("Review each sentence against the original audio, correct the text, then archive the cleaned transcript.");
        ui.add_space(6.0);

        if self.transcript.is_none() {
            ui.label(
                "No transcript yet. Transcribe the recording to see timed sentences and words.",
            );
            return;
        }

        let mut play_clip = None;
        let mut save = false;
        let mut consolidate = false;
        let mut stop = false;

        {
            let draft = self.transcript.as_mut().expect("transcript draft");
            ui.horizontal(|ui| {
                ui.label(format!(
                    "{} · {} · {} sentences · {} words",
                    draft.transcript.language,
                    draft.transcript.model,
                    draft.transcript.segments.len(),
                    draft.transcript.words.len()
                ));
                if draft.dirty {
                    ui.colored_label(Color32::from_rgb(220, 180, 80), "unsaved edits");
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Save transcript").clicked() {
                    save = true;
                }
                if ui.button("Consolidate into memo").clicked() {
                    consolidate = true;
                }
                if ui.button("Stop clip").clicked() {
                    stop = true;
                }
            });
            ui.add(
                egui::TextEdit::singleline(&mut draft.query)
                    .hint_text("Find a word or sentence…")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(6.0);

            let query = draft.query.to_ascii_lowercase();
            let visible: Vec<usize> = draft
                .transcript
                .segments
                .iter()
                .enumerate()
                .filter(|(_, segment)| {
                    query.is_empty()
                        || segment.text.to_ascii_lowercase().contains(&query)
                        || segment.speaker.to_ascii_lowercase().contains(&query)
                })
                .map(|(index, _)| index)
                .collect();

            ui.scope(|ui| {
                if visible.is_empty() {
                    ui.label("No sentences match this search.");
                }
                for index in visible {
                    let selected = draft.selected_segment == Some(index);
                    let start = draft.transcript.segments[index].start;
                    let end = draft.transcript.segments[index].end;
                    ui.group(|ui| {
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(
                                    selected,
                                    format!(
                                        "{}  {} – {}",
                                        index + 1,
                                        format_timestamp(start),
                                        format_timestamp(end)
                                    ),
                                )
                                .clicked()
                            {
                                draft.selected_segment = Some(index);
                            }
                            if ui.small_button("Play sentence").clicked() {
                                draft.selected_segment = Some(index);
                                play_clip = Some((start, end));
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Speaker");
                            let mut speaker = draft.transcript.segments[index].speaker.clone();
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut speaker)
                                        .desired_width(140.0)
                                        .id_salt(("speaker", index)),
                                )
                                .changed()
                            {
                                draft.transcript.set_segment_speaker(index, speaker);
                                draft.dirty = true;
                            }
                        });
                        let mut text = draft.transcript.segments[index].text.clone();
                        if ui
                            .add(
                                egui::TextEdit::multiline(&mut text)
                                    .desired_rows(2)
                                    .desired_width(f32::INFINITY)
                                    .id_salt(("segment", index)),
                            )
                            .changed()
                        {
                            draft.transcript.set_segment_text(index, text);
                            draft.dirty = true;
                            draft.selected_segment = Some(index);
                        }
                        if selected {
                            ui.add_space(4.0);
                            ui.label(RichText::new("Words in this sentence").weak());
                            ui.horizontal_wrapped(|ui| {
                                let word_indices = draft.transcript.word_indices_for_segment(index);
                                if word_indices.is_empty() {
                                    ui.label("No word timings for this sentence.");
                                }
                                for word_index in word_indices {
                                    let word = &draft.transcript.words[word_index];
                                    let label =
                                        format!("{}  {}", word.text, format_timestamp(word.start));
                                    if ui
                                        .small_button(label)
                                        .on_hover_text(format!(
                                            "Play {} – {}",
                                            format_timestamp(word.start),
                                            format_timestamp(word.end)
                                        ))
                                        .clicked()
                                    {
                                        play_clip = Some((word.start, word.end));
                                    }
                                }
                            });
                        }
                    });
                    ui.add_space(6.0);
                }
            });
        }

        if let Some((start, end)) = play_clip {
            self.play_clip(start, end);
        }
        if stop {
            self.stop_playback();
        }
        if save {
            self.save_transcript_draft();
        }
        if consolidate {
            self.consolidate_transcript();
        }
    }

    fn memo_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Personal memo");
        ui.label("Structure the recording with a title, tags, people, and notes.");
        ui.add_space(8.0);

        let archived = self.current_memo_target().is_some();
        ui.add_enabled_ui(archived, |ui| {
            ui.label("Title");
            ui.text_edit_singleline(&mut self.draft.title);
            ui.label("Project");
            ui.text_edit_singleline(&mut self.draft.project);
            ui.label("Tags (comma separated)");
            ui.text_edit_singleline(&mut self.draft.tags);
            ui.label("People (comma separated)");
            ui.text_edit_singleline(&mut self.draft.people);
            ui.horizontal(|ui| {
                ui.label("Status");
                egui::ComboBox::from_id_salt("status")
                    .selected_text(self.draft.status.as_str())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.draft.status, MemoStatus::Inbox, "inbox");
                        ui.selectable_value(
                            &mut self.draft.status,
                            MemoStatus::Reviewed,
                            "reviewed",
                        );
                        ui.selectable_value(
                            &mut self.draft.status,
                            MemoStatus::Archived,
                            "archived",
                        );
                    });
            });
            ui.label("Summary");
            ui.add(
                egui::TextEdit::multiline(&mut self.draft.summary)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
            ui.label("Notes");
            ui.add(
                egui::TextEdit::multiline(&mut self.draft.notes)
                    .desired_rows(10)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(8.0);
            if ui.button("Save memo").clicked() {
                self.save_memo();
            }
        });
        if !archived {
            ui.add_space(8.0);
            ui.colored_label(
                Color32::from_rgb(220, 180, 80),
                "Import the recording to start memoizing it.",
            );
        }
    }
}

fn pane_scroll(ui: &mut egui::Ui, id: &'static str, add_contents: impl FnOnce(&mut egui::Ui)) {
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show(ui, add_contents);
}

fn kind_chip(ui: &mut egui::Ui, kind: RecordingKind) {
    let (text, color) = match kind {
        RecordingKind::Note => ("NOTE", Color32::from_rgb(90, 160, 220)),
        RecordingKind::Call => ("CALL", Color32::from_rgb(120, 190, 120)),
    };
    ui.label(RichText::new(text).color(color).strong());
}

fn already_archived_note(app: &PlaudApp, id: &str, ui: &mut egui::Ui) {
    if app.archived_by_id(id).is_some() {
        ui.label("This recording is already in the personal archive.");
    }
}

fn open_archive_from_prefs(prefs: &Preferences) -> Archive {
    Archive::open_configured(prefs.archive_dir.clone(), prefs.transcripts_dir.clone())
        .unwrap_or_else(|_| Archive {
            root: prefs.archive_dir.clone(),
            transcripts_root: prefs.transcripts_dir.clone(),
        })
}

fn folder_field(ui: &mut egui::Ui, label: &str, hint: &str, value: &mut String) {
    ui.label(RichText::new(label).strong());
    ui.label(RichText::new(hint).weak());
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(value).desired_width(ui.available_width() - 88.0));
        if ui.button("Browse…").clicked() {
            if let Some(path) = pick_folder(value) {
                *value = path.display().to_string();
            }
        }
    });
}

fn encode_png(image: &egui::ColorImage) -> Result<debug::ScreenshotPng, String> {
    let [width, height] = image.resolution();
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|err| err.to_string())?;
        writer
            .write_image_data(image.as_raw())
            .map_err(|err| err.to_string())?;
    }
    Ok(debug::ScreenshotPng {
        width,
        height,
        png_base64: debug::encode_base64(&bytes),
    })
}

fn pick_folder(current: &str) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title("Choose folder");
    let current_path = Path::new(current);
    if current_path.is_dir() {
        dialog = dialog.set_directory(current_path);
    } else if let Some(parent) = current_path.parent() {
        if parent.is_dir() {
            dialog = dialog.set_directory(parent);
        }
    }
    dialog.pick_folder()
}
