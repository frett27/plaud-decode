use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use anyhow::Result;
use eframe::egui::{self, Color32, RichText, ScrollArea, Vec2};
use plaud_decode::archive::{format_duration, split_csv};
use plaud_decode::device::{discover_first, list_recordings, open_device};
use plaud_decode::{
    Archive, ArchivedRecording, DeviceInfo, DeviceRecording, Memo, MemoStatus, RecordingKind,
};

pub fn run(archive_root: PathBuf, device_path: Option<PathBuf>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([960.0, 640.0])
            .with_title("Plaud Archive"),
        ..Default::default()
    };
    eframe::run_native(
        "Plaud Archive",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(PlaudApp::new(archive_root, device_path)))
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
    Status(String),
}

struct PlaudApp {
    archive: Archive,
    device_path: Option<PathBuf>,
    device: Option<DeviceInfo>,
    device_recordings: Vec<DeviceRecording>,
    catalog: Vec<ArchivedRecording>,
    tab: SourceTab,
    query: String,
    selected_device: Option<String>,
    selected_archive: Option<String>,
    draft: MemoDraft,
    status: String,
    busy: bool,
    worker_tx: Sender<WorkerMsg>,
    worker_rx: Receiver<WorkerMsg>,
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
    fn new(archive_root: PathBuf, device_path: Option<PathBuf>) -> Self {
        let (worker_tx, worker_rx) = mpsc::channel();
        let archive = Archive::open(&archive_root).unwrap_or_else(|_| Archive {
            root: archive_root.clone(),
        });
        let mut app = Self {
            archive,
            device_path,
            device: None,
            device_recordings: Vec::new(),
            catalog: Vec::new(),
            tab: SourceTab::Device,
            query: String::new(),
            selected_device: None,
            selected_archive: None,
            draft: MemoDraft::default(),
            status: "Ready".into(),
            busy: false,
            worker_tx,
            worker_rx,
        };
        app.refresh();
        app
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
                        info.serial,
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
                    "No Plaud USB volume found · archive {}",
                    self.archive.root.display()
                );
            }
        }
        self.sync_draft();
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
            self.status = "Connect the Plaud Note over USB first".into();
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
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let archive = match Archive::open(&archive_root) {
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

    fn play_selected(&mut self) {
        let Some(archived) = self.current_memo_target() else {
            self.status = "Import the recording before playback".into();
            return;
        };
        let path = self.archive.audio_path(&archived);
        if path.exists() {
            let _ = std::process::Command::new("xdg-open").arg(path).spawn();
        } else {
            self.status = format!("missing audio file {}", path.display());
        }
    }
}

impl eframe::App for PlaudApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_worker();
        if self.busy {
            ui.ctx().request_repaint();
        }

        egui::Panel::top("top").show(ui, |ui| {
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
                    if ui.button("Refresh").clicked() {
                        self.refresh();
                    }
                });
            });
            ui.add_space(4.0);
        });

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
                self.memo_panel(ui);
            });

        egui::CentralPanel::default().show(ui, |ui| {
            self.detail_panel(ui);
        });
    }
}

impl PlaudApp {
    fn device_list(&mut self, ui: &mut egui::Ui) {
        let query = self.query.to_ascii_lowercase();
        ScrollArea::vertical().show(ui, |ui| {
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
                }
            }
        });
    }

    fn archive_list(&mut self, ui: &mut egui::Ui) {
        let query = self.query.clone();
        ScrollArea::vertical().show(ui, |ui| {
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
                ui.horizontal(|ui| {
                    let already = self.archived_by_id(&rec.id).is_some();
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
                });
                already_archived_note(self, &rec.id, ui);
                ui.add_space(16.0);
                ui.label(
                    "USB ASR files on this Plaud Note are concatenated 80-byte Opus frames \
                     (16 kHz mono, 20 ms). Import wraps them as Ogg Opus and stores a personal memo.",
                );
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
            if ui.button("Play audio").clicked() {
                self.play_selected();
            }
            if !rec.memo.summary.is_empty() {
                ui.add_space(12.0);
                ui.label(RichText::new("Summary").strong());
                ui.label(&rec.memo.summary);
            }
            if !rec.memo.notes.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new("Notes").strong());
                ui.label(&rec.memo.notes);
            }
        } else {
            ui.label("Select a recording from the device or the archive.");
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
