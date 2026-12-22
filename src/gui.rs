use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Instant;

use anyhow::Result;
use chrono::{Datelike, Duration, NaiveDate, Utc};
use eframe::egui::{self, Color32, RichText, ScrollArea, Vec2};
use plaud_decode::archive::{format_duration, split_csv};
use plaud_decode::debug::{self, DebugHub, FrameSample, GuiSnapshot};
use plaud_decode::device::{discover_first, list_recordings, open_device};
use plaud_decode::i18n::{self, Language};
use plaud_decode::resume::{
    connect_local_cursor_account, cursor_account_status, synthesize_conversation,
};
use plaud_decode::speech::{
    consolidate_transcript_into_memo, format_timestamp, load_archived_transcript, save_transcript,
    transcribe_archived, TranscribeOptions,
};
use plaud_decode::timeline::{
    load_archived_timeline, save_timeline, MarkerKind, MarkerState, Timeline, TimelineMarker,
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
    .map_err(|err| {
        anyhow::anyhow!(
            "{}",
            i18n::tf("app.failed_to_start", &[("err", &err.to_string())])
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceTab {
    Device,
    Archive,
    Timeline,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordingPaneTab {
    Processed,
    Collected,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MemoPaneTab {
    Memo,
    Synthesis,
}

enum WorkerMsg {
    Imported(Box<std::result::Result<ArchivedRecording, String>>),
    ImportDone,
    Transcribed(Box<std::result::Result<ArchivedRecording, String>>),
    Synthesized(Box<std::result::Result<ArchivedRecording, String>>),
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

struct TimelineDraft {
    id: String,
    timeline: Timeline,
    selected_marker: Option<String>,
    cursor: f64,
    filter: Option<MarkerKind>,
    title: String,
    note: String,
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
    resume_temperature: String,
    resume_max_tokens: String,
    resume_timeout: String,
    cursor_cli: String,
    cursor_status: String,
    language: Language,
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
            resume_temperature: prefs.resume.temperature.to_string(),
            resume_max_tokens: prefs.resume.max_tokens.to_string(),
            resume_timeout: prefs.resume.timeout_secs.to_string(),
            cursor_cli: prefs.resume.cli_path.clone().unwrap_or_default(),
            cursor_status: String::new(),
            language: prefs.language,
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
    recording_pane: RecordingPaneTab,
    memo_pane: MemoPaneTab,
    history_month: NaiveDate,
    history_day: NaiveDate,
    history_topic: Option<String>,
    history_project: Option<String>,
    history_day_only: bool,
    query: String,
    selected_device: Option<String>,
    selected_archive: Option<String>,
    draft: MemoDraft,
    transcript: Option<TranscriptDraft>,
    timeline: Option<TimelineDraft>,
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
    topic: String,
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
            topic: String::new(),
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
        prefs.apply_language();
        let archive = open_archive_from_prefs(&prefs);
        let mut app = Self {
            archive,
            prefs_draft: PrefsDraft::from_preferences(&prefs),
            prefs,
            prefs_open: std::env::var("PLAUD_GUI_PREFS").ok().as_deref() == Some("1"),
            device_path,
            device: None,
            device_recordings: Vec::new(),
            catalog: Vec::new(),
            tab: initial_source_tab(),
            recording_pane: RecordingPaneTab::Processed,
            memo_pane: MemoPaneTab::Memo,
            history_month: month_start(initial_history_day()),
            history_day: initial_history_day(),
            history_topic: initial_history_topic(),
            history_project: initial_history_project(),
            history_day_only: false,
            query: String::new(),
            selected_device: None,
            selected_archive: None,
            draft: MemoDraft::default(),
            transcript: None,
            timeline: None,
            player: ClipPlayer::default(),
            status: i18n::t("app.ready").into(),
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
                SourceTab::Timeline => "timeline".into(),
            },
            query: self.query.clone(),
            selected_device: self.selected_device.clone(),
            selected_archive: self.selected_archive.clone(),
            device_online: self.device.is_some(),
            device_model: self.device.as_ref().map(|device| device.model.clone()),
            device_firmware: self.device.as_ref().map(|device| device.firmware.clone()),
            device_recordings: self.device_recordings.len(),
            catalog_len: self.catalog.len(),
            timeline_marks: self
                .timeline
                .as_ref()
                .map(|draft| draft.timeline.markers.len())
                .unwrap_or(0),
            recording_pane: match self.recording_pane {
                RecordingPaneTab::Processed => "processed".into(),
                RecordingPaneTab::Collected => "collected".into(),
            },
            memo_pane: match self.memo_pane {
                MemoPaneTab::Memo => "memo".into(),
                MemoPaneTab::Synthesis => "synthesis".into(),
            },
            prefs_open: self.prefs_open,
            language: i18n::current_locale().as_str().into(),
            overlay: self.debug.overlay_enabled(),
            window: [rect.width(), rect.height()],
            pixels_per_point: ctx.pixels_per_point(),
        });
    }

    fn refresh(&mut self) {
        match self.archive.load_catalog() {
            Ok(catalog) => self.catalog = catalog.recordings,
            Err(err) => {
                self.status = i18n::tf("status.catalog_error", &[("err", &err.to_string())])
            }
        }

        let device = if let Some(path) = &self.device_path {
            open_device(path).ok()
        } else {
            discover_first().ok()
        };

        match device {
            Some(info) => match list_recordings(&info) {
                Ok(recordings) => {
                    self.status = i18n::tf(
                        "status.device_online",
                        &[
                            ("model", &info.model),
                            ("count", &recordings.len().to_string()),
                            ("archive", &self.archive.root.display().to_string()),
                        ],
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
                    self.status =
                        i18n::tf("status.device_list_error", &[("err", &err.to_string())]);
                }
            },
            None => {
                self.device = None;
                self.device_recordings.clear();
                self.status = i18n::tf(
                    "status.no_device",
                    &[("archive", &self.archive.root.display().to_string())],
                );
            }
        }
        if self.tab == SourceTab::Timeline {
            self.sync_history_focus();
        }
        self.sync_draft();
        self.sync_transcript();
        self.sync_timeline();
    }

    fn poll_worker(&mut self) {
        while let Ok(msg) = self.worker_rx.try_recv() {
            match msg {
                WorkerMsg::Imported(result) => match *result {
                    Ok(rec) => {
                        self.status = i18n::tf(
                            "status.archived_recording",
                            &[("id", &rec.id), ("title", &rec.memo.title)],
                        );
                        self.selected_archive = Some(rec.id.clone());
                    }
                    Err(err) => {
                        self.status = i18n::tf("status.import_failed", &[("err", &err)]);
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
                            self.status = i18n::tf(
                                "status.transcribed",
                                &[("id", &rec.id), ("title", &rec.memo.title)],
                            );
                            self.selected_archive = Some(rec.id.clone());
                            self.tab = SourceTab::Archive;
                            self.refresh();
                        }
                        Err(err) => {
                            self.status = i18n::tf("status.transcription_failed", &[("err", &err)])
                        }
                    }
                }
                WorkerMsg::Synthesized(result) => {
                    self.busy = false;
                    match *result {
                        Ok(rec) => {
                            self.status =
                                i18n::tf("status.synthesized", &[("title", &rec.memo.title)]);
                            self.selected_archive = Some(rec.id.clone());
                            self.refresh();
                        }
                        Err(err) => {
                            self.status = i18n::tf("status.synthesis_failed", &[("err", &err)])
                        }
                    }
                }
                WorkerMsg::Cleared(result) => {
                    self.busy = false;
                    match *result {
                        Ok(report) => {
                            self.status = clear_report_status(&report);
                            if let Some(selected) = &self.selected_device {
                                if report.removed.iter().any(|id| id == selected) {
                                    self.selected_device = None;
                                }
                            }
                            self.refresh();
                            self.tab = SourceTab::Device;
                        }
                        Err(err) => self.status = i18n::tf("status.clear_failed", &[("err", &err)]),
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
                topic: archived.memo.topic.clone(),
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
                topic: String::new(),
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
        if self.tab == SourceTab::Archive || self.tab == SourceTab::Timeline {
            return self.selected_archived().cloned();
        }
        self.selected_device
            .as_ref()
            .and_then(|id| self.archived_by_id(id).cloned())
    }

    fn import_ids(&mut self, ids: Vec<String>) {
        let Some(device) = self.device.clone() else {
            self.status = i18n::t("status.connect_usb").into();
            return;
        };
        let recordings: Vec<_> = self
            .device_recordings
            .iter()
            .filter(|r| ids.iter().any(|id| id == &r.id))
            .cloned()
            .collect();
        if recordings.is_empty() {
            self.status = i18n::t("status.nothing_to_import").into();
            return;
        }
        self.busy = true;
        self.status = i18n::tf("status.importing", &[("n", &recordings.len().to_string())]);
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
                let _ = tx.send(WorkerMsg::Status(i18n::tf(
                    "status.decoding",
                    &[
                        ("id", &rec.id),
                        ("duration", &format_duration(rec.duration_secs)),
                    ],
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
            self.status = i18n::t("status.connect_usb").into();
            return;
        }
        let archived: Vec<_> = ids
            .into_iter()
            .filter(|id| self.archived_by_id(id).is_some())
            .collect();
        if archived.is_empty() {
            self.status = i18n::t("status.import_before_remove").into();
            return;
        }
        self.confirm_clear = Some(archived);
    }

    fn clear_confirmed(&mut self) {
        let Some(ids) = self.confirm_clear.take() else {
            return;
        };
        let Some(device) = self.device.clone() else {
            self.status = i18n::t("status.connect_usb_short").into();
            return;
        };
        let recordings: Vec<_> = self
            .device_recordings
            .iter()
            .filter(|recording| ids.iter().any(|id| id == &recording.id))
            .cloned()
            .collect();
        if recordings.is_empty() {
            self.status = i18n::t("status.nothing_to_remove").into();
            return;
        }
        self.busy = true;
        self.status = i18n::tf("status.removing", &[("n", &recordings.len().to_string())]);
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
        egui::Window::new(i18n::t("clear.title"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(i18n::tf("clear.confirm", &[("n", &ids.len().to_string())]));
                ui.add_space(6.0);
                ui.label(i18n::t("clear.keep_local"));
                if unarchived > 0 {
                    ui.add_space(6.0);
                    ui.label(i18n::tf(
                        "clear.keep_unarchived",
                        &[("n", &unarchived.to_string())],
                    ));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(i18n::t("clear.remove")).clicked() {
                        confirm = true;
                    }
                    if ui.button(i18n::t("clear.cancel")).clicked() {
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
            self.status = i18n::t("status.import_before_memo").into();
            return;
        };
        let memo = Memo {
            title: self.draft.title.clone(),
            topic: self.draft.topic.clone(),
            tags: split_csv(&self.draft.tags),
            people: split_csv(&self.draft.people),
            project: self.draft.project.clone(),
            summary: self.draft.summary.clone(),
            notes: self.draft.notes.clone(),
            status: self.draft.status,
        };
        match self.archive.update_memo(&target.id, memo) {
            Ok(updated) => {
                self.status = i18n::tf("status.memo_saved", &[("title", &updated.memo.title)]);
                self.refresh();
            }
            Err(err) => self.status = i18n::tf("status.save_failed", &[("err", &err.to_string())]),
        }
    }

    fn synthesize_selected(&mut self) {
        let Some(archived) = self.current_memo_target() else {
            self.status = i18n::t("status.import_before_synthesis").into();
            return;
        };
        self.busy = true;
        self.status = i18n::tf("status.synthesizing", &[("title", &archived.memo.title)]);
        let archive_root = self.archive.root.clone();
        let transcripts_root = self.archive.transcripts_root.clone();
        let id = archived.id.clone();
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let archive = match Archive::open_configured(&archive_root, transcripts_root) {
                Ok(archive) => archive,
                Err(err) => {
                    let _ = tx.send(WorkerMsg::Synthesized(Box::new(Err(err.to_string()))));
                    return;
                }
            };
            let result = (|| {
                let catalog = archive.load_catalog().map_err(|err| err.to_string())?;
                let current = archive
                    .find(&catalog, &id)
                    .map_err(|err| err.to_string())?
                    .clone();
                let transcript =
                    load_archived_transcript(&archive, &current).map_err(|err| err.to_string())?;
                let text = transcript
                    .as_ref()
                    .map(|item| item.text.clone())
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| format!("{}\n{}", current.memo.summary, current.memo.notes));
                if text.trim().is_empty() {
                    return Err(i18n::t("status.nothing_to_synthesize").into());
                }
                let language = transcript
                    .as_ref()
                    .map(|item| item.language.as_str())
                    .unwrap_or("en");
                let synthesis = synthesize_conversation(&text, language, Some(&current.memo))
                    .map_err(|err| err.to_string())?;
                let mut memo = current.memo.clone();
                plaud_decode::resume::apply_synthesis(&mut memo, &synthesis, true);
                archive
                    .update_memo(&id, memo)
                    .map_err(|err| err.to_string())
            })();
            let _ = tx.send(WorkerMsg::Synthesized(Box::new(result)));
        });
    }

    fn transcribe_selected(&mut self) {
        let Some(archived) = self.current_memo_target() else {
            self.status = i18n::t("status.import_before_transcription").into();
            return;
        };
        self.busy = true;
        self.status = i18n::tf("status.transcribing", &[("title", &archived.memo.title)]);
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
            let _ = tx.send(WorkerMsg::Status(i18n::tf(
                "status.whisper",
                &[("id", &id)],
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
            self.status = i18n::t("status.import_before_playback").into();
            return;
        };
        let path = self.archive.audio_path(&archived);
        match self.player.play_file(&path) {
            Ok(()) => self.status = i18n::tf("status.playing", &[("title", &archived.memo.title)]),
            Err(err) => self.status = err.to_string(),
        }
    }

    fn play_clip(&mut self, start: f64, end: f64) {
        let Some(archived) = self.current_memo_target() else {
            self.status = i18n::t("status.import_before_playback").into();
            return;
        };
        let path = self.archive.audio_path(&archived);
        match self.player.play_clip(&path, start, end) {
            Ok(()) => {
                self.status = i18n::tf(
                    "status.playing_range",
                    &[
                        ("start", &format_timestamp(start)),
                        ("end", &format_timestamp(end)),
                    ],
                );
            }
            Err(err) => self.status = err.to_string(),
        }
    }

    fn stop_playback(&mut self) {
        self.player.stop();
        self.status = i18n::t("status.playback_stopped").into();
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
                self.status = i18n::tf("status.transcript_error", &[("err", &err.to_string())]);
            }
        }
    }

    fn sync_timeline(&mut self) {
        let Some(archived) = self.current_memo_target() else {
            self.timeline = None;
            return;
        };
        let selected = self
            .timeline
            .as_ref()
            .filter(|draft| draft.id == archived.id)
            .and_then(|draft| draft.selected_marker.clone());
        let cursor = self
            .timeline
            .as_ref()
            .filter(|draft| draft.id == archived.id)
            .map(|draft| draft.cursor)
            .unwrap_or(0.0);
        let filter = self
            .timeline
            .as_ref()
            .filter(|draft| draft.id == archived.id)
            .and_then(|draft| draft.filter);
        let title = self
            .timeline
            .as_ref()
            .filter(|draft| draft.id == archived.id)
            .map(|draft| draft.title.clone())
            .unwrap_or_default();
        let note = self
            .timeline
            .as_ref()
            .filter(|draft| draft.id == archived.id)
            .map(|draft| draft.note.clone())
            .unwrap_or_default();
        match load_archived_timeline(&self.archive, &archived) {
            Ok(timeline) => {
                let selected_marker =
                    selected.filter(|id| timeline.markers.iter().any(|marker| marker.id == *id));
                self.timeline = Some(TimelineDraft {
                    id: archived.id,
                    timeline,
                    selected_marker,
                    cursor: cursor.clamp(0.0, archived.duration_secs.max(0.0)),
                    filter,
                    title,
                    note,
                });
            }
            Err(err) => {
                self.timeline = None;
                self.status = i18n::tf("status.timeline_error", &[("err", &err.to_string())]);
            }
        }
    }

    fn persist_timeline(&mut self) {
        let Some(draft) = self.timeline.as_ref() else {
            self.status = i18n::t("status.no_timeline").into();
            return;
        };
        let id = draft.id.clone();
        let timeline = draft.timeline.clone();
        match save_timeline(&self.archive, &id, timeline) {
            Ok((_, saved)) => {
                if let Some(draft) = self.timeline.as_mut() {
                    draft.timeline = saved;
                }
            }
            Err(err) => {
                self.status = i18n::tf("status.timeline_save_failed", &[("err", &err.to_string())])
            }
        }
    }

    fn mark_timeline(&mut self, kind: MarkerKind) {
        let Some(archived) = self.current_memo_target() else {
            self.status = i18n::t("status.import_before_mark").into();
            return;
        };
        if self.timeline.as_ref().map(|draft| draft.id.as_str()) != Some(archived.id.as_str()) {
            self.sync_timeline();
        }
        let (at, end, speaker, fallback_title) = self.timeline_mark_anchor(&archived);
        let Some(draft) = self.timeline.as_mut() else {
            return;
        };
        let title = if draft.title.trim().is_empty() {
            fallback_title
        } else {
            draft.title.trim().to_string()
        };
        let id = draft.timeline.add_marker(TimelineMarker {
            id: String::new(),
            at,
            end,
            kind,
            title,
            note: draft.note.trim().to_string(),
            state: MarkerState::Open,
            speaker,
        });
        draft.selected_marker = Some(id);
        draft.cursor = at;
        draft.title.clear();
        draft.note.clear();
        self.persist_timeline();
        self.status = i18n::tf(
            "status.marked",
            &[
                ("kind", i18n::marker_kind_label(kind)),
                ("time", &format_timestamp(at)),
            ],
        );
    }

    fn timeline_mark_anchor(
        &self,
        archived: &ArchivedRecording,
    ) -> (f64, Option<f64>, Option<String>, String) {
        if let Some(transcript) = self
            .transcript
            .as_ref()
            .filter(|draft| draft.id == archived.id)
        {
            if let Some(index) = transcript.selected_segment {
                if let Some(segment) = transcript.transcript.segments.get(index) {
                    let title = clip_title(&segment.text, segment.speaker.as_str());
                    return (
                        segment.start,
                        Some(segment.end),
                        Some(segment.speaker.clone()),
                        title,
                    );
                }
            }
        }
        let at = self
            .timeline
            .as_ref()
            .map(|draft| draft.cursor)
            .unwrap_or(0.0)
            .clamp(0.0, archived.duration_secs.max(0.0));
        (
            at,
            None,
            None,
            i18n::tf("timeline.mark_at", &[("time", &format_timestamp(at))]),
        )
    }

    fn save_transcript_draft(&mut self) {
        let Some(draft) = self.transcript.as_ref() else {
            self.status = i18n::t("status.no_transcript").into();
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
                self.status = i18n::tf("status.transcript_saved", &[("id", &id)]);
            }
            Err(err) => {
                self.status = i18n::tf(
                    "status.transcript_save_failed",
                    &[("err", &err.to_string())],
                )
            }
        }
    }

    fn consolidate_transcript(&mut self) {
        let Some(draft) = self.transcript.as_ref() else {
            self.status = i18n::t("status.no_consolidate").into();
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
                self.status = i18n::tf("status.consolidated", &[("title", &updated.memo.title)]);
                self.refresh();
            }
            Err(err) => {
                self.status = i18n::tf("status.consolidate_failed", &[("err", &err.to_string())])
            }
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
            self.status = i18n::t("prefs.required_folders").into();
            return;
        }
        let transcripts_dir = if self.prefs_draft.transcripts_with_archive {
            None
        } else {
            let path = PathBuf::from(self.prefs_draft.transcripts_dir.trim());
            if path.as_os_str().is_empty() {
                self.status = i18n::t("prefs.required_transcripts").into();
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
                temperature: self
                    .prefs_draft
                    .resume_temperature
                    .trim()
                    .parse()
                    .unwrap_or(self.prefs.resume.temperature),
                max_tokens: self
                    .prefs_draft
                    .resume_max_tokens
                    .trim()
                    .parse()
                    .unwrap_or(self.prefs.resume.max_tokens),
                timeout_secs: self
                    .prefs_draft
                    .resume_timeout
                    .trim()
                    .parse()
                    .unwrap_or(self.prefs.resume.timeout_secs),
                cli_path: {
                    let path = self.prefs_draft.cursor_cli.trim();
                    if path.is_empty() {
                        None
                    } else {
                        Some(path.to_string())
                    }
                },
            },
            language: self.prefs_draft.language,
        };
        if let Err(err) = prefs.save() {
            self.status = i18n::tf("prefs.save_failed", &[("err", &err.to_string())]);
            return;
        }
        Preferences::set_runtime_overrides(
            Some(prefs.data_dir.clone()),
            Some(prefs.archive_dir.clone()),
            Some(prefs.transcripts_dir.clone()),
        );
        self.archive = open_archive_from_prefs(&prefs);
        self.prefs = prefs;
        i18n::apply_choice(self.prefs.language);
        self.selected_archive = None;
        self.transcript = None;
        self.timeline = None;
        self.prefs_open = false;
        self.refresh();
        self.status = i18n::tf(
            "prefs.saved",
            &[
                ("archive", &self.prefs.archive_dir.display().to_string()),
                (
                    "transcripts",
                    &i18n::transcripts_label(
                        &self.prefs.archive_dir.display().to_string(),
                        self.prefs
                            .transcripts_dir
                            .as_ref()
                            .map(|path| path.display().to_string())
                            .as_deref(),
                    ),
                ),
            ],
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
        let mut connect_cursor = false;
        egui::Window::new(i18n::t("prefs.title"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .show(ctx, |ui| {
                pane_scroll(ui, "preferences-scroll", |ui| {
                    ui.label(i18n::t("prefs.intro"));
                    ui.add_space(8.0);
                    ui.label(RichText::new(i18n::t("prefs.language")).strong());
                    ui.label(RichText::new(i18n::t("prefs.language_hint")).weak());
                    let previous_language = self.prefs_draft.language;
                    egui::ComboBox::from_id_salt("ui-language")
                        .selected_text(language_choice_label(self.prefs_draft.language))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.prefs_draft.language,
                                Language::System,
                                language_choice_label(Language::System),
                            );
                            ui.selectable_value(
                                &mut self.prefs_draft.language,
                                Language::En,
                                i18n::t("prefs.language.en"),
                            );
                            ui.selectable_value(
                                &mut self.prefs_draft.language,
                                Language::Fr,
                                i18n::t("prefs.language.fr"),
                            );
                        });
                    if self.prefs_draft.language != previous_language {
                        i18n::apply_choice(self.prefs_draft.language);
                    }
                    ui.add_space(8.0);
                    folder_field(
                        ui,
                        i18n::t("prefs.local_data"),
                        i18n::t("prefs.local_data_hint"),
                        &mut self.prefs_draft.data_dir,
                    );
                    ui.add_space(8.0);
                    folder_field(
                        ui,
                        i18n::t("prefs.archives"),
                        i18n::t("prefs.archives_hint"),
                        &mut self.prefs_draft.archive_dir,
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new(i18n::t("prefs.transcriptions")).strong());
                    ui.label(i18n::t("prefs.transcriptions_hint"));
                    ui.checkbox(
                        &mut self.prefs_draft.transcripts_with_archive,
                        i18n::t("prefs.store_with_archive"),
                    );
                    ui.add_enabled_ui(!self.prefs_draft.transcripts_with_archive, |ui| {
                        folder_field(
                            ui,
                            i18n::t("prefs.transcriptions_folder"),
                            i18n::t("prefs.transcriptions_folder_hint"),
                            &mut self.prefs_draft.transcripts_dir,
                        );
                    });
                    ui.add_space(12.0);
                    ui.label(RichText::new(i18n::t("prefs.ai_api")).strong());
                    ui.label(i18n::t("prefs.ai_help"));
                    ui.horizontal(|ui| {
                        ui.label(i18n::t("prefs.provider"));
                        let previous = self.prefs_draft.resume_provider;
                        egui::ComboBox::from_id_salt("resume-provider")
                            .selected_text(provider_label(self.prefs_draft.resume_provider))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.prefs_draft.resume_provider,
                                    ResumeProvider::Ollama,
                                    i18n::t("prefs.provider.ollama"),
                                );
                                ui.selectable_value(
                                    &mut self.prefs_draft.resume_provider,
                                    ResumeProvider::Openai,
                                    i18n::t("prefs.provider.openai"),
                                );
                                ui.selectable_value(
                                    &mut self.prefs_draft.resume_provider,
                                    ResumeProvider::Cursor,
                                    i18n::t("prefs.provider.cursor"),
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
                    ui.label(i18n::t("prefs.api_url"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs_draft.resume_url)
                            .desired_width(f32::INFINITY)
                            .hint_text(self.prefs_draft.resume_provider.default_url()),
                    );
                    ui.label(i18n::t("prefs.model"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs_draft.resume_model)
                            .desired_width(f32::INFINITY)
                            .hint_text(self.prefs_draft.resume_provider.default_model()),
                    );
                    ui.label(i18n::t("prefs.api_key"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs_draft.resume_api_key)
                            .desired_width(f32::INFINITY)
                            .password(true)
                            .hint_text(i18n::t("prefs.api_key_hint")),
                    );
                    ui.horizontal(|ui| {
                        ui.label(i18n::t("prefs.temperature"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.prefs_draft.resume_temperature)
                                .desired_width(80.0),
                        );
                        ui.label(i18n::t("prefs.max_tokens"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.prefs_draft.resume_max_tokens)
                                .desired_width(80.0),
                        );
                        ui.label(i18n::t("prefs.timeout"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.prefs_draft.resume_timeout)
                                .desired_width(80.0),
                        );
                    });
                    ui.label(i18n::t("prefs.cursor_cli"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs_draft.cursor_cli)
                            .desired_width(f32::INFINITY)
                            .hint_text("agent"),
                    );
                    if ui.button(i18n::t("prefs.connect_cursor")).clicked() {
                        connect_cursor = true;
                    }
                    if !self.prefs_draft.cursor_status.is_empty() {
                        ui.label(RichText::new(&self.prefs_draft.cursor_status).weak());
                    }
                    ui.label(RichText::new(i18n::t("prefs.api_examples")).weak());
                    ui.add_space(8.0);
                    ui.label(RichText::new(i18n::t("prefs.paths_note")).weak());
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button(i18n::t("prefs.save")).clicked() {
                            save = true;
                        }
                        if ui.button(i18n::t("prefs.cancel")).clicked() {
                            cancel = true;
                        }
                        if ui.button(i18n::t("prefs.reset")).clicked() {
                            reset = true;
                        }
                    });
                });
            });
        self.prefs_open = open && !cancel;
        if reset {
            self.prefs_draft = PrefsDraft::from_preferences(&Preferences::default());
            i18n::apply_choice(self.prefs_draft.language);
            self.prefs_open = true;
        }
        if cancel || (!open && !save) {
            i18n::apply_choice(self.prefs.language);
        }
        if connect_cursor {
            let mut config = ResumeConfig {
                provider: ResumeProvider::Cursor,
                base_url: self.prefs_draft.resume_url.clone(),
                model: self.prefs_draft.resume_model.clone(),
                api_key: None,
                temperature: self.prefs.resume.temperature,
                max_tokens: self.prefs.resume.max_tokens,
                timeout_secs: self.prefs.resume.timeout_secs,
                cli_path: {
                    let path = self.prefs_draft.cursor_cli.trim();
                    if path.is_empty() {
                        None
                    } else {
                        Some(path.to_string())
                    }
                },
            };
            match connect_local_cursor_account(&mut config) {
                Ok(status) => {
                    self.prefs_draft.resume_provider = ResumeProvider::Cursor;
                    self.prefs_draft.resume_url = config.base_url;
                    self.prefs_draft.resume_model = config.model;
                    if let Some(path) = config.cli_path {
                        self.prefs_draft.cursor_cli = path;
                    }
                    self.prefs_draft.cursor_status = status;
                }
                Err(err) => {
                    self.prefs_draft.cursor_status = err.to_string();
                    if let Ok(status) =
                        cursor_account_status(Some(self.prefs_draft.cursor_cli.as_str()))
                    {
                        self.prefs_draft.cursor_status = status;
                    }
                }
            }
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
                ui.menu_button(i18n::t("menu.file"), |ui| {
                    if ui.button(i18n::t("menu.preferences")).clicked() {
                        self.open_preferences();
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !self.busy && !self.archived_device_ids().is_empty(),
                            egui::Button::new(i18n::t("menu.clear_archived")),
                        )
                        .clicked()
                    {
                        let ids = self.archived_device_ids();
                        self.request_clear(ids);
                        ui.close();
                    }
                    if ui.button(i18n::t("menu.quit")).clicked() {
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
                    ui.label(i18n::tf("header.serial", &[("serial", &device.serial)]));
                    ui.label(RichText::new(&device.firmware).weak());
                } else {
                    ui.label(RichText::new(i18n::t("header.device_offline")).italics());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!self.busy, egui::Button::new(i18n::t("header.import_all")))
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
                            egui::Button::new(i18n::t("header.clear_archived")),
                        )
                        .on_hover_text(i18n::t("header.clear_archived_hover"))
                        .clicked()
                    {
                        let ids = self.archived_device_ids();
                        self.request_clear(ids);
                    }
                    if ui.button(i18n::t("header.refresh")).clicked() {
                        self.refresh();
                    }
                    if ui.button(i18n::t("header.preferences")).clicked() {
                        self.open_preferences();
                    }
                });
            });
            ui.add_space(8.0);
            let previous_tab = self.tab;
            ui.horizontal(|ui| {
                perspective_tab(ui, &mut self.tab, SourceTab::Device, i18n::t("tab.device"));
                perspective_tab(
                    ui,
                    &mut self.tab,
                    SourceTab::Archive,
                    i18n::t("tab.archive"),
                );
                perspective_tab(
                    ui,
                    &mut self.tab,
                    SourceTab::Timeline,
                    i18n::t("tab.history"),
                );
            });
            ui.label(
                RichText::new(match self.tab {
                    SourceTab::Device => i18n::t("tab.device_help"),
                    SourceTab::Archive => i18n::t("tab.archive_help"),
                    SourceTab::Timeline => i18n::t("tab.history_help"),
                })
                .weak(),
            );
            if self.tab != previous_tab {
                if self.tab == SourceTab::Timeline {
                    self.sync_history_focus();
                }
                self.sync_draft();
                self.sync_transcript();
                self.sync_timeline();
            }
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
                ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text(if self.tab == SourceTab::Timeline {
                            i18n::t("search.history")
                        } else {
                            i18n::t("search.library")
                        })
                        .desired_width(f32::INFINITY),
                );
                ui.separator();
                match self.tab {
                    SourceTab::Device => self.device_list(ui),
                    SourceTab::Archive => self.archive_list(ui),
                    SourceTab::Timeline => self.timeline_list(ui),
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
                ui.label(i18n::t("list.no_device_recordings"));
            }
            for rec in rows {
                let archived = self.archived_by_id(&rec.id).is_some();
                let selected = self.selected_device.as_deref() == Some(rec.id.as_str());
                let label = format!(
                    "{}  {}  {}\n{}{}",
                    i18n::format_relative_time(rec.started_at),
                    i18n::kind_label(rec.kind),
                    format_duration(rec.duration_secs),
                    rec.id,
                    if archived {
                        i18n::t("list.archived_suffix")
                    } else {
                        ""
                    }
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
                    self.sync_timeline();
                }
            }
        });
    }

    fn archive_list(&mut self, ui: &mut egui::Ui) {
        let query = self.query.clone();
        let indexed = if query.trim().is_empty() {
            None
        } else {
            self.archive.search_index(&query, 200).ok()
        };
        pane_scroll(ui, "archive-list", |ui| {
            let rows: Vec<_> = if let Some(hits) = &indexed {
                hits.iter()
                    .filter_map(|hit| self.catalog.iter().find(|rec| rec.id == hit.id).cloned())
                    .collect()
            } else {
                self.catalog
                    .iter()
                    .filter(|r| r.matches_query(&query))
                    .cloned()
                    .collect()
            };
            if rows.is_empty() {
                ui.label(i18n::t("list.archive_empty"));
            }
            for rec in rows {
                let selected = self.selected_archive.as_deref() == Some(rec.id.as_str());
                let label = format!(
                    "{}\n{} · {} · {}",
                    rec.memo.title,
                    i18n::format_relative_time(rec.started_at),
                    i18n::kind_label(rec.kind),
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
                    self.sync_timeline();
                }
            }
        });
    }

    fn detail_panel(&mut self, ui: &mut egui::Ui) {
        if self.tab == SourceTab::Timeline {
            self.history_day_panel(ui);
            return;
        }
        ui.heading(i18n::t("recording.heading"));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut self.recording_pane,
                RecordingPaneTab::Processed,
                i18n::t("tab.processed"),
            );
            ui.selectable_value(
                &mut self.recording_pane,
                RecordingPaneTab::Collected,
                i18n::t("tab.collected"),
            );
        });
        ui.add_space(8.0);

        if self.tab == SourceTab::Device {
            if let Some(rec) = self.selected_device_recording().cloned() {
                match self.recording_pane {
                    RecordingPaneTab::Processed => self.device_processed_panel(ui, &rec),
                    RecordingPaneTab::Collected => self.collected_panel(ui),
                }
                return;
            }
        }

        if self.selected_archived().is_some() {
            match self.recording_pane {
                RecordingPaneTab::Processed => self.archive_processed_panel(ui),
                RecordingPaneTab::Collected => self.collected_panel(ui),
            }
        } else {
            ui.label(i18n::t("recording.select"));
            ui.add_space(12.0);
            ui.label(i18n::t("recording.product"));
            ui.label(i18n::t("recording.usb"));
        }
    }

    fn device_processed_panel(&mut self, ui: &mut egui::Ui, rec: &DeviceRecording) {
        let archived = self.archived_by_id(&rec.id).cloned();
        kind_chip(ui, rec.kind);
        let title = archived
            .as_ref()
            .map(|item| item.memo.title.clone())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| device_recording_title(rec));
        ui.label(RichText::new(title).size(22.0).strong());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            status_chip(
                ui,
                if archived.is_some() {
                    i18n::t("recording.transferred")
                } else {
                    i18n::t("recording.on_note")
                },
                archived.is_some(),
            );
            if let Some(item) = &archived {
                status_chip(ui, i18n::memo_status_label(item.memo.status), true);
            }
        });
        ui.add_space(10.0);
        ui.label(RichText::new(i18n::t("recording.pipeline")).strong());
        process_step(
            ui,
            true,
            i18n::t("recording.on_note"),
            i18n::t("recording.usb_listed"),
        );
        process_step(
            ui,
            archived.is_some(),
            i18n::t("recording.transferred"),
            if archived.is_some() {
                i18n::t("recording.archive_ready")
            } else {
                i18n::t("recording.import_to_keep")
            },
        );
        let has_transcript = archived
            .as_ref()
            .is_some_and(|item| self.archive.transcript_json_path(item).exists());
        process_step(
            ui,
            has_transcript,
            i18n::t("recording.transcript"),
            if has_transcript {
                i18n::t("recording.sentences_ready")
            } else {
                i18n::t("recording.transcribe_to_collect")
            },
        );
        let marks = self
            .timeline
            .as_ref()
            .map(|draft| draft.timeline.markers.len())
            .unwrap_or(0);
        process_step(
            ui,
            marks > 0,
            i18n::t("recording.timeline"),
            &i18n::tf("recording.marks", &[("n", &marks.to_string())]),
        );
        if let Some(item) = &archived {
            process_step(
                ui,
                item.memo.status != MemoStatus::Inbox,
                i18n::t("recording.memo"),
                i18n::memo_status_label(item.memo.status),
            );
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy && archived.is_none(),
                    egui::Button::new(i18n::t("recording.import_decode")),
                )
                .clicked()
            {
                self.import_ids(vec![rec.id.clone()]);
            }
            if ui
                .add_enabled(
                    archived.is_some(),
                    egui::Button::new(i18n::t("recording.play_archived")),
                )
                .clicked()
            {
                self.selected_archive = Some(rec.id.clone());
                self.play_selected();
            }
            if ui.button(i18n::t("recording.stop")).clicked() {
                self.stop_playback();
            }
            if ui
                .add_enabled(
                    !self.busy && archived.is_some(),
                    egui::Button::new(i18n::t("recording.transcribe")),
                )
                .clicked()
            {
                self.selected_archive = Some(rec.id.clone());
                self.transcribe_selected();
            }
            if ui
                .add_enabled(
                    !self.busy && archived.is_some(),
                    egui::Button::new(i18n::t("recording.remove")),
                )
                .on_hover_text(i18n::t("recording.remove_hover"))
                .clicked()
            {
                self.request_clear(vec![rec.id.clone()]);
            }
        });
        ui.add_space(12.0);
        ui.label(i18n::tf(
            "recording.started",
            &[
                ("when", &i18n::format_relative_time(rec.started_at)),
                ("duration", &format_duration(rec.duration_secs)),
            ],
        ));
        ui.label(
            RichText::new(i18n::tf(
                "recording.frames",
                &[
                    ("id", &rec.id),
                    ("frames", &rec.frame_count.to_string()),
                    ("bytes", &rec.size_bytes.to_string()),
                ],
            ))
            .weak(),
        );
        ui.label(
            RichText::new(i18n::tf(
                "recording.source",
                &[("path", &rec.source_path.display().to_string())],
            ))
            .weak(),
        );
        if archived.is_none() {
            ui.add_space(8.0);
            ui.label(i18n::t("recording.asr_help"));
        }
    }

    fn archive_processed_panel(&mut self, ui: &mut egui::Ui) {
        let Some(rec) = self.selected_archived().cloned() else {
            return;
        };
        let on_device = self
            .device_recordings
            .iter()
            .any(|recording| recording.id == rec.id);
        kind_chip(ui, rec.kind);
        ui.label(RichText::new(&rec.memo.title).size(22.0).strong());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            status_chip(
                ui,
                if on_device {
                    i18n::t("recording.transferred")
                } else {
                    i18n::t("recording.cleared")
                },
                true,
            );
            status_chip(ui, i18n::memo_status_label(rec.memo.status), true);
        });
        ui.add_space(10.0);
        ui.label(RichText::new(i18n::t("recording.pipeline")).strong());
        process_step(
            ui,
            true,
            i18n::t("recording.transferred"),
            i18n::t("recording.archive_ready"),
        );
        let has_transcript = self.archive.transcript_json_path(&rec).exists();
        process_step(
            ui,
            has_transcript,
            i18n::t("recording.transcript"),
            if has_transcript {
                i18n::t("recording.sentences_ready")
            } else {
                i18n::t("recording.transcribe_to_collect")
            },
        );
        let marks = self
            .timeline
            .as_ref()
            .map(|draft| draft.timeline.markers.len())
            .unwrap_or(0);
        process_step(
            ui,
            marks > 0,
            i18n::t("recording.timeline"),
            &i18n::tf("recording.marks", &[("n", &marks.to_string())]),
        );
        process_step(
            ui,
            rec.memo.status != MemoStatus::Inbox,
            i18n::t("recording.memo"),
            i18n::memo_status_label(rec.memo.status),
        );
        process_step(
            ui,
            !rec.memo.summary.trim().is_empty(),
            i18n::t("recording.synthesis"),
            if rec.memo.summary.trim().is_empty() {
                i18n::t("recording.no_summary")
            } else {
                i18n::t("recording.summary_ready")
            },
        );
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui.button(i18n::t("recording.play_audio")).clicked() {
                self.play_selected();
            }
            if ui.button(i18n::t("recording.stop")).clicked() {
                self.stop_playback();
            }
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(i18n::t("recording.transcribe_resume")),
                )
                .clicked()
            {
                self.transcribe_selected();
            }
        });
        ui.add_space(12.0);
        ui.label(i18n::tf(
            "recording.started",
            &[
                ("when", &i18n::format_relative_time(rec.started_at)),
                ("duration", &format_duration(rec.duration_secs)),
            ],
        ));
        ui.label(
            RichText::new(i18n::tf(
                "recording.sha",
                &[
                    ("id", &rec.id),
                    ("sha", &rec.sha256[..12.min(rec.sha256.len())]),
                ],
            ))
            .weak(),
        );
        ui.label(
            RichText::new(i18n::tf(
                "recording.folder",
                &[(
                    "path",
                    &self
                        .archive
                        .root
                        .join(&rec.relative_dir)
                        .display()
                        .to_string(),
                )],
            ))
            .weak(),
        );
    }

    fn collected_panel(&mut self, ui: &mut egui::Ui) {
        if self.current_memo_target().is_none() {
            ui.label(i18n::t("collected.need_import"));
            return;
        }
        ui.label(i18n::t("collected.help"));
        ui.add_space(8.0);
        self.timeline_panel(ui);
        ui.add_space(16.0);
        self.transcript_panel(ui);
    }

    fn transcript_panel(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new(i18n::t("transcript.heading")).strong());
        ui.label(i18n::t("transcript.help"));
        ui.add_space(6.0);

        if self.transcript.is_none() {
            ui.label(i18n::t("transcript.missing"));
            return;
        }

        let mut play_clip = None;
        let mut save = false;
        let mut consolidate = false;
        let mut stop = false;

        {
            let draft = self.transcript.as_mut().expect("transcript draft");
            ui.horizontal(|ui| {
                ui.label(i18n::tf(
                    "transcript.meta",
                    &[
                        ("language", &draft.transcript.language),
                        ("model", &draft.transcript.model),
                        ("sentences", &draft.transcript.segments.len().to_string()),
                        ("words", &draft.transcript.words.len().to_string()),
                    ],
                ));
                if draft.dirty {
                    ui.colored_label(
                        Color32::from_rgb(220, 180, 80),
                        i18n::t("transcript.unsaved"),
                    );
                }
            });
            ui.horizontal(|ui| {
                if ui.button(i18n::t("transcript.save")).clicked() {
                    save = true;
                }
                if ui.button(i18n::t("transcript.consolidate")).clicked() {
                    consolidate = true;
                }
                if ui.button(i18n::t("transcript.stop_clip")).clicked() {
                    stop = true;
                }
            });
            ui.add(
                egui::TextEdit::singleline(&mut draft.query)
                    .hint_text(i18n::t("search.transcript"))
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
                    ui.label(i18n::t("transcript.no_match"));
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
                            if ui
                                .small_button(i18n::t("transcript.play_sentence"))
                                .clicked()
                            {
                                draft.selected_segment = Some(index);
                                play_clip = Some((start, end));
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label(i18n::t("transcript.speaker"));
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
                            ui.label(RichText::new(i18n::t("transcript.words")).weak());
                            ui.horizontal_wrapped(|ui| {
                                let word_indices = draft.transcript.word_indices_for_segment(index);
                                if word_indices.is_empty() {
                                    ui.label(i18n::t("transcript.no_words"));
                                }
                                for word_index in word_indices {
                                    let word = &draft.transcript.words[word_index];
                                    let label =
                                        format!("{}  {}", word.text, format_timestamp(word.start));
                                    if ui
                                        .small_button(label)
                                        .on_hover_text(i18n::tf(
                                            "transcript.play_range",
                                            &[
                                                ("start", &format_timestamp(word.start)),
                                                ("end", &format_timestamp(word.end)),
                                            ],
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

    fn history_matches(&self) -> Vec<ArchivedRecording> {
        let query = self.query.trim();
        let mut rows = if query.is_empty() {
            self.catalog.clone()
        } else if let Ok(hits) = self.archive.search_index(query, 200) {
            let ranked: Vec<_> = hits
                .iter()
                .filter_map(|hit| self.catalog.iter().find(|rec| rec.id == hit.id).cloned())
                .collect();
            if ranked.is_empty() {
                self.catalog
                    .iter()
                    .filter(|recording| recording.matches_query(query))
                    .cloned()
                    .collect()
            } else {
                ranked
            }
        } else {
            self.catalog
                .iter()
                .filter(|recording| recording.matches_query(query))
                .cloned()
                .collect()
        };
        if let Some(project) = &self.history_project {
            rows.retain(|recording| recording_project(recording).eq_ignore_ascii_case(project));
        }
        if let Some(topic) = &self.history_topic {
            rows.retain(|recording| recording_topic(recording).eq_ignore_ascii_case(topic));
        }
        rows.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));
        rows
    }

    fn history_visible_rows(&self) -> Vec<ArchivedRecording> {
        let matches = self.history_matches();
        if self.history_day_only {
            matches
                .into_iter()
                .filter(|rec| rec.started_at.date_naive() == self.history_day)
                .collect()
        } else {
            matches
        }
    }

    fn history_topics(&self) -> Vec<(String, usize)> {
        count_history_labels(&self.catalog, recording_topic)
    }

    fn history_projects(&self) -> Vec<(String, usize)> {
        count_history_labels(&self.catalog, recording_project)
    }

    fn follow_history_topic(&mut self, topic: Option<String>) {
        self.history_topic = topic;
        self.history_day_only = false;
        self.selected_archive = None;
        self.sync_history_focus();
        self.sync_draft();
        self.sync_transcript();
        self.sync_timeline();
    }

    fn follow_history_project(&mut self, project: Option<String>) {
        self.history_project = project;
        self.history_day_only = false;
        self.selected_archive = None;
        self.sync_history_focus();
        self.sync_draft();
        self.sync_transcript();
        self.sync_timeline();
    }

    fn sync_history_focus(&mut self) {
        let matches = self.history_matches();
        if let Some(selected) = self
            .selected_archive
            .as_ref()
            .and_then(|id| matches.iter().find(|rec| rec.id == *id).cloned())
        {
            self.history_day = selected.started_at.date_naive();
            self.history_month = month_start(self.history_day);
            return;
        }
        if let Some(first) = matches
            .iter()
            .find(|rec| rec.started_at.date_naive() == self.history_day)
            .cloned()
            .or_else(|| {
                matches
                    .iter()
                    .max_by(|a, b| a.started_at.cmp(&b.started_at))
                    .cloned()
            })
        {
            self.history_day = first.started_at.date_naive();
            self.history_month = month_start(self.history_day);
            self.selected_archive = Some(first.id.clone());
            self.selected_device = Some(first.id.clone());
        } else if let Some(latest) = self.catalog.last() {
            self.history_day = latest.started_at.date_naive();
            self.history_month = month_start(self.history_day);
        }
    }

    fn select_history_recording(&mut self, id: String) {
        self.selected_archive = Some(id.clone());
        self.selected_device = Some(id);
        if let Some(rec) = self.selected_archived() {
            self.history_day = rec.started_at.date_naive();
            self.history_month = month_start(self.history_day);
        }
        self.sync_draft();
        self.sync_transcript();
        self.sync_timeline();
    }

    fn timeline_list(&mut self, ui: &mut egui::Ui) {
        let matches = self.history_matches();
        ui.label(RichText::new(i18n::t("history.projects")).strong());
        ui.label(RichText::new(i18n::t("history.projects_help")).weak());
        ui.add_space(4.0);
        let projects = self.history_projects();
        let selected_project = self.history_project.clone();
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(
                    selected_project.is_none(),
                    i18n::t("history.all_projects_chip"),
                )
                .clicked()
            {
                self.follow_history_project(None);
            }
            for (project, count) in projects {
                let selected = selected_project
                    .as_ref()
                    .is_some_and(|current| current.eq_ignore_ascii_case(&project));
                if ui
                    .selectable_label(
                        selected,
                        i18n::tf(
                            "history.topic_count",
                            &[("topic", &project), ("n", &count.to_string())],
                        ),
                    )
                    .clicked()
                {
                    self.follow_history_project(Some(project));
                }
            }
        });
        ui.add_space(8.0);
        ui.label(RichText::new(i18n::t("history.topics")).strong());
        ui.label(RichText::new(i18n::t("history.topics_help")).weak());
        ui.add_space(4.0);
        let topics = self.history_topics();
        let selected_topic = self.history_topic.clone();
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(selected_topic.is_none(), i18n::t("history.all_topics_chip"))
                .clicked()
            {
                self.follow_history_topic(None);
            }
            for (topic, count) in topics {
                let selected = selected_topic
                    .as_ref()
                    .is_some_and(|current| current.eq_ignore_ascii_case(&topic));
                if ui
                    .selectable_label(
                        selected,
                        i18n::tf(
                            "history.topic_count",
                            &[("topic", &topic), ("n", &count.to_string())],
                        ),
                    )
                    .clicked()
                {
                    self.follow_history_topic(Some(topic));
                }
            }
        });
        ui.add_space(8.0);
        ui.label(RichText::new(i18n::t("history.calendar")).strong());
        ui.label(RichText::new(i18n::t("history.calendar_help")).weak());
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("‹").clicked() {
                self.history_month = prev_month(self.history_month);
            }
            ui.label(
                RichText::new(i18n::format_month_year(self.history_month))
                    .strong()
                    .size(16.0),
            );
            if ui.button("›").clicked() {
                self.history_month = next_month(self.history_month);
            }
        });
        ui.add_space(4.0);
        egui::Grid::new("history-calendar")
            .num_columns(7)
            .spacing([4.0, 4.0])
            .show(ui, |ui| {
                for weekday in 1..=7 {
                    ui.label(RichText::new(i18n::weekday_short(weekday)).weak());
                }
                ui.end_row();
                let first = month_start(self.history_month);
                let start_pad = first.weekday().num_days_from_monday() as i64;
                let mut cursor = first - Duration::days(start_pad);
                for _ in 0..6 {
                    for _ in 0..7 {
                        let in_month = cursor.month() == first.month();
                        let day_matches: Vec<_> = matches
                            .iter()
                            .filter(|rec| rec.started_at.date_naive() == cursor)
                            .collect();
                        let selected = cursor == self.history_day;
                        let label = if day_matches.is_empty() {
                            format!("{}", cursor.day())
                        } else {
                            format!("{} · {}", cursor.day(), day_matches.len())
                        };
                        let mut text = RichText::new(label);
                        if !in_month {
                            text = text.weak();
                        }
                        if !day_matches.is_empty() {
                            text = text.strong();
                        }
                        if ui
                            .add_sized(
                                Vec2::new(44.0, 32.0),
                                egui::Button::selectable(selected && self.history_day_only, text),
                            )
                            .clicked()
                        {
                            self.history_day = cursor;
                            self.history_month = month_start(cursor);
                            self.history_day_only = true;
                            if let Some(first_note) = day_matches.first() {
                                let id = first_note.id.clone();
                                self.select_history_recording(id);
                            }
                        }
                        cursor += Duration::days(1);
                    }
                    ui.end_row();
                }
            });
        ui.add_space(8.0);
        ui.separator();
        let day_rows = self.history_visible_rows();
        ui.horizontal(|ui| {
            if ui
                .selectable_label(!self.history_day_only, i18n::t("history.all_notes"))
                .clicked()
            {
                self.history_day_only = false;
            }
        });
        ui.label(RichText::new(history_scope_label(self, day_rows.len())).strong());
        pane_scroll(ui, "history-day-list", |ui| {
            if self.catalog.is_empty() {
                ui.label(i18n::t("list.history_empty"));
            } else if day_rows.is_empty() {
                ui.label(i18n::t("list.no_discussions"));
            }
            for rec in day_rows {
                let selected = self.selected_archive.as_deref() == Some(rec.id.as_str());
                let label = format!(
                    "{}  {}\n{} · {}",
                    i18n::format_relative_time(rec.started_at),
                    format_duration(rec.duration_secs),
                    rec.memo.title,
                    note_preview(&rec.memo.notes)
                );
                if ui
                    .add_sized(
                        Vec2::new(ui.available_width(), 48.0),
                        egui::Button::selectable(selected, label),
                    )
                    .clicked()
                {
                    self.select_history_recording(rec.id.clone());
                }
            }
        });
    }

    fn history_day_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading(i18n::t("history.heading"));
        ui.label(i18n::t("history.follow_help"));
        ui.add_space(8.0);
        let rows = self.history_visible_rows();
        let title = if let Some(project) = &self.history_project {
            project.clone()
        } else if let Some(topic) = &self.history_topic {
            topic.clone()
        } else if self.history_day_only {
            format!(
                "{} · {}",
                i18n::format_relative_day(self.history_day),
                i18n::format_weekday_day_month_year(self.history_day)
            )
        } else {
            i18n::t("history.all_notes").to_string()
        };
        ui.label(RichText::new(title).size(22.0).strong());
        ui.label(i18n::tf(
            "history.topic_span",
            &[
                ("count", &i18n::discussion_count(rows.len())),
                ("span", &date_span_label(&rows)),
            ],
        ));
        ui.add_space(10.0);
        if rows.is_empty() {
            ui.label(i18n::t("history.pick_another"));
            return;
        }
        self.paint_history_timeline(ui, &rows, true);
    }

    fn paint_history_timeline(
        &mut self,
        ui: &mut egui::Ui,
        rows: &[ArchivedRecording],
        show_dates: bool,
    ) {
        let mut last_day = None;
        for (index, rec) in rows.iter().enumerate() {
            let day = rec.started_at.date_naive();
            if show_dates && last_day != Some(day) {
                paint_history_rail_label(
                    ui,
                    &format!(
                        "{} · {}",
                        i18n::format_relative_day(day),
                        i18n::format_weekday_day_month_year(day)
                    ),
                );
                last_day = Some(day);
            }
            if index > 0 {
                let previous = &rows[index - 1];
                let gap = rec
                    .started_at
                    .signed_duration_since(previous.started_at)
                    .num_seconds()
                    - previous.duration_secs.round() as i64;
                paint_history_rail_gap(
                    ui,
                    &i18n::tf("history.later", &[("gap", &i18n::format_gap(gap.max(0)))]),
                );
            }
            let selected = self.selected_archive.as_deref() == Some(rec.id.as_str());
            if paint_history_rail_note(ui, rec, selected) {
                self.select_history_recording(rec.id.clone());
            }
        }
    }

    fn history_notes_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading(i18n::t("history.notes"));
        ui.label(i18n::t("history.notes_help"));
        ui.add_space(8.0);
        let Some(rec) = self.selected_archived().cloned() else {
            ui.label(i18n::t("history.select"));
            return;
        };
        ui.label(RichText::new(&rec.memo.title).size(20.0).strong());
        ui.label(format!(
            "{} · {} · {} · {}",
            i18n::format_relative_time(rec.started_at),
            i18n::format_weekday_day_month_year(rec.started_at.date_naive()),
            i18n::kind_label(rec.kind),
            format_duration(rec.duration_secs)
        ));
        if !rec.memo.topic.trim().is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(i18n::t("history.topic")).strong());
            ui.label(&rec.memo.topic);
        }
        if !rec.memo.people.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(i18n::t("history.people")).strong());
            ui.label(rec.memo.people.join(", "));
        }
        if !rec.memo.summary.trim().is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(i18n::t("history.summary")).strong());
            ui.label(&rec.memo.summary);
        }
        ui.add_space(8.0);
        ui.label(RichText::new(i18n::t("history.notes")).strong());
        if rec.memo.notes.trim().is_empty() {
            ui.label(RichText::new(i18n::t("history.no_notes")).weak());
        } else {
            ui.label(&rec.memo.notes);
        }
        let topic = recording_topic(&rec);
        let related: Vec<_> = self
            .catalog
            .iter()
            .filter(|item| item.id != rec.id && recording_topic(item).eq_ignore_ascii_case(&topic))
            .cloned()
            .collect();
        if !related.is_empty() {
            ui.add_space(12.0);
            ui.label(RichText::new(i18n::tf("history.same_topic", &[("topic", &topic)])).strong());
            for item in related {
                let label = format!(
                    "{}  {}\n{}",
                    i18n::format_relative_time(item.started_at),
                    item.memo.title,
                    note_preview(&item.memo.notes)
                );
                if ui.button(label).clicked() {
                    self.follow_history_topic(Some(topic.clone()));
                    self.select_history_recording(item.id.clone());
                }
            }
        }
    }

    fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new(i18n::t("timeline.heading")).strong());
        ui.label(i18n::t("timeline.help"));
        ui.add_space(6.0);

        let Some(archived) = self.current_memo_target() else {
            ui.label(i18n::t("timeline.need_import"));
            return;
        };
        if self.timeline.as_ref().map(|draft| draft.id.as_str()) != Some(archived.id.as_str()) {
            self.sync_timeline();
        }
        if self.timeline.is_none() {
            ui.label(i18n::t("timeline.unavailable"));
            return;
        }

        let duration = archived.duration_secs.max(0.01);
        let segments = self
            .transcript
            .as_ref()
            .filter(|draft| draft.id == archived.id)
            .map(|draft| draft.transcript.segments.clone())
            .unwrap_or_default();
        let selected_segment = self
            .transcript
            .as_ref()
            .filter(|draft| draft.id == archived.id)
            .and_then(|draft| draft.selected_segment);

        let mut play_clip = None;
        let mut stop = false;
        let mut mark_kind = None;
        let mut persist = false;
        let mut select_segment = None;
        let mut remove_id = None;
        let mut toggle_id = None;

        {
            let draft = self.timeline.as_mut().expect("timeline draft");
            let counts = draft.timeline.counts();
            ui.horizontal(|ui| {
                ui.label(i18n::tf(
                    "timeline.counts",
                    &[
                        ("counts", &i18n::timeline_counts_label(counts)),
                        ("status", i18n::memo_status_label(archived.memo.status)),
                        ("open", &counts.open.to_string()),
                    ],
                ));
            });
            ui.horizontal(|ui| {
                ui.selectable_value(&mut draft.filter, None, i18n::t("timeline.all"));
                ui.selectable_value(
                    &mut draft.filter,
                    Some(MarkerKind::Decision),
                    i18n::t("timeline.decisions"),
                );
                ui.selectable_value(
                    &mut draft.filter,
                    Some(MarkerKind::Exchange),
                    i18n::t("timeline.exchanges"),
                );
                ui.selectable_value(
                    &mut draft.filter,
                    Some(MarkerKind::Status),
                    i18n::t("timeline.status_filter"),
                );
            });

            if let Some(clicked) = paint_recording_timeline(
                ui,
                duration,
                &segments,
                &draft.timeline.markers,
                draft.cursor,
                draft.filter,
            ) {
                draft.cursor = clicked;
                if let Some(index) = segment_at_time(&segments, clicked) {
                    select_segment = Some(index);
                    play_clip = Some((segments[index].start, segments[index].end));
                } else {
                    play_clip = Some((clicked, (clicked + 6.0).min(duration)));
                }
            }
            ui.horizontal(|ui| {
                ui.label(i18n::tf(
                    "timeline.cursor",
                    &[("time", &format_timestamp(draft.cursor))],
                ));
                if ui.button(i18n::t("timeline.play_from_cursor")).clicked() {
                    play_clip = Some((draft.cursor, (draft.cursor + 8.0).min(duration)));
                }
                if ui.button(i18n::t("recording.stop")).clicked() {
                    stop = true;
                }
            });
            ui.add_space(6.0);
            ui.label(i18n::t("timeline.mark_help"));
            ui.horizontal(|ui| {
                ui.label(i18n::t("timeline.title"));
                ui.add(
                    egui::TextEdit::singleline(&mut draft.title)
                        .desired_width(220.0)
                        .hint_text(i18n::t("timeline.optional_title")),
                );
            });
            ui.add(
                egui::TextEdit::singleline(&mut draft.note)
                    .desired_width(f32::INFINITY)
                    .hint_text(i18n::t("timeline.optional_note")),
            );
            ui.horizontal(|ui| {
                if ui.button(i18n::t("timeline.mark_decision")).clicked() {
                    mark_kind = Some(MarkerKind::Decision);
                }
                if ui.button(i18n::t("timeline.mark_exchange")).clicked() {
                    mark_kind = Some(MarkerKind::Exchange);
                }
                if ui.button(i18n::t("timeline.mark_status")).clicked() {
                    mark_kind = Some(MarkerKind::Status);
                }
            });

            if !segments.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new(i18n::t("timeline.exchanges")).weak());
                ui.label(if segments.len() == 1 {
                    i18n::t("timeline.turns_one").to_string()
                } else {
                    i18n::tf("timeline.turns_many", &[("n", &segments.len().to_string())])
                });
                if let Some(index) =
                    selected_segment.and_then(|value| segments.get(value).map(|_| value))
                {
                    let segment = &segments[index];
                    ui.horizontal(|ui| {
                        if ui.small_button(i18n::t("timeline.previous")).clicked() && index > 0 {
                            select_segment = Some(index - 1);
                            draft.cursor = segments[index - 1].start;
                        }
                        ui.label(format!(
                            "{}  {} – {}",
                            segment.speaker,
                            format_timestamp(segment.start),
                            format_timestamp(segment.end)
                        ));
                        if ui.small_button(i18n::t("timeline.play_exchange")).clicked() {
                            select_segment = Some(index);
                            draft.cursor = segment.start;
                            play_clip = Some((segment.start, segment.end));
                        }
                        if ui.small_button(i18n::t("timeline.next")).clicked()
                            && index + 1 < segments.len()
                        {
                            select_segment = Some(index + 1);
                            draft.cursor = segments[index + 1].start;
                        }
                    });
                }
            } else {
                ui.add_space(6.0);
                ui.label(i18n::t("timeline.need_transcript"));
            }

            ui.add_space(8.0);
            ui.label(RichText::new(i18n::t("timeline.marks")).weak());
            let visible: Vec<TimelineMarker> = draft
                .timeline
                .markers
                .iter()
                .filter(|marker| draft.filter.map(|kind| marker.kind == kind).unwrap_or(true))
                .cloned()
                .collect();
            if visible.is_empty() {
                ui.label(i18n::t("timeline.empty_marks"));
            }
            for marker in visible {
                let selected = draft.selected_marker.as_deref() == Some(marker.id.as_str());
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(
                                selected,
                                format!(
                                    "{}  {}  {}  {}",
                                    format_timestamp(marker.at),
                                    i18n::marker_kind_label(marker.kind),
                                    i18n::marker_state_label(marker.state),
                                    marker.title
                                ),
                            )
                            .clicked()
                        {
                            draft.selected_marker = Some(marker.id.clone());
                            draft.cursor = marker.at;
                        }
                        if ui.small_button(i18n::t("timeline.play")).clicked() {
                            draft.selected_marker = Some(marker.id.clone());
                            draft.cursor = marker.at;
                            play_clip = Some((marker.at, marker.span_end().min(duration)));
                        }
                        if ui
                            .small_button(if marker.state == MarkerState::Open {
                                i18n::t("timeline.done")
                            } else {
                                i18n::t("timeline.reopen")
                            })
                            .clicked()
                        {
                            toggle_id = Some(marker.id.clone());
                        }
                        if ui.small_button(i18n::t("timeline.delete")).clicked() {
                            remove_id = Some(marker.id.clone());
                        }
                    });
                    if selected {
                        if let Some(current) = draft.timeline.marker_mut(&marker.id) {
                            ui.horizontal(|ui| {
                                ui.label(i18n::t("timeline.title"));
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut current.title)
                                            .desired_width(f32::INFINITY)
                                            .id_salt(("mark-title", marker.id.as_str())),
                                    )
                                    .lost_focus()
                                {
                                    persist = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label(i18n::t("timeline.note"));
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut current.note)
                                            .desired_width(f32::INFINITY)
                                            .id_salt(("mark-note", marker.id.as_str())),
                                    )
                                    .lost_focus()
                                {
                                    persist = true;
                                }
                            });
                            if let Some(speaker) = &marker.speaker {
                                ui.label(
                                    RichText::new(i18n::tf(
                                        "timeline.speaker",
                                        &[("speaker", speaker)],
                                    ))
                                    .weak(),
                                );
                            }
                        }
                    }
                });
                ui.add_space(4.0);
            }
        }

        if let Some(index) = select_segment {
            if let Some(transcript) = self.transcript.as_mut() {
                transcript.selected_segment = Some(index);
            }
        }
        if let Some(id) = toggle_id {
            if let Some(draft) = self.timeline.as_mut() {
                if let Some(marker) = draft.timeline.marker_mut(&id) {
                    marker.state = marker.state.toggle();
                    persist = true;
                }
            }
        }
        if let Some(id) = remove_id {
            if let Some(draft) = self.timeline.as_mut() {
                draft.timeline.remove_marker(&id);
                if draft.selected_marker.as_deref() == Some(id.as_str()) {
                    draft.selected_marker = None;
                }
                persist = true;
            }
        }
        if persist {
            self.persist_timeline();
            self.status = i18n::t("timeline.saved").into();
        }
        if let Some(kind) = mark_kind {
            self.mark_timeline(kind);
        }
        if let Some((start, end)) = play_clip {
            self.play_clip(start, end);
        }
        if stop {
            self.stop_playback();
        }
    }

    fn memo_panel(&mut self, ui: &mut egui::Ui) {
        if self.tab == SourceTab::Timeline {
            self.history_notes_panel(ui);
            return;
        }
        ui.heading(i18n::t("memo.heading"));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.memo_pane, MemoPaneTab::Memo, i18n::t("tab.memo"));
            ui.selectable_value(
                &mut self.memo_pane,
                MemoPaneTab::Synthesis,
                i18n::t("tab.synthesis"),
            );
        });
        ui.add_space(8.0);

        let archived = self.current_memo_target().is_some();
        let mut save_memo = false;
        let mut synthesize = false;
        ui.add_enabled_ui(archived, |ui| match self.memo_pane {
            MemoPaneTab::Memo => {
                ui.label(i18n::t("memo.help"));
                ui.add_space(8.0);
                ui.label(i18n::t("memo.title"));
                ui.text_edit_singleline(&mut self.draft.title);
                ui.horizontal(|ui| {
                    ui.label(i18n::t("memo.status"));
                    egui::ComboBox::from_id_salt("status")
                        .selected_text(i18n::memo_status_label(self.draft.status))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.draft.status,
                                MemoStatus::Inbox,
                                i18n::t("status.inbox"),
                            );
                            ui.selectable_value(
                                &mut self.draft.status,
                                MemoStatus::Reviewed,
                                i18n::t("status.reviewed"),
                            );
                            ui.selectable_value(
                                &mut self.draft.status,
                                MemoStatus::Archived,
                                i18n::t("status.archived"),
                            );
                        });
                });
                ui.label(i18n::t("memo.people"));
                ui.text_edit_singleline(&mut self.draft.people);
                ui.label(i18n::t("memo.tags"));
                ui.text_edit_singleline(&mut self.draft.tags);
                ui.label(i18n::t("memo.notes"));
                ui.add(
                    egui::TextEdit::multiline(&mut self.draft.notes)
                        .desired_rows(10)
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);
                if ui.button(i18n::t("memo.save")).clicked() {
                    save_memo = true;
                }
            }
            MemoPaneTab::Synthesis => {
                ui.label(i18n::t("memo.synthesis_help"));
                ui.add_space(8.0);
                ui.label(i18n::t("memo.summary"));
                ui.add(
                    egui::TextEdit::multiline(&mut self.draft.summary)
                        .desired_rows(6)
                        .desired_width(f32::INFINITY),
                );
                ui.label(i18n::t("memo.topic"));
                ui.text_edit_singleline(&mut self.draft.topic);
                ui.label(i18n::t("memo.project"));
                ui.text_edit_singleline(&mut self.draft.project);
                ui.label(i18n::t("memo.tags"));
                ui.text_edit_singleline(&mut self.draft.tags);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(i18n::t("memo.save_synthesis")).clicked() {
                        save_memo = true;
                    }
                    if ui
                        .add_enabled(!self.busy, egui::Button::new(i18n::t("memo.synthesize")))
                        .on_hover_text(i18n::t("memo.synthesize_hover"))
                        .clicked()
                    {
                        synthesize = true;
                    }
                });
            }
        });
        if save_memo {
            self.save_memo();
        }
        if synthesize {
            self.synthesize_selected();
        }
        if !archived {
            ui.add_space(8.0);
            ui.colored_label(Color32::from_rgb(220, 180, 80), i18n::t("memo.need_import"));
        }
    }
}

