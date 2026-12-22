use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use plaud_decode::archive::{format_duration, split_csv};
use plaud_decode::asr::decode_asr_file;
use plaud_decode::device::{discover_devices, discover_first, list_recordings, open_device};
use plaud_decode::ogg::write_ogg_opus;
use plaud_decode::resume::{connect_local_cursor_account, cursor_account_status};
use plaud_decode::speech::{
    format_timestamp, load_archived_transcript, setup_speech, transcribe_archived,
    TranscribeOptions,
};
use plaud_decode::timeline::{
    load_archived_timeline, save_timeline, MarkerKind, MarkerState, TimelineMarker,
};
use plaud_decode::{Archive, Language, Memo, Preferences, ResumeProvider};

#[derive(Debug, Parser)]
#[command(
    name = "plaud",
    about = "Decode a USB Plaud Note and archive recordings as structured memos",
    after_help = "Official Plaud Note product pages: https://www.plaud.ai/products/plaud-note-ai-voice-recorder\nUSB access notes: https://support.plaud.ai/hc/en-us/articles/8127779432079-Why-can-t-I-see-my-recordings-after-I-plug-the-device-into-my-PC",
    version
)]
pub struct Cli {
    /// Archive directory (default: saved preference or ~/Documents/PlaudArchive)
    #[arg(long, global = true)]
    pub archive: Option<PathBuf>,

    /// Local data directory for speech tools (default: saved preference or XDG data dir)
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,

    /// Transcriptions directory (default: saved preference, or next to each recording)
    #[arg(long, global = true)]
    pub transcripts: Option<PathBuf>,

    /// Plaud mount point (default: auto-detect)
    #[arg(long, global = true)]
    pub device: Option<PathBuf>,

