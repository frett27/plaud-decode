# Plaud Decode

Local tools for a USB-connected **Plaud Note**. Plug the recorder in, list the files on the volume, decode the `.ASR` audio into standard Ogg Opus, and keep each item in a personal archive with a structured memo.

This project is unofficial and is not affiliated with Plaud Inc. Official product information lives on [plaud.ai](https://www.plaud.ai/).

![Plaud Archive desktop window](docs/images/gui-overview.png)

## The Plaud Note

Plaud Decode is built around the **Plaud Note**, a credit-card-sized AI voice recorder for hybrid work: in-person conversations and phone calls. Plaud also sells Note Pro, NotePin, NotePin S, and Plaud One. Those models use different transfer paths; this repository targets Plaud Note volumes that still appear as USB mass storage.

Official pages for the device and its abilities:

| Topic | Official source |
| --- | --- |
| Brand and product line | [plaud.ai](https://www.plaud.ai/) |
| Plaud Note product page | [Plaud Note AI voice recorder](https://www.plaud.ai/products/plaud-note-ai-voice-recorder) |
| Capture, transcription, summaries | [Plaud Note AI note-taking device](https://www.plaud.ai/pages/plaud-note-ai-notetaking-device) |
| How Note compares with other models | [Plaud device comparison](https://www.plaud.ai/pages/plaud-device-comparison) |
| USB access and firmware | [Why can't I see my recordings after I plug the device into my PC?](https://support.plaud.ai/hc/en-us/articles/8127779432079-Why-can-t-I-see-my-recordings-after-I-plug-the-device-into-my-PC) |
| Laptop recognition | [Laptop doesn't recognize Plaud Note](https://support.plaud.ai/hc/en-us/articles/12334579722767-Laptop-doesn-t-recognize-Plaud-Note) |
| Help center | [support.plaud.ai](https://support.plaud.ai/) |

Plaud’s published Plaud Note abilities include:

- Dual-mode recording: in-person meetings, plus phone calls when the Note is attached to a phone with the magnetic case
- Press to record, press to highlight, plus text and image context in the Plaud apps
- Local storage of 64 GB, up to 30 hours of continuous recording, and up to 60 days of standby
- Hardware listed by Plaud: 3.37 × 2.13 × 0.12 in, 1.06 oz, 400 mAh, BLE 5.2 / Wi-Fi, two MEMS microphones and one VPU, about 9.8 ft pickup
- Transfer to the Plaud App over Bluetooth or Wi-Fi, then Plaud App, Plaud Web, and Plaud Desktop
- Plaud Intelligence: transcription in many languages, speaker labels, AI summaries, Ask Plaud, AutoFlow, and export

The official day-to-day path is: record on the Note, transfer through the Plaud App, then transcribe and summarize in Plaud’s apps. Plaud Decode is a local USB archive path for recordings you already own, on firmware that still exposes the recorder as a disk.

## Current USB context

Plaud support states that **Plaud Note firmware V2.1 or later does not support USB file access**. On that firmware, recordings move through the Plaud App; USB access to recordings and RAW files is unavailable.

On **firmware earlier than V2.1**, Plaud support says to turn on **Access via USB** in the Plaud App, then connect the original cable. `plaud scan` prints the firmware stamp from `MODEL.txt` when the volume mounts.

Plaud Note Pro uses the cable for charging. Plaud support documents that Note Pro recordings transfer through the Plaud App, then Plaud Web if Private Cloud Sync is on.

If the laptop never shows a `PLAUD_NOTE` volume, check the firmware version in the Plaud App and the two support articles above before filing a decoder bug.

## What you get

| Surface | Role |
| --- | --- |
| CLI `plaud` | Scan the device, list recordings, decode one file, import, clear archived files from the Note, transcribe, show timed sentences, mark the timeline, search the catalog, edit memos, and serve the GUI debug MCP with `--mcp` |
| Desktop GUI | Same workflow in a window: device library, archive, timeline, playback, transcription mastering, memo editor, and a Preferences menu for language, local folders, and the AI API |
| Archive on disk | `source.asr`, `audio.ogg`, `transcript.json`, `transcript.md`, `timeline.json`, `meta.json`, `memo.md`, `catalog.json`, and `archive.sqlite` |
| Speech | Local Whisper transcription, word timestamps, multi-speaker clustering, and a resume from Ollama, any OpenAI-compatible API, or the local Cursor account |

Audio stays on your machine. The tools read the USB volume and write a folder you choose. A resume or memo synthesis can use local Ollama, the Cursor account signed in on this computer, or send the transcript text to an API you configure.

## Requirements

- A Plaud Note on firmware that still mounts as USB mass storage (Plaud documents USB file access for firmware earlier than V2.1, with **Access via USB** enabled in the Plaud App)
- Rust 1.88 or later
- Linux is the primary desktop target. Device discovery looks under `/run/media`, `/media`, `/mnt`, and `/Volumes`
- GUI playback uses `ffplay` from FFmpeg so a sentence or word can play its original time frame; `mpv` or `vlc` also work
- Speech transcription runs inside the Rust application. It needs `ffmpeg` and a local CTranslate2 Whisper model. Resumes can use local [Ollama](https://ollama.com) or any OpenAI-compatible API

On Debian or Ubuntu, the GUI build needs:

```bash
sudo apt-get install -y \
  libgtk-3-dev libxcb-render0-dev libxcb-shape0-dev \
  libxcb-xfixes0-dev libxkbcommon-dev libwayland-dev pkg-config
```

## Quick start

```bash
git clone git@github.com:frett27/plaud-decode.git
cd plaud-decode
cargo build --release
```

Connect the Plaud Note over USB, then:

```bash
./target/release/plaud scan
./target/release/plaud list
./target/release/plaud import
./target/release/plaud catalog
./target/release/plaud clear --yes
./target/release/plaud gui
```

`plaud` with no subcommand opens the GUI.

![CLI scan, list, import, and catalog](docs/images/cli-session.png)

CLI-only build:

```bash
cargo build --release --no-default-features
```

Try the decoder without the recorder:

```bash
cargo run -- decode testdata/sample.asr -o /tmp/sample.ogg
```

The fixture is three silent 20 ms frames. It proves the container path; real speech comes from the device files.

## Speech: transcript, speakers, resume

Install the local toolchain once:

```bash
./target/release/plaud speech setup
```

This checks `ffmpeg` and hardlinks any Whisper models already present in the Hugging Face cache into `speech/models/` and the speech data directory. Later transcription loads those local binaries inside the Rust application and does not download the same model again.

Then transcribe an archived recording:

```bash
./target/release/plaud transcribe 1795635608
./target/release/plaud transcribe --all --model large-v3-turbo
```

Each run writes `transcript.json` and `transcript.md` next to `audio.ogg`. Whisper detects the language, stores word and sentence timestamps, speaker clustering labels `Speaker 1`, `Speaker 2`, and so on, and the configured AI writes a short resume into the memo, then synthesizes topic, project, and tags. The default is local Ollama with `qwen3.5:4b`. Switch to any OpenAI-compatible API, or connect the Cursor account already signed in on this computer:

```bash
plaud prefs set --resume-provider openai \
  --resume-url https://api.openai.com/v1 \
  --resume-model gpt-4o-mini
export PLAUD_RESUME_API_KEY=...
plaud prefs set --connect-cursor --resume-model auto
```

The same OpenAI-compatible path works with OpenRouter, Groq, LM Studio, vLLM, and Ollama's `/v1` endpoint. Cursor uses the local `agent` CLI in ask mode. `PLAUD_OLLAMA_HOST` and `PLAUD_OLLAMA_MODEL` still override the local Ollama defaults.

### Cursor API access

Use a Cursor user API key with the local `agent` CLI. Create the key in [Cursor Dashboard → API Keys](https://cursor.com/dashboard/api), then export it before transcription or memo synthesis:

```bash
plaud prefs set --connect-cursor --resume-model auto
export CURSOR_API_KEY=...
agent status
```

`CURSOR_API_KEY` is the documented Cursor access for scripts and apps. The CLI also accepts `agent --api-key`. Browser login with `agent login` still works on this computer. Official notes: [Cursor CLI authentication](https://cursor.com/docs/cli/reference/authentication).

Keep the key in the environment. Do not commit it, and do not put it in the archive.

Cursor Cloud Agents API (`https://api.cursor.com/v1/agents`) uses the same kind of key, and it is meant for coding agents on repositories. Plaud Decode uses the local CLI for resumes and memo synthesis. Cursor does not provide an OpenAI-compatible Chat Completions endpoint. For a normal HTTP API with a key, choose **OpenAI-compatible API** and a provider such as OpenAI or OpenRouter.

Show the timed sentences later with:

```bash
./target/release/plaud transcript 1795635608
```

Useful flags: `--force`, `--no-diarize`, `--no-summary`, `--language fr`.

## Device layout

When this firmware exposes the recorder as a disk, the volume looks like:

```text
PLAUD_NOTE/
  MODEL.txt
  NOTES/YYYYMMDD/<unix-timestamp>.ASR
  CALLS/YYYYMMDD/<unix-timestamp>.ASR
```

`MODEL.txt` carries the model, firmware stamp, and serial. Recording ids are the Unix timestamps in the filenames.

On the firmware this decoder targets, each `.ASR` file is a sequence of **80-byte Opus packets**:

- TOC byte typically `0xB8` (CELT, 20 ms, mono)
- 16 kHz, 32 kbit/s, one packet = 20 ms
- duration = `file_size / 80 * 0.02` seconds

The decoder wraps those packets in an Ogg Opus container that VLC, mpv, and browsers can open.

If a file starts with `PLAUD.AI`, it is treated as an encrypted container and is left untouched. BLE pairing, cloud tokens, and key extraction are outside this project.

## CLI

Global flags:

- `--device PATH` — Plaud mount point (default: auto-detect)
- `--archive PATH` — archive directory (default: saved preference or `~/Documents/PlaudArchive`)
- `--data-dir PATH` — local data directory for speech tools (default: saved preference or `~/.local/share/plaud-decode`)
- `--transcripts PATH` — transcriptions directory (default: saved preference, or next to each archived recording)
- `--mcp` — run the embedded GUI debug MCP server on stdin/stdout

```bash
plaud scan
plaud list
plaud decode /path/to/recording.ASR -o /tmp/note.ogg
plaud import
plaud import --id 1795635608
plaud clear
plaud clear --yes
plaud clear --id 1795635608 --yes
plaud catalog
plaud catalog --query call
plaud search "follow-up"
plaud index
plaud speech setup
plaud transcribe 1795635608
plaud transcript 1795635608
plaud timeline 1795635608
plaud timeline 1795635608 --add decision --at 92.4 --title "Keep the Friday date"
plaud prefs
plaud prefs set --archive ~/Documents/PlaudArchive --data-dir ~/.local/share/plaud-decode
plaud prefs set --resume-provider openai --resume-url https://api.openai.com/v1 --resume-model gpt-4o-mini
plaud prefs set --connect-cursor --resume-temperature 0.2 --resume-max-tokens 700
plaud --mcp
plaud memo 1795635608 \
  --title "Short call" \
  --tags "call,follow-up" \
  --people "Alex" \
  --project "Inbox" \
  --topic "Tuesday notes" \
  --summary "Asked for the notes from Tuesday." \
  --status reviewed
```

`scan` prints mount, model, firmware, serial, and file count.

`list` prints id, kind (`note` or `call`), start time, duration, frame count, and source path.

`import` copies the original `.ASR`, writes `audio.ogg`, and creates a memo in `inbox`. Re-importing the same id or the same SHA-256 is a no-op.

`clear` lists archived recordings that can be removed from the Note. `clear --yes` deletes those `.ASR` files from the USB volume after checking that the local `source.asr` copy still matches. Unarchived recordings stay on the device. Local archive copies stay on the computer.

`catalog --query` and `search` use the SQLite index in `archive.sqlite` (FTS5 plus TF-IDF) over title, topic, project, tags, people, summary, notes, transcript, and timeline marks. `index` rebuilds that database.

`timeline <id>` lists marks on a recording. `--add decision|exchange|status` writes a mark at `--at` seconds, with optional `--title`, `--note`, `--end`, and `--state open|done`.

Memo status is one of `inbox`, `reviewed`, `archived`.

`prefs` prints the folders, interface language, and AI endpoint currently in use. `prefs set` saves the local data, archive, transcriptions, language, and AI API settings, including `--connect-cursor` for the local Cursor CLI. `--language system|en|fr` chooses the desktop interface language. Preferences live in `~/.config/plaud-decode/preferences.json`. Prefer `PLAUD_RESUME_API_KEY` over storing an OpenAI-compatible key on disk. For Cursor, prefer `CURSOR_API_KEY` in the environment. `PLAUD_UI_LANGUAGE` overrides the saved interface language for one run.

## Desktop app

```bash
cargo run -- gui
# or
./target/release/plaud gui --device /run/media/$USER/PLAUD_NOTE
```

![Device library and recording details](docs/images/gui-device.png)

The window is split into three panes:

1. **Library** — *On device* lists USB recordings; *Archive* lists imported memos; *Timeline* lists archived recordings by date with memo status and mark counts. Search filters title, tag, and id.
2. **Recording** — kind, start time, duration, frames, source path. **Import & decode** archives the selected item. **Remove from device** deletes that archived file from the Note. **Play** starts the decoded Ogg file. **Transcribe & resume** runs Whisper, speaker clustering, and the configured resume AI. After import, **Timeline** shows speaker exchanges on a time bar. Click the bar or a sentence to hear that moment, then **Mark decision**, **Mark exchange**, or **Mark status**. Marks stay in `timeline.json` and can be played, edited, closed, or deleted. After transcription, **Transcript mastering** lists each sentence with its original time frame. Play a sentence or a word to hear that clip, edit the speaker or text, then **Save transcript** or **Consolidate into memo**.
3. **Personal memo** — title, topic, project, tags, people, status, summary, and notes. **Save memo** writes `meta.json`, `memo.md`, and `catalog.json`. **Synthesize with AI** fills summary, topic, project, and tags from the conversation. **Consolidate into memo** copies the cleaned dialogue into notes and marks an inbox item as reviewed.

![Archive memo editor](docs/images/gui-memo.png)

**Import all** walks every recording currently on the device. **Clear archived** deletes imported notes and calls from the Note after a confirmation, so the recorder can take new recordings. Unarchived items stay on the device. Refresh reloads the volume and the catalog. Import and clear run in the background so the window stays responsive.

**File → Preferences** (or the **Preferences** button) sets the interface language, folders, and the AI API:

- **Language** — System (follows the computer locale), English, or French
- **Local data** — speech models and other application files
- **Archives** — imported recordings, decoded audio, memos, `catalog.json`, and `archive.sqlite`
- **Transcriptions** — `transcript.json` and `transcript.md`, either next to each recording or in a folder of their own
- **AI API** — local Ollama, any OpenAI-compatible API URL, model, key, temperature, max tokens, and timeout, or **Connect local Cursor account** to use the local Cursor CLI. For Cursor API access, create a user API key in the Cursor Dashboard and set `CURSOR_API_KEY` before running the app.

Saved paths and resume settings apply to later CLI commands as well. Existing files stay where they are; new imports and transcripts use the folders you choose.

## Archive layout

Default archive: `~/Documents/PlaudArchive`. Change it in Preferences or with `--archive`.

Default local data: `~/.local/share/plaud-decode` (speech tools in `speech/`).

Default transcriptions: next to each archived recording.

```text
PlaudArchive/
  catalog.json
  archive.sqlite
  device.json
  recordings/
    notes/2026/11/10/1794325208/
      source.asr
      audio.ogg
      transcript.json
      transcript.md
      timeline.json
      meta.json
      memo.md
    calls/2026/11/17/1794906455/
      source.asr
      audio.ogg
      transcript.json
      transcript.md
      timeline.json
      meta.json
      memo.md
```

Each memo stores title, topic, project, tags, people, summary, notes, and status. Timeline marks for decisions, exchanges, and status live in `timeline.json` and are copied into `memo.md`. `archive.sqlite` lists every archived conversation and indexes it for search. `memo.md` is Markdown with YAML front matter, so the archive stays readable without the app.

## GUI debug MCP

The desktop app publishes a local debug socket with FPS, render timings, UI state, and screenshots. Press `F3` to toggle the on-screen overlay.

```bash
plaud --mcp
# or
cargo run -- --mcp
```

The same server is also available as `plaud-mcp` for older configs. Cursor loads it from `.cursor/mcp.json` after `cargo build`. GUI tools: `gui_launch`, `gui_view`, `gui_inspect`, `gui_fps`, `gui_timings`, `gui_overlay`. Archive tools: `archive_list`, `archive_search`, `archive_get`, `archive_get_notes`, `archive_get_transcript`, `archive_reindex`. GUI test steps live in [`.cursor/skills/test-plaud-gui/SKILL.md`](.cursor/skills/test-plaud-gui/SKILL.md).

## Specs

The functional model lives in [`specs/`](specs/README.md). Use it to improve the product by function: each capability has an ID, inputs, outputs, rules, and composition.

## Library

The crate `plaud_decode` exposes device discovery, ASR framing, Ogg wrapping, and the archive API:

```rust
use plaud_decode::{decode_asr_file, discover_first, list_recordings, Archive};

let device = discover_first()?;
let recordings = list_recordings(&device)?;
let archive = Archive::open(Archive::default_root())?;
archive.import_all(&device, &recordings)?;
# Ok::<(), plaud_decode::Error>(())
```

## Tests

```bash
./check.sh
cargo test
```

`./check.sh` is the publication QA gate. It checks format, Clippy, tests, the CLI-only build, and the GUI release build.

Fixture tests always run. Tests that talk to a mounted Plaud Note skip themselves when no volume is present.

## Scope

Plaud Decode works with USB `.ASR` dumps from a Plaud Note. Official Plaud apps remain the path for Bluetooth/Wi-Fi transfer, Plaud Intelligence, and firmware V2.1 or later.

This project does not:

- decrypt `PLAUD.AI` containers
- pair over Bluetooth
- talk to Plaud cloud APIs
- upload or sync recordings
- send audio to a cloud speech API; transcription stays local
- require one specific resume vendor; Ollama, any OpenAI-compatible API, or the local Cursor account can write the resume
- restore USB access on firmware that Plaud has closed

Use it on recordings you own or are allowed to process. Product specs, firmware policy, and app features can change; the [Plaud website](https://www.plaud.ai/) and [help center](https://support.plaud.ai/) are the source of truth for the device.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug reports and firmware notes are useful; please omit serial numbers and recording content.

## License

MIT. See [LICENSE](LICENSE).