fn initial_history_project() -> Option<String> {
    std::env::var("PLAUD_HISTORY_PROJECT")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn initial_history_topic() -> Option<String> {
    std::env::var("PLAUD_HISTORY_TOPIC")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn recording_project(recording: &ArchivedRecording) -> String {
    if recording.memo.project.trim().is_empty() {
        i18n::t("history.untitled_project").into()
    } else {
        recording.memo.project.trim().to_string()
    }
}

fn recording_topic(recording: &ArchivedRecording) -> String {
    if !recording.memo.topic.trim().is_empty() {
        recording.memo.topic.trim().to_string()
    } else if let Some(tag) = recording
        .memo
        .tags
        .iter()
        .find(|tag| !tag.trim().is_empty())
    {
        tag.trim().to_string()
    } else {
        i18n::t("history.untitled_topic").into()
    }
}

fn note_preview(notes: &str) -> String {
    let trimmed = notes.trim();
    if trimmed.is_empty() {
        i18n::t("history.no_notes").into()
    } else if trimmed.chars().count() > 88 {
        format!("{}…", trimmed.chars().take(88).collect::<String>())
    } else {
        trimmed.to_string()
    }
}

fn count_history_labels(
    catalog: &[ArchivedRecording],
    label_of: fn(&ArchivedRecording) -> String,
) -> Vec<(String, usize)> {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for recording in catalog {
        *counts.entry(label_of(recording)).or_default() += 1;
    }
    let mut items: Vec<_> = counts.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    items
}

fn history_scope_label(app: &PlaudApp, count: usize) -> String {
    if let Some(project) = &app.history_project {
        i18n::tf(
            "history.project_line",
            &[
                ("topic", project),
                ("count", &i18n::discussion_count(count)),
            ],
        )
    } else if let Some(topic) = &app.history_topic {
        i18n::tf(
            "history.topic_line",
            &[("topic", topic), ("count", &i18n::discussion_count(count))],
        )
    } else if app.history_day_only {
        format!(
            "{} · {} · {}",
            i18n::format_relative_day(app.history_day),
            i18n::format_weekday_day_month(app.history_day),
            i18n::discussion_count(count)
        )
    } else {
        format!(
            "{} · {}",
            i18n::t("history.all_notes"),
            i18n::discussion_count(count)
        )
    }
}

fn paint_history_rail_label(ui: &mut egui::Ui, label: &str) {
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(28.0, 22.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let x = rect.center().x;
        painter.line_segment(
            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
            egui::Stroke::new(2.0, Color32::from_rgb(90, 160, 220)),
        );
        ui.label(RichText::new(label).strong());
    });
}

fn paint_history_rail_gap(ui: &mut egui::Ui, label: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(28.0, 22.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let x = rect.center().x;
        painter.line_segment(
            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
            egui::Stroke::new(2.0, Color32::from_rgb(90, 160, 220)),
        );
        ui.label(RichText::new(label).weak());
    });
}

