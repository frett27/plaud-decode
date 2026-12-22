---
name: test-plaud-gui
description: Test the Plaud Archive desktop GUI with the embedded MCP server. Use when verifying GUI layout, state, screenshots, FPS, or when the user asks to test the GUI, inspect Plaud Archive, or use gui_launch, gui_view, gui_inspect, or plaud --mcp.
---

# Test the Plaud Archive GUI with MCP

Use the embedded GUI debug MCP. Do not treat a single screenshot as a full test.

## What MCP can do

| Tool | Use |
| --- | --- |
| `gui_launch` | Start the GUI if it is not running |
| `gui_status` | Running flag, FPS summary, UI snapshot |
| `gui_inspect` | Tab, selection, busy flag, status, window size, prefs |
| `gui_view` | Screenshot of the current window |
| `gui_fps` | Recent FPS samples |
| `gui_timings` | Frame interval, UI paint time, p95, slow frames |
| `gui_overlay` | Show or hide the on-screen FPS overlay |
| `archive_list` | List archived conversations from `archive.sqlite` |
| `archive_search` | Search the archive with FTS5 and TF-IDF |
| `archive_get` | Retrieve one archived conversation and memo |
| `archive_get_notes` | Retrieve notes, summary, topic, project, and tags |
| `archive_get_transcript` | Retrieve transcript text and sentences |
| `archive_reindex` | Rebuild the archive SQLite index |

MCP cannot click, type, open menus, or confirm dialogs. After a code change, inspect state and screenshots. If a flow needs a click, say that click-through was not automated.

## Start MCP

Build first so the server matches the code under test:

```bash
cargo build
```

Cursor loads the project server from [mcp.json](../../mcp.json):

```json
{
  "mcpServers": {
    "plaud-decode-gui": {
      "command": "./target/debug/plaud",
      "args": ["--mcp"]
    }
  }
}
```

Manual stdio server: `./target/debug/plaud --mcp` or `cargo run --quiet -- --mcp`. Do not use plain `cargo run -- --mcp`; compile output on stdout breaks MCP.

Discover tools with `GetDynamicTools` using pattern `gui_` or namespace matching `plaud`. Read each tool schema before calling it.

If the MCP namespace is missing, talk to the GUI debug socket instead of inventing another protocol. Socket path: `$XDG_RUNTIME_DIR/plaud-decode-gui.sock`, or `PLAUD_DEBUG_SOCK`. Methods: `status`, `inspect`, `screenshot`, `metrics`, `overlay`.

## Test workflow

1. `cargo build`
2. Confirm MCP tools are listed. If not, use the debug socket.
3. Call `gui_launch`, then `gui_inspect`.
4. Call `gui_view` and read the screenshot.
5. Check the surfaces touched by the change: device list, archive, timeline, recording, memo, transcript, Preferences, confirmation dialogs. Archive MCP tools can run without launching the GUI.
6. If the change can affect performance, call `gui_fps` and `gui_timings`. Use `gui_overlay` only when timings need to be visible.
7. Compare `gui_inspect` with the screenshot: `tab`, `busy`, `status`, `device_online`, `device_recordings`, `catalog_len`, `prefs_open`, `window`.
8. Stop a GUI that this session launched, unless the user asked to keep it open.

## Pass criteria

- The window title is Plaud Archive and the three panes render.
- Inspect fields match the screenshot.
- Status text describes the current device/archive state.
- New controls from the change are visible when the relevant pane is showing.
- No unexpected `busy: true` after idle.

## Safety

- Do not run **Clear archived**, **Remove from device**, or `plaud clear --yes` unless the user asked to delete device files.
- Keep serial numbers, transcripts, and memo text out of reports. Describe the UI; do not quote private recording content.
- Do not launch the GUI against the personal archive. Use a fixture or temporary `--archive` path.
- A stale socket can refuse connections. Relaunch with `gui_launch` after a failed inspect.

## Inspect fields

`status`, `busy`, `tab` (`device`, `archive`, or `timeline`), `query`, `selected_device`, `selected_archive`, `device_online`, `device_model`, `device_firmware`, `device_recordings`, `catalog_len`, `timeline_marks`, `prefs_open`, `language`, `overlay`, `window`, `pixels_per_point`.
