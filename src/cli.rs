use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use plaud_decode::archive::{format_duration, split_csv};
use plaud_decode::asr::decode_asr_file;
use plaud_decode::device::{discover_devices, discover_first, list_recordings, open_device};
use plaud_decode::ogg::write_ogg_opus;
use plaud_decode::{Archive, Memo};

#[derive(Debug, Parser)]
#[command(
    name = "plaud",
    about = "Decode a USB Plaud Note and archive recordings as structured memos",
    version
)]
pub struct Cli {
    /// Archive directory (default: ~/Documents/PlaudArchive)
    #[arg(long, global = true)]
    pub archive: Option<PathBuf>,

    /// Plaud mount point (default: auto-detect)
    #[arg(long, global = true)]
    pub device: Option<PathBuf>,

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
}

pub fn run(cli: Cli) -> Result<()> {
    match cli.command.unwrap_or(Command::Gui) {
        Command::Gui => run_gui(cli.archive, cli.device),
        Command::Scan => cmd_scan(cli.device),
        Command::List => cmd_list(cli.device),
        Command::Decode { input, output } => cmd_decode(input, output),
        Command::Import { id } => cmd_import(cli.archive, cli.device, id),
        Command::Catalog { query } => cmd_catalog(cli.archive, query),
        Command::Memo {
            id,
            title,
            tags,
            people,
            project,
            summary,
            notes,
            status,
        } => cmd_memo(
            cli.archive,
            id,
            MemoPatch {
                title,
                tags,
                people,
                project,
                summary,
                notes,
                status,
            },
        ),
    }
}

fn archive_root(explicit: Option<PathBuf>) -> PathBuf {
    explicit.unwrap_or_else(Archive::default_root)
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

fn cmd_import(archive: Option<PathBuf>, device: Option<PathBuf>, id: Option<String>) -> Result<()> {
    let info = resolve_device(device)?;
    let recordings = list_recordings(&info)?;
    let archive = Archive::open(archive_root(archive))?;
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

fn cmd_catalog(archive: Option<PathBuf>, query: Option<String>) -> Result<()> {
    let archive = Archive::open(archive_root(archive))?;
    let catalog = archive.load_catalog()?;
    let query = query.unwrap_or_default();
    for rec in catalog
        .recordings
        .iter()
        .filter(|r| r.matches_query(&query))
    {
        println!(
            "{:<12} {:<6} {:<9} {:<10} {}",
            rec.id,
            rec.kind,
            rec.memo.status,
            format_duration(rec.duration_secs),
            rec.memo.title
        );
        if !rec.memo.tags.is_empty() {
            println!("             tags: {}", rec.memo.tags.join(", "));
        }
        if !rec.memo.summary.is_empty() {
            println!("             {}", rec.memo.summary);
        }
    }
    Ok(())
}

struct MemoPatch {
    title: Option<String>,
    tags: Option<String>,
    people: Option<String>,
    project: Option<String>,
    summary: Option<String>,
    notes: Option<String>,
    status: Option<String>,
}

fn cmd_memo(archive: Option<PathBuf>, id: String, patch: MemoPatch) -> Result<()> {
    let archive = Archive::open(archive_root(archive))?;
    let catalog = archive.load_catalog()?;
    let current = archive.find(&catalog, &id)?.clone();
    let mut memo: Memo = current.memo;
    if let Some(title) = patch.title {
        memo.title = title;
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

fn run_gui(archive: Option<PathBuf>, device: Option<PathBuf>) -> Result<()> {
    #[cfg(feature = "gui")]
    {
        crate::gui::run(archive_root(archive), device)
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = (archive, device);
        anyhow::bail!("this binary was built without the gui feature");
    }
}