fn paint_history_rail_note(ui: &mut egui::Ui, rec: &ArchivedRecording, selected: bool) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        let height = 96.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(28.0, height), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let x = rect.center().x;
        painter.line_segment(
            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
            egui::Stroke::new(2.0, Color32::from_rgb(90, 160, 220)),
        );
        painter.circle_filled(
            egui::pos2(x, rect.top() + 16.0),
            if selected { 7.0 } else { 5.0 },
            if selected {
                Color32::from_rgb(90, 160, 220)
            } else {
                Color32::from_rgb(170, 186, 206)
            },
        );
        let project = recording_project(rec);
        let topic = recording_topic(rec);
        let response = ui.add_sized(
            Vec2::new(ui.available_width(), height),
            egui::Button::selectable(
                selected,
                format!(
                    "{}   {}   {}\n{}\n{} · {}\n{}",
                    i18n::format_relative_time(rec.started_at),
                    i18n::kind_label(rec.kind),
                    format_duration(rec.duration_secs),
                    rec.memo.title,
                    project,
                    topic,
                    note_preview(&rec.memo.notes)
                ),
            ),
        );
        clicked = response.clicked();
    });
    clicked
}

fn date_span_label(rows: &[ArchivedRecording]) -> String {
    match (rows.first(), rows.last()) {
        (Some(first), Some(last))
            if first.started_at.date_naive() != last.started_at.date_naive() =>
        {
            format!(
                "{} – {}",
                i18n::format_relative_day(first.started_at.date_naive()),
                i18n::format_relative_day(last.started_at.date_naive())
            )
        }
        (Some(first), _) => i18n::format_relative_day(first.started_at.date_naive()),
        _ => i18n::t("history.no_dates").into(),
    }
}

