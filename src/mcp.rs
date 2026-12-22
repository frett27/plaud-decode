use std::io::{self, BufRead, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::archive::Archive;
use crate::debug;
use crate::prefs::Preferences;
use crate::speech::load_archived_transcript;

/// Run the GUI debug MCP server on stdin/stdout.
pub fn run_stdio() -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut reader = stdin.lock();
    loop {
        let Some(message) = read_message(&mut reader)? else {
            break;
        };
        if let Some(response) = handle_message(message)? {
            write_message(&mut stdout, &response)?;
        }
    }
    Ok(())
}

fn handle_message(message: Value) -> Result<Option<Value>> {
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = message.get("id").cloned();
    if id.is_none() {
        return Ok(None);
    }
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "plaud-decode-gui", "version": env!("CARGO_PKG_VERSION") }
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tool_list() }),
        "tools/call" => {
            let params = message.get("params").cloned().unwrap_or(json!({}));
            call_tool(&params)?
        }
        other => {
            return Ok(Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {other}") }
            })));
        }
    };
    Ok(Some(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })))
}

fn tool_list() -> Vec<Value> {
    vec![
        tool(
            "gui_status",
            "Check whether the Plaud Archive GUI is running and return FPS plus the current UI snapshot.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "gui_launch",
            "Start the Plaud Archive GUI if it is not already running.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "gui_view",
            "Capture a screenshot of the running GUI so the current layout can be inspected.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "gui_inspect",
            "Inspect the current GUI state: tab, selection, busy flag, status text, and window size.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "gui_fps",
            "Watch recent FPS samples from the GUI render loop.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "How many recent frames to return", "default": 60 }
                }
            }),
        ),
        tool(
            "gui_timings",
            "Inspect render timings: frame interval, UI paint time, p95, and slow frames.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "How many recent frames to return", "default": 120 }
                }
            }),
        ),
        tool(
            "gui_overlay",
            "Show or hide the on-screen FPS and timing overlay.",
            json!({
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean", "default": true }
                }
            }),
        ),
        tool(
            "archive_list",
            "List archived conversations from the local SQLite index.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Maximum items to return", "default": 50 }
                }
            }),
        ),
        tool(
            "archive_search",
            "Search archived conversations, memos, notes, and transcripts with FTS5 and TF-IDF.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text" },
                    "limit": { "type": "integer", "default": 20 }
                },
                "required": ["query"]
            }),
        ),
        tool(
            "archive_get",
            "Retrieve one archived conversation, including memo fields.",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Archived recording id" }
                },
                "required": ["id"]
            }),
        ),
        tool(
            "archive_get_notes",
            "Retrieve the personal memo notes, summary, topic, project, and tags for one conversation.",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                },
                "required": ["id"]
            }),
        ),
        tool(
            "archive_get_transcript",
            "Retrieve the transcript text and timed sentences for one archived conversation.",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                },
                "required": ["id"]
            }),
        ),
        tool(
            "archive_reindex",
            "Rebuild the archive SQLite FTS5 and TF-IDF index.",
            json!({ "type": "object", "properties": {} }),
        ),
    ]
}

fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": schema
    })
}

fn call_tool(params: &Value) -> Result<Value> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    match name {
        "gui_launch" => {
            ensure_gui()?;
            text_result(debug::request("status", json!({}))?)
        }
        "gui_status" => {
            ensure_gui()?;
            text_result(debug::request("status", json!({}))?)
        }
        "gui_inspect" => {
            ensure_gui()?;
            text_result(debug::request("inspect", json!({}))?)
        }
        "gui_fps" | "gui_timings" => {
            ensure_gui()?;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(if name == "gui_fps" { 60 } else { 120 });
            text_result(debug::request("metrics", json!({ "limit": limit }))?)
        }
        "gui_overlay" => {
            ensure_gui()?;
            let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            text_result(debug::request("overlay", json!({ "enabled": enabled }))?)
        }
        "gui_view" => {
            ensure_gui()?;
            let shot = debug::request("screenshot", json!({}))?;
            let data = shot
                .get("png_base64")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let width = shot.get("width").and_then(Value::as_u64).unwrap_or(0);
            let height = shot.get("height").and_then(Value::as_u64).unwrap_or(0);
            Ok(json!({
                "content": [
                    { "type": "image", "data": data, "mimeType": "image/png" },
                    { "type": "text", "text": format!("GUI screenshot {width}x{height}") }
                ]
            }))
        }
        "archive_list" => archive_tool_result(archive_list(&args)),
        "archive_search" => archive_tool_result(archive_search(&args)),
        "archive_get" => archive_tool_result(archive_get(&args)),
        "archive_get_notes" => archive_tool_result(archive_get_notes(&args)),
        "archive_get_transcript" => archive_tool_result(archive_get_transcript(&args)),
        "archive_reindex" => archive_tool_result(archive_reindex()),
        other => Ok(json!({
            "content": [{ "type": "text", "text": format!("unknown tool {other}") }],
            "isError": true
        })),
    }
}

fn archive_tool_result(result: Result<Value>) -> Result<Value> {
    match result {
        Ok(value) => text_result(value),
        Err(err) => Ok(json!({
            "content": [{ "type": "text", "text": err.to_string() }],
            "isError": true
        })),
    }
}

fn open_archive() -> Result<Archive> {
    let prefs = Preferences::effective();
    Archive::open_configured(prefs.archive_dir, prefs.transcripts_dir)
        .map_err(|err| anyhow::anyhow!("{err}"))
}