    /// Run the embedded GUI debug MCP server on stdin/stdout
    #[arg(long, global = true)]
    pub mcp: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open the egui desktop interface
    Gui,
    /// Detect the connected Plaud Note
    Scan,
    /// List recordings currently on the device
    List,
    /// Convert one ASR file to Ogg Opus
    Decode {
        input: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Copy, decode, and catalog recordings from the device
    Import {
        /// Import a single recording id (unix timestamp filename)
        #[arg(long)]
        id: Option<String>,
    },
    /// Delete archived recordings from the Plaud Note so it can record again
    Clear {
        /// Clear a single archived recording id
        #[arg(long)]
        id: Option<String>,
        /// Confirm deletion of the device files
        #[arg(long)]
        yes: bool,
    },
    /// Show the personal archive catalog
    Catalog {
        #[arg(long)]
        query: Option<String>,
    },
    /// Update the memo fields of an archived recording
    Memo {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        topic: Option<String>,
        #[arg(long)]
        tags: Option<String>,
        #[arg(long)]
        people: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        summary: Option<String>,
        #[arg(long)]
        notes: Option<String>,
        #[arg(long)]
        status: Option<String>,
    },
    /// Prepare local Whisper models for in-process transcription
    Speech {
        #[command(subcommand)]
        action: SpeechCommand,
    },
    /// Transcribe archived recordings and write a resume
    Transcribe {
        /// Archived recording id
        id: Option<String>,
        /// Transcribe every recording in the archive
        #[arg(long)]
        all: bool,
        /// Whisper model name (tiny, base, small, medium, large-v3)
        #[arg(long, default_value = "large-v3-turbo")]
        model: String,
        /// Force a new transcription even if transcript.json already exists
        #[arg(long)]
        force: bool,
        /// Skip speaker clustering
        #[arg(long)]
        no_diarize: bool,
        /// Skip the resume
        #[arg(long)]
        no_summary: bool,
        /// Spoken language hint, for example en or fr
        #[arg(long)]
        language: Option<String>,
    },
    /// Show timed transcript sentences for an archived recording
    Transcript {
        /// Archived recording id
        id: String,
    },
    /// Show or mark the recording timeline
    Timeline {
        /// Archived recording id
        id: String,
        /// Add a mark: decision, exchange, or status
        #[arg(long)]
        add: Option<String>,
        /// Time in seconds from the start of the recording
        #[arg(long)]
        at: Option<f64>,
        /// Optional end time in seconds
        #[arg(long)]
        end: Option<f64>,
        /// Mark title
        #[arg(long)]
        title: Option<String>,
        /// Mark note
        #[arg(long)]
        note: Option<String>,
        /// Mark state: open or done
        #[arg(long)]
        state: Option<String>,
    },
    /// Show or update folders for local data, archives, and transcriptions
    Prefs {
        #[command(subcommand)]
        action: Option<PrefsCommand>,
    },
    /// Rebuild the archive SQLite FTS5 / TF-IDF index
    Index,
    /// Search the archive with FTS5 and TF-IDF
    Search {
        query: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum PrefsCommand {
    /// Print the folders and resume endpoint currently in use
    Show,
    /// Save preferred folders and resume API settings
    Set {
        /// Local data directory for speech tools
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Archive directory
        #[arg(long)]
        archive: Option<PathBuf>,
        /// Directory for transcript.json and transcript.md
        #[arg(long)]
        transcripts: Option<PathBuf>,
        /// Store transcripts next to each archived recording
        #[arg(long)]
        transcripts_with_archive: bool,
        /// AI provider: ollama, openai, or cursor
        #[arg(long)]
        resume_provider: Option<String>,
        /// AI API base URL, or `local` for the Cursor CLI
        #[arg(long)]
        resume_url: Option<String>,
        /// AI model name
        #[arg(long)]
        resume_model: Option<String>,
        /// AI API key. Prefer PLAUD_RESUME_API_KEY for secrets.
        #[arg(long)]
        resume_api_key: Option<String>,
        /// Sampling temperature for summary and synthesis
        #[arg(long)]
        resume_temperature: Option<f32>,
        /// Maximum tokens for summary and synthesis
        #[arg(long)]
        resume_max_tokens: Option<u32>,
        /// AI request timeout in seconds
        #[arg(long)]
        resume_timeout: Option<u64>,
        /// Path to the Cursor `agent` CLI
        #[arg(long)]
        cursor_cli: Option<String>,
        /// Connect the AI API to the Cursor account signed in on this computer
        #[arg(long)]
        connect_cursor: bool,
        /// Clear a saved resume API key
        #[arg(long)]
        clear_resume_api_key: bool,
        /// Interface language: system, en, or fr
        #[arg(long)]
        language: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum SpeechCommand {
    /// Prepare local Whisper models and check transcription tools
    Setup,
}

pub fn run(cli: Cli) -> Result<()> {
    Preferences::set_runtime_overrides(
        cli.data_dir.clone(),
        cli.archive.clone(),
        cli.transcripts.clone().map(Some),
    );
    Preferences::effective().apply_language();
    if cli.mcp {
        return plaud_decode::mcp::run_stdio();
    }
    match cli.command.unwrap_or(Command::Gui) {
        Command::Gui => run_gui(cli.device),
        Command::Scan => cmd_scan(cli.device),
        Command::List => cmd_list(cli.device),
        Command::Decode { input, output } => cmd_decode(input, output),
        Command::Import { id } => cmd_import(cli.device, id),
        Command::Clear { id, yes } => cmd_clear(cli.device, id, yes),
        Command::Catalog { query } => cmd_catalog(query),
        Command::Memo {
            id,
            title,
            topic,
            tags,
            people,
            project,
            summary,
            notes,
            status,
        } => cmd_memo(
            id,
            MemoPatch {
                title,
                topic,
                tags,
                people,
                project,
                summary,
                notes,
                status,
            },
        ),
        Command::Speech {
            action: SpeechCommand::Setup,
        } => cmd_speech_setup(),
        Command::Transcribe {
            id,
            all,
            model,
            force,
            no_diarize,
            no_summary,
            language,
        } => cmd_transcribe(
            id,
            all,
            TranscribeOptions {
                model,
                language,
                diarize: !no_diarize,
                summarize: !no_summary,
                force,
            },
        ),
        Command::Transcript { id } => cmd_transcript(id),
        Command::Timeline {
            id,
            add,
            at,
            end,
            title,
            note,
            state,
        } => cmd_timeline(id, add, at, end, title, note, state),
        Command::Prefs { action } => cmd_prefs(action.unwrap_or(PrefsCommand::Show)),
        Command::Index => cmd_index(),
        Command::Search { query, limit } => cmd_search(query, limit),
    }
}

fn cmd_speech_setup() -> Result<()> {
    let home = setup_speech()?;
    println!("speech tools ready in {}", home.display());
    Ok(())
}

fn cmd_transcribe(id: Option<String>, all: bool, options: TranscribeOptions) -> Result<()> {
    let archive = open_archive()?;
    let catalog = archive.load_catalog()?;
    let ids: Vec<String> = if all {
        catalog.recordings.iter().map(|r| r.id.clone()).collect()
    } else if let Some(id) = id {
        vec![id]
    } else {
        anyhow::bail!("pass a recording id or --all");
    };
    if ids.is_empty() {
        anyhow::bail!("archive is empty");
    }
    for id in ids {
        let (archived, transcript) = transcribe_archived(&archive, &id, &options)?;
        println!(
            "transcribed {}  {}  speakers: {}",
            archived.id,
            archived.memo.title,
            transcript.speakers.join(", ")
        );
        if let Some(summary) = transcript.summary {
            println!("{summary}");
        }
        println!(
            "wrote {}",
            archive.transcript_markdown_path(&archived).display()
        );
    }
    Ok(())
}

fn cmd_timeline(
    id: String,
    add: Option<String>,
    at: Option<f64>,
    end: Option<f64>,
    title: Option<String>,
    note: Option<String>,
    state: Option<String>,
) -> Result<()> {
    let archive = open_archive()?;
    let catalog = archive.load_catalog()?;
    let archived = archive.find(&catalog, &id)?.clone();
    let mut timeline = load_archived_timeline(&archive, &archived)?;
    if let Some(kind) = add {
        let kind = MarkerKind::parse(&kind)?;
        let at = at.unwrap_or(0.0);
        let title = title.unwrap_or_else(|| kind.as_str().to_string());
        timeline.add_marker(TimelineMarker {
            id: String::new(),
            at,
            end,
            kind,
            title,
            note: note.unwrap_or_default(),
            state: state
                .as_deref()
                .map(MarkerState::parse)
                .unwrap_or(MarkerState::Open),
            speaker: None,
        });
        let (_, saved) = save_timeline(&archive, &id, timeline)?;
        timeline = saved;
        println!(
            "saved {} mark(s) for {}",
            timeline.markers.len(),
            archived.id
        );
    }
    println!(
        "{}  {}  {}  {}",
        archived.id,
        archived.memo.title,
        archived.memo.status,
        timeline.counts().label()
    );
    if timeline.markers.is_empty() {
        println!("no timeline marks");
        return Ok(());
    }
    for marker in &timeline.markers {
        println!(
            "{:<4} {:<10} {:<8} {:<8} {}",
            marker.id,
            format_timestamp(marker.at),
            marker.kind,
            marker.state,
            marker.title
        );
        if !marker.note.trim().is_empty() {
            println!("             {}", marker.note.trim());
        }
    }
    Ok(())
}

fn cmd_transcript(id: String) -> Result<()> {
    let archive = open_archive()?;
    let catalog = archive.load_catalog()?;
    let archived = archive.find(&catalog, &id)?;
    let Some(transcript) = load_archived_transcript(&archive, archived)? else {
        anyhow::bail!("no transcript.json for {id}; run `plaud transcribe {id}` first");
    };
    println!(
        "{}  {}  language {}  {} sentences  {} words",
        archived.id,
        archived.memo.title,
        transcript.language,
        transcript.segments.len(),
        transcript.words.len()
    );
    for (index, segment) in transcript.segments.iter().enumerate() {
        println!(
            "{:>3}  {} – {}  {}: {}",
            index + 1,
            format_timestamp(segment.start),
            format_timestamp(segment.end),
            segment.speaker,
            segment.text.trim()
        );
    }
    Ok(())
}

fn open_archive() -> Result<Archive> {
    let prefs = Preferences::effective();
    Ok(Archive::open_configured(
        prefs.archive_dir,
        prefs.transcripts_dir,
    )?)
}

fn cmd_prefs(action: PrefsCommand) -> Result<()> {
    match action {
        PrefsCommand::Show => {
            let prefs = Preferences::effective();
            println!("config         {}", Preferences::config_path().display());
            println!("data           {}", prefs.data_dir.display());
            println!("speech         {}", prefs.speech_home().display());
            println!("archive        {}", prefs.archive_dir.display());
            println!("transcriptions {}", prefs.transcripts_label());
            println!("language       {}", prefs.language.as_str());
            println!("resume         {}", prefs.resume.label());
            println!("resume key     {}", prefs.resume.api_key_label());
            println!("temperature    {}", prefs.resume.temperature);
            println!("max tokens     {}", prefs.resume.max_tokens);
            println!("timeout        {}s", prefs.resume.timeout_secs);
            if prefs.resume.provider == ResumeProvider::Cursor {
                match cursor_account_status(prefs.resume.cli_path.as_deref()) {
                    Ok(status) => println!("cursor         {status}"),
                    Err(err) => println!("cursor         {err}"),
                }
            }
            Ok(())
        }
        PrefsCommand::Set {
            data_dir,
            archive,
            transcripts,
            transcripts_with_archive,
            resume_provider,
            resume_url,
            resume_model,
            resume_api_key,
            resume_temperature,
            resume_max_tokens,
            resume_timeout,
            cursor_cli,
            connect_cursor,
            clear_resume_api_key,
            language,
        } => {
            if data_dir.is_none()
                && archive.is_none()
                && transcripts.is_none()
                && !transcripts_with_archive
                && resume_provider.is_none()
                && resume_url.is_none()
                && resume_model.is_none()
                && resume_api_key.is_none()
                && resume_temperature.is_none()
                && resume_max_tokens.is_none()
                && resume_timeout.is_none()
                && cursor_cli.is_none()
                && !connect_cursor
                && !clear_resume_api_key
                && language.is_none()
            {
                anyhow::bail!(
                    "pass a folder flag, --language, or an AI flag such as --resume-provider, --resume-url, --resume-model, --resume-api-key, or --connect-cursor"
                );
            }
            if transcripts.is_some() && transcripts_with_archive {
                anyhow::bail!("pass either --transcripts or --transcripts-with-archive");
            }
            if resume_api_key.is_some() && clear_resume_api_key {
                anyhow::bail!("pass either --resume-api-key or --clear-resume-api-key");
            }
            let mut prefs = Preferences::load();
            if let Some(path) = data_dir {
                prefs.data_dir = path;
            }
            if let Some(path) = archive {
                prefs.archive_dir = path;
            }
            if transcripts_with_archive {
                prefs.transcripts_dir = None;
            } else if let Some(path) = transcripts {
                prefs.transcripts_dir = Some(path);
            }
            if let Some(provider) = resume_provider {
                let provider = ResumeProvider::parse(&provider)?;
                if prefs.resume.base_url == prefs.resume.provider.default_url() {
                    prefs.resume.base_url = provider.default_url().into();
                }
                if prefs.resume.model == prefs.resume.provider.default_model() {
                    prefs.resume.model = provider.default_model().into();
                }
                prefs.resume.provider = provider;
            }
            if let Some(url) = resume_url {
                prefs.resume.base_url = url;
            }
            if let Some(model) = resume_model {
                prefs.resume.model = model;
            }
            if clear_resume_api_key {
                prefs.resume.api_key = None;
            } else if let Some(key) = resume_api_key {
                prefs.resume.api_key = Some(key);
            }
            if let Some(value) = resume_temperature {
                prefs.resume.temperature = value;
            }
            if let Some(value) = resume_max_tokens {
                prefs.resume.max_tokens = value;
            }
            if let Some(value) = resume_timeout {
                prefs.resume.timeout_secs = value;
            }
            if let Some(path) = cursor_cli {
                prefs.resume.cli_path = Some(path);
            }
            if connect_cursor {
                let status = connect_local_cursor_account(&mut prefs.resume)?;
                println!("cursor         {status}");
            }
            if let Some(value) = language {
                prefs.language = Language::parse(&value).ok_or_else(|| {
                    anyhow::anyhow!("unknown language {value}; use system, en, or fr")
                })?;
            }
            prefs.save()?;
            prefs.apply_language();
            println!("saved {}", Preferences::config_path().display());
            println!("data           {}", prefs.data_dir.display());
            println!("archive        {}", prefs.archive_dir.display());
            println!("transcriptions {}", prefs.transcripts_label());
            println!("language       {}", prefs.language.as_str());
            println!("resume         {}", prefs.resume.label());
            println!("resume key     {}", prefs.resume.api_key_label());
            Ok(())
        }
    }
}

fn resolve_device(explicit: Option<PathBuf>) -> Result<plaud_decode::DeviceInfo> {
    if let Some(path) = explicit {
        return open_device(&path).context("open --device path");
    }
    discover_first().context("discover Plaud USB volume")
}

fn cmd_scan(device: Option<PathBuf>) -> Result<()> {
    if let Some(path) = device {
        let info = open_device(&path)?;
        print_device(&info)?;
        return Ok(());
    }
    let devices = discover_devices()?;
    if devices.is_empty() {
        anyhow::bail!("no Plaud device found");
    }
    for info in devices {
        print_device(&info)?;
    }
    Ok(())
}

fn print_device(info: &plaud_decode::DeviceInfo) -> Result<()> {
    let recordings = list_recordings(info)?;
    println!("mount     {}", info.mount.display());
    println!("model     {}", info.model);
    println!("firmware  {}", info.firmware);
    println!("serial    {}", info.serial);
    println!("files     {}", recordings.len());
    Ok(())
}

fn cmd_list(device: Option<PathBuf>) -> Result<()> {
    let info = resolve_device(device)?;
    let recordings = list_recordings(&info)?;
    println!(
        "{:<12} {:<6} {:<20} {:>10} {:>8}  path",
        "id", "kind", "started", "duration", "frames"
    );
    for rec in recordings {
        println!(
            "{:<12} {:<6} {:<20} {:>10} {:>8}  {}",
            rec.id,
            rec.kind,
            rec.started_at.format("%Y-%m-%d %H:%M"),
            format_duration(rec.duration_secs),
            rec.frame_count,
            rec.source_path.display()
        );
    }
    Ok(())
}

fn cmd_decode(input: PathBuf, output: Option<PathBuf>) -> Result<()> {
    let audio = decode_asr_file(&input)?;
    let output = output.unwrap_or_else(|| input.with_extension("ogg"));
    write_ogg_opus(&output, &audio)?;
    println!(
        "wrote {} ({} frames, {:.2}s, sha256 {})",
        output.display(),
        audio.frame_count(),
        audio.duration_secs(),
        audio.sha256
    );
    Ok(())
}

fn cmd_import(device: Option<PathBuf>, id: Option<String>) -> Result<()> {
    let info = resolve_device(device)?;
    let recordings = list_recordings(&info)?;
    let archive = open_archive()?;
    let selected: Vec<_> = match id {
        Some(id) => recordings.into_iter().filter(|r| r.id == id).collect(),
        None => recordings,
    };
    if selected.is_empty() {
        anyhow::bail!("no matching recordings to import");
    }
    for rec in &selected {
        let archived = archive.import_recording(&info, rec)?;
        println!(
            "archived {}  {}  {}  {}",
            archived.id,
            archived.kind,
            format_duration(archived.duration_secs),
            archived.memo.title
        );
    }
    println!("catalog {}", archive.catalog_path().display());
    Ok(())
}

fn cmd_clear(device: Option<PathBuf>, id: Option<String>, yes: bool) -> Result<()> {
    let info = resolve_device(device)?;
    let recordings = list_recordings(&info)?;
    let archive = open_archive()?;
    let catalog = archive.load_catalog()?;
    let selected: Vec<_> = match &id {
        Some(id) => recordings.into_iter().filter(|r| r.id == *id).collect(),
        None => recordings,
    };
    if selected.is_empty() {
        anyhow::bail!("no matching recordings on the device");
    }
    if let Some(id) = &id {
        if archive.find(&catalog, id).is_err() {
            anyhow::bail!(
                "recording {id} is still only on the device; import it before removing it"
            );
        }
    }
    let archived: Vec<_> = selected
        .iter()
        .filter(|r| catalog.recordings.iter().any(|item| item.id == r.id))
        .cloned()
        .collect();
    let kept = selected.len().saturating_sub(archived.len());
    if archived.is_empty() {
        anyhow::bail!("no archived recordings to remove from the device; import them first");
    }
    if !yes {
        println!(
            "would remove {} archived recording(s) from {}",
            archived.len(),
            info.mount.display()
        );
        for rec in &archived {
            println!(
                "  {}  {}  {}",
                rec.id,
                rec.kind,
                format_duration(rec.duration_secs)
            );
        }
        if kept > 0 {
            println!("would keep {kept} unarchived recording(s) on the device");
        }
        anyhow::bail!("re-run with --yes to delete these files from the device");
    }
    let report = archive.remove_archived_from_device(&info, &selected)?;
    println!("{}", report.summary());
    for (id, err) in &report.failed {
        eprintln!("failed {id}: {err}");
    }
    if !report.failed.is_empty() && report.removed.is_empty() {
        anyhow::bail!("could not remove archived recordings from the device");
    }
    Ok(())
}

fn cmd_catalog(query: Option<String>) -> Result<()> {
    let archive = open_archive()?;
    let catalog = archive.load_catalog()?;
    let query = query.unwrap_or_default();
    let indexed = if query.trim().is_empty() {
        None
    } else {
        archive.search_index(&query, 200).ok()
    };
    let rows: Vec<_> = if let Some(hits) = indexed {
        hits.into_iter()
            .filter_map(|hit| {
                catalog
                    .recordings
                    .iter()
                    .find(|rec| rec.id == hit.id)
                    .cloned()
            })
            .collect()
    } else {
        catalog
            .recordings
            .iter()
            .filter(|r| r.matches_query(&query))
            .cloned()
            .collect()
    };
    for rec in rows {
        println!(
            "{:<12} {:<6} {:<9} {:<10} {}",
            rec.id,
            rec.kind,
            rec.memo.status,
            format_duration(rec.duration_secs),
            rec.memo.title
        );
        if !rec.memo.topic.is_empty() {
            println!("             topic: {}", rec.memo.topic);
        }
        if !rec.memo.project.is_empty() {
            println!("             project: {}", rec.memo.project);
        }
        if !rec.memo.tags.is_empty() {
            println!("             tags: {}", rec.memo.tags.join(", "));
        }
        if !rec.memo.summary.is_empty() {
            println!("             {}", rec.memo.summary);
        }
    }
    Ok(())
}

fn cmd_index() -> Result<()> {
    let archive = open_archive()?;
    let count = archive.rebuild_index()?;
    println!(
        "indexed {count} conversation(s) into {}",
        archive.index_path().display()
    );
    Ok(())
}

fn cmd_search(query: String, limit: usize) -> Result<()> {
    let archive = open_archive()?;
    let hits = archive.search_index(&query, limit)?;
    if hits.is_empty() {
        println!("no matches");
        return Ok(());
    }
    for hit in hits {
        println!(
            "{:<12} {:>6.3}  {}  [{} / {}]",
            hit.id, hit.score, hit.title, hit.topic, hit.project
        );
        if !hit.snippet.is_empty() {
            println!("             {}", hit.snippet);
        }
    }
    Ok(())
}

struct MemoPatch {
    title: Option<String>,
    topic: Option<String>,
    tags: Option<String>,
    people: Option<String>,
    project: Option<String>,
    summary: Option<String>,
    notes: Option<String>,
    status: Option<String>,
}

fn cmd_memo(id: String, patch: MemoPatch) -> Result<()> {
    let archive = open_archive()?;
    let catalog = archive.load_catalog()?;
    let current = archive.find(&catalog, &id)?.clone();
    let mut memo: Memo = current.memo;
    if let Some(title) = patch.title {
        memo.title = title;
    }
    if let Some(topic) = patch.topic {
        memo.topic = topic;
    }
    if let Some(tags) = patch.tags {
        memo.tags = split_csv(&tags);
    }
    if let Some(people) = patch.people {
        memo.people = split_csv(&people);
    }
    if let Some(project) = patch.project {
        memo.project = project;
    }
    if let Some(summary) = patch.summary {
        memo.summary = summary;
    }
    if let Some(notes) = patch.notes {
        memo.notes = notes;
    }
    if let Some(status) = patch.status {
        memo.status = plaud_decode::MemoStatus::parse(&status);
    }
    let updated = archive.update_memo(&id, memo)?;
    println!("updated {} — {}", updated.id, updated.memo.title);
    Ok(())
}

fn run_gui(device: Option<PathBuf>) -> Result<()> {
    #[cfg(feature = "gui")]
    {
        crate::gui::run(device)
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = device;
        anyhow::bail!("this binary was built without the gui feature");
    }
}