fn initial_history_day() -> NaiveDate {
    std::env::var("PLAUD_HISTORY_DAY")
        .ok()
        .and_then(|value| NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d").ok())
        .unwrap_or_else(|| Utc::now().date_naive())
}

fn initial_source_tab() -> SourceTab {
    match std::env::var("PLAUD_GUI_TAB")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "archive" => SourceTab::Archive,
        "timeline" | "history" => SourceTab::Timeline,
        _ => SourceTab::Device,
    }
}

fn month_start(day: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(day.year(), day.month(), 1).unwrap_or(day)
}

fn prev_month(day: NaiveDate) -> NaiveDate {
    if day.month() == 1 {
        NaiveDate::from_ymd_opt(day.year() - 1, 12, 1).unwrap_or(day)
    } else {
        NaiveDate::from_ymd_opt(day.year(), day.month() - 1, 1).unwrap_or(day)
    }
}

fn next_month(day: NaiveDate) -> NaiveDate {
    if day.month() == 12 {
        NaiveDate::from_ymd_opt(day.year() + 1, 1, 1).unwrap_or(day)
    } else {
        NaiveDate::from_ymd_opt(day.year(), day.month() + 1, 1).unwrap_or(day)
    }
}

fn perspective_tab(ui: &mut egui::Ui, current: &mut SourceTab, value: SourceTab, label: &str) {
    let selected = *current == value;
    let text = RichText::new(label).size(16.0).strong();
    if ui
        .add_sized(
            Vec2::new(168.0, 34.0),
            egui::Button::selectable(selected, text),
        )
        .clicked()
    {
        *current = value;
    }
}