fn archive_list(args: &Value) -> Result<Value> {
    let archive = open_archive()?;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
    let hits = archive
        .search_index("", limit)
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    Ok(json!({
        "archive": archive.root,
        "count": hits.len(),
        "conversations": hits.iter().map(hit_json).collect::<Vec<_>>(),
    }))
}

fn archive_search(args: &Value) -> Result<Value> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        anyhow::bail!("query is required");
    }
    let archive = open_archive()?;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
    let hits = archive
        .search_index(query, limit)
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    Ok(json!({
        "query": query,
        "count": hits.len(),
        "results": hits.iter().map(hit_json).collect::<Vec<_>>(),
    }))
}

fn archive_get(args: &Value) -> Result<Value> {
    let id = required_id(args)?;
    let archive = open_archive()?;
    let catalog = archive
        .load_catalog()
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    let rec = archive
        .find(&catalog, &id)
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    Ok(json!({
        "id": rec.id,
        "kind": rec.kind.as_str(),
        "started_at": rec.started_at,
        "duration_secs": rec.duration_secs,
        "memo": rec.memo,
        "has_transcript": archive.transcript_json_path(rec).exists(),
    }))
}

fn archive_get_notes(args: &Value) -> Result<Value> {
    let id = required_id(args)?;
    let archive = open_archive()?;
    let catalog = archive
        .load_catalog()
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    let rec = archive
        .find(&catalog, &id)
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    Ok(json!({
        "id": rec.id,
        "title": rec.memo.title,
        "topic": rec.memo.topic,
        "project": rec.memo.project,
        "tags": rec.memo.tags,
        "people": rec.memo.people,
        "status": rec.memo.status,
        "summary": rec.memo.summary,
        "notes": rec.memo.notes,
    }))
}

fn archive_get_transcript(args: &Value) -> Result<Value> {
    let id = required_id(args)?;
    let archive = open_archive()?;
    let catalog = archive
        .load_catalog()
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    let rec = archive
        .find(&catalog, &id)
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    let Some(transcript) =
        load_archived_transcript(&archive, rec).map_err(|err| anyhow::anyhow!("{err}"))?
    else {
        anyhow::bail!("no transcript.json for {id}");
    };
    Ok(json!({
        "id": rec.id,
        "title": rec.memo.title,
        "language": transcript.language,
        "speakers": transcript.speakers,
        "summary": transcript.summary,
        "text": transcript.text,
        "segments": transcript.segments,
    }))
}

fn archive_reindex() -> Result<Value> {
    let archive = open_archive()?;
    let count = archive
        .rebuild_index()
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    Ok(json!({
        "archive": archive.root,
        "indexed": count,
        "database": archive.index_path(),
    }))
}

fn required_id(args: &Value) -> Result<String> {
    let id = args.get("id").and_then(Value::as_str).unwrap_or("").trim();
    if id.is_empty() {
        anyhow::bail!("id is required");
    }
    Ok(id.to_string())
}

fn hit_json(hit: &crate::index::SearchHit) -> Value {
    json!({
        "id": hit.id,
        "title": hit.title,
        "topic": hit.topic,
        "project": hit.project,
        "snippet": hit.snippet,
        "score": hit.score,
        "fts_score": hit.fts_score,
        "tfidf_score": hit.tfidf_score,
    })
}

fn text_result(value: Value) -> Result<Value> {
    Ok(json!({
        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&value)? }]
    }))
}

fn ensure_gui() -> Result<()> {
    if debug::request("status", json!({})).is_ok() {
        return Ok(());
    }
    let mut command = gui_launch_command()?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to launch plaud gui")?;
    for _ in 0..50 {
        thread::sleep(Duration::from_millis(100));
        if debug::request("status", json!({})).is_ok() {
            return Ok(());
        }
    }
    anyhow::bail!("GUI started but the debug socket did not become ready")
}

fn gui_launch_command() -> Result<Command> {
    let exe = std::env::current_exe().context("current exe")?;
    let stem = exe
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if stem == "plaud" {
        let mut command = Command::new(exe);
        command.arg("gui");
        return Ok(command);
    }
    let gui = exe
        .parent()
        .map(|dir| dir.join("plaud"))
        .filter(|path| path.exists())
        .unwrap_or_else(|| "plaud".into());
    let mut command = Command::new(gui);
    command.arg("gui");
    Ok(command)
}

fn read_message(reader: &mut impl BufRead) -> Result<Option<Value>> {
    let mut content_length = None;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("Content-Length:") {
            content_length = Some(value.trim().parse::<usize>()?);
        }
    }
    let Some(len) = content_length else {
        anyhow::bail!("missing Content-Length");
    };
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(Some(serde_json::from_slice(&buf)?))
}

fn write_message(stdout: &mut impl Write, message: &Value) -> Result<()> {
    let body = serde_json::to_vec(message)?;
    write!(stdout, "Content-Length: {}\r\n\r\n", body.len())?;
    stdout.write_all(&body)?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn initialize_lists_gui_tools() {
        let response = handle_message(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }))
        .unwrap()
        .unwrap();
        assert_eq!(response["result"]["serverInfo"]["name"], "plaud-decode-gui");

        let listed = handle_message(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }))
        .unwrap()
        .unwrap();
        let names: Vec<_> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"gui_launch".to_string()));
        assert!(names.contains(&"gui_inspect".to_string()));
        assert!(names.contains(&"archive_search".to_string()));
        assert!(names.contains(&"archive_get_notes".to_string()));
    }

    #[test]
    fn frames_round_trip_content_length_messages() {
        let mut encoded = Vec::new();
        write_message(
            &mut encoded,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
        .unwrap();
        let decoded = read_message(&mut Cursor::new(encoded)).unwrap().unwrap();
        assert_eq!(decoded["method"], "ping");
    }
}