fn pane_scroll(ui: &mut egui::Ui, id: &'static str, add_contents: impl FnOnce(&mut egui::Ui)) {
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show(ui, add_contents);
}

fn compact_clock(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

fn clip_title(text: &str, speaker: &str) -> String {
    let trimmed = text.trim();
    let snippet = if trimmed.chars().count() > 72 {
        format!("{}…", trimmed.chars().take(72).collect::<String>())
    } else if trimmed.is_empty() {
        i18n::t("timeline.untitled").into()
    } else {
        trimmed.to_string()
    };
    if speaker.trim().is_empty() {
        snippet
    } else {
        format!("{speaker}: {snippet}")
    }
}

fn segment_at_time(segments: &[plaud_decode::TranscriptSegment], time: f64) -> Option<usize> {
    segments
        .iter()
        .position(|segment| time + f64::EPSILON >= segment.start && time <= segment.end + 0.05)
}

fn speaker_color(name: &str) -> Color32 {
    const PALETTE: [Color32; 6] = [
        Color32::from_rgb(90, 160, 220),
        Color32::from_rgb(120, 190, 120),
        Color32::from_rgb(220, 170, 90),
        Color32::from_rgb(190, 130, 210),
        Color32::from_rgb(90, 190, 190),
        Color32::from_rgb(220, 120, 120),
    ];
    let hash = name.bytes().fold(0u32, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    PALETTE[(hash as usize) % PALETTE.len()]
}

fn marker_color(kind: MarkerKind) -> Color32 {
    match kind {
        MarkerKind::Decision => Color32::from_rgb(230, 180, 70),
        MarkerKind::Exchange => Color32::from_rgb(90, 170, 230),
        MarkerKind::Status => Color32::from_rgb(120, 200, 140),
    }
}

fn paint_recording_timeline(
    ui: &mut egui::Ui,
    duration: f64,
    segments: &[plaud_decode::TranscriptSegment],
    markers: &[TimelineMarker],
    cursor: f64,
    filter: Option<MarkerKind>,
) -> Option<f64> {
    let width = ui.available_width().max(120.0);
    let height = 78.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, Color32::from_rgb(28, 32, 40));
    let track = rect.shrink2(Vec2::new(8.0, 10.0));
    let exchanges = egui::Rect::from_min_max(
        egui::pos2(track.left(), track.top() + 16.0),
        egui::pos2(track.right(), track.top() + 40.0),
    );
    painter.rect_filled(exchanges, 3.0, Color32::from_rgb(42, 48, 58));

    let x_at = |time: f64| {
        let t = (time / duration).clamp(0.0, 1.0) as f32;
        track.left() + t * track.width()
    };

    for segment in segments {
        let left = x_at(segment.start);
        let right = x_at(segment.end).max(left + 2.0);
        let color = speaker_color(&segment.speaker);
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(left, exchanges.top() + 2.0),
                egui::pos2(right.min(exchanges.right()), exchanges.bottom() - 2.0),
            ),
            2.0,
            color,
        );
    }

    for marker in markers {
        if filter.map(|kind| marker.kind != kind).unwrap_or(false) {
            continue;
        }
        let x = x_at(marker.at);
        let color = marker_color(marker.kind);
        painter.line_segment(
            [egui::pos2(x, track.top()), egui::pos2(x, track.bottom())],
            egui::Stroke::new(1.5, color),
        );
        painter.circle_filled(egui::pos2(x, track.top() + 6.0), 4.0, color);
    }

    let cursor_x = x_at(cursor);
    painter.line_segment(
        [
            egui::pos2(cursor_x, rect.top() + 4.0),
            egui::pos2(cursor_x, rect.bottom() - 4.0),
        ],
        egui::Stroke::new(1.0, Color32::from_rgb(240, 240, 240)),
    );

    let tick_count = ((track.width() / 96.0) as usize).clamp(2, 5);
    for index in 0..=tick_count {
        let time = duration * (index as f64) / (tick_count as f64);
        let x = x_at(time);
        let align = if index == 0 {
            egui::Align2::LEFT_BOTTOM
        } else if index == tick_count {
            egui::Align2::RIGHT_BOTTOM
        } else {
            egui::Align2::CENTER_BOTTOM
        };
        painter.text(
            egui::pos2(x, rect.bottom() - 4.0),
            align,
            compact_clock(time),
            egui::FontId::proportional(10.0),
            Color32::from_rgb(170, 176, 186),
        );
    }

    if response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let ratio = ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0);
            return Some(duration * f64::from(ratio));
        }
    }
    None
}

fn device_recording_title(recording: &DeviceRecording) -> String {
    format!(
        "{} {}",
        i18n::kind_title(recording.kind),
        i18n::format_relative_time(recording.started_at)
    )
}

fn language_choice_label(language: Language) -> String {
    match language {
        Language::System => i18n::tf(
            "prefs.language.system_resolved",
            &[(
                "name",
                i18n::language_name(Language::from_locale(Language::System.resolve())),
            )],
        ),
        other => i18n::language_name(other).to_string(),
    }
}

fn provider_label(provider: ResumeProvider) -> &'static str {
    match provider {
        ResumeProvider::Ollama => i18n::t("prefs.provider.ollama"),
        ResumeProvider::Openai => i18n::t("prefs.provider.openai"),
        ResumeProvider::Cursor => i18n::t("prefs.provider.cursor"),
    }
}

fn clear_report_status(report: &DeviceClearReport) -> String {
    let mut parts = vec![i18n::tf(
        "status.cleared",
        &[("removed", &report.removed.len().to_string())],
    )];
    if !report.kept_unarchived.is_empty() {
        parts.push(i18n::tf(
            "status.cleared_kept",
            &[("kept", &report.kept_unarchived.len().to_string())],
        ));
    }
    if !report.failed.is_empty() {
        parts.push(i18n::tf(
            "status.cleared_failed",
            &[("failed", &report.failed.len().to_string())],
        ));
    }
    parts.join(" · ")
}

fn kind_chip(ui: &mut egui::Ui, kind: RecordingKind) {
    let color = match kind {
        RecordingKind::Note => Color32::from_rgb(90, 160, 220),
        RecordingKind::Call => Color32::from_rgb(120, 190, 120),
    };
    ui.label(RichText::new(i18n::kind_chip(kind)).color(color).strong());
}

fn status_chip(ui: &mut egui::Ui, text: &str, done: bool) {
    let color = if done {
        Color32::from_rgb(120, 190, 120)
    } else {
        Color32::from_rgb(220, 180, 80)
    };
    ui.label(RichText::new(text).color(color).strong());
}

fn process_step(ui: &mut egui::Ui, done: bool, label: &str, detail: &str) {
    ui.horizontal(|ui| {
        status_chip(
            ui,
            if done {
                i18n::t("step.done")
            } else {
                i18n::t("step.waiting")
            },
            done,
        );
        ui.label(RichText::new(label).strong());
        ui.label(RichText::new(detail).weak());
    });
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
        if ui.button(i18n::t("prefs.browse")).clicked() {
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
    let mut dialog = rfd::FileDialog::new().set_title(i18n::t("prefs.choose_folder"));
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
