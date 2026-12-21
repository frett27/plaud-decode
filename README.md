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
| CLI `plaud` | Scan the device, list recordings, decode one file, import, transcribe, search the catalog, edit memos |
| Desktop GUI | Same workflow in a window: device library, archive, playback, transcription, memo editor |
| Archive on disk | `source.asr`, `audio.ogg`, `transcript.json`, `transcript.md`, `meta.json`, `memo.md`, plus `catalog.json` |
| Speech | Local Whisper transcription, multi-speaker clustering, and an Ollama resume |

Everything stays on your machine. The tools read the USB volume and write a folder you choose.

## Requirements

- A Plaud Note on firmware that still mounts as USB mass storage (Plaud documents USB file access for firmware earlier than V2.1, with **Access via USB** enabled in the Plaud App)
- Rust 1.88 or later
- Linux is the primary desktop target. Device discovery looks under `/run/media`, `/media`, `/mnt`, and `/Volumes`
- GUI playback opens `audio.ogg` with `xdg-open`
- Speech tools need Python 3.12, `ffmpeg`, and optionally a local [Ollama](https://ollama.com) model for resumes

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

This creates a virtualenv under the Plaud Decode data directory, installs Whisper (`faster-whisper`), and installs a speaker-embedding model. Audio stays on the machine.

Then transcribe an archived recording:

```bash
./target/release/plaud transcribe 1795635608
./target/release/plaud transcribe --all --model small
```

Each run writes `transcript.json` and `transcript.md` next to `audio.ogg`. Whisper detects the language, speaker clustering labels `Speaker 1`, `Speaker 2`, and so on, and Ollama writes a short resume into the memo when a local model is available. The default summary model is `qwen3.5:4b`; override it with `PLAUD_OLLAMA_MODEL`.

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
- `--archive PATH` — archive directory (default: `~/Documents/PlaudArchive`)

```bash
plaud scan
plaud list
plaud decode /path/to/recording.ASR -o /tmp/note.ogg
plaud import
plaud import --id 1795635608
plaud catalog
plaud catalog --query call
plaud speech setup
plaud transcribe 1795635608
plaud memo 1795635608 \
  --title "Short call" \
  --tags "call,follow-up" \
  --people "Alex" \
  --project "Inbox" \
  --summary "Asked for the notes from Tuesday." \
  --status reviewed
```

`scan` prints mount, model, firmware, serial, and file count.

`list` prints id, kind (`note` or `call`), start time, duration, frame count, and source path.

`import` copies the original `.ASR`, writes `audio.ogg`, and creates a memo in `inbox`. Re-importing the same id or the same SHA-256 is a no-op.

`catalog --query` matches id, title, project, summary, notes, kind, status, tags, and people.

Memo status is one of `inbox`, `reviewed`, `archived`.

## Desktop app

```bash
cargo run -- gui
# or
./target/release/plaud gui --device /run/media/$USER/PLAUD_NOTE
```

![Device library and recording details](docs/images/gui-device.png)

The window is split into three panes:

1. **Library** — *On device* lists USB recordings; *Archive* lists imported memos. Search filters title, tag, and id.
2. **Recording** — kind, start time, duration, frames, source path. **Import & decode** archives the selected item. **Play** opens the decoded Ogg file. **Transcribe & resume** runs Whisper, speaker clustering, and the local summary.
3. **Personal memo** — title, project, tags, people, status, summary, and notes. **Save memo** writes `meta.json`, `memo.md`, and `catalog.json`.

![Archive memo editor](docs/images/gui-memo.png)

**Import all** walks every recording currently on the device. Refresh reloads the volume and the catalog. Import runs in the background so the window stays responsive.

## Archive layout

Default archive: `~/Documents/PlaudArchive`

```text
PlaudArchive/
  catalog.json
  device.json
  recordings/
    notes/2026/11/10/1794325208/
      source.asr
      audio.ogg
      transcript.json
      transcript.md
      meta.json
      memo.md
    calls/2026/11/17/1794906455/
      source.asr
      audio.ogg
      transcript.json
      transcript.md
      meta.json
      memo.md
```

Each memo stores title, project, tags, people, summary, notes, and status. `memo.md` is Markdown with YAML front matter, so the archive stays readable without the app.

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
cargo test
```

Fixture tests always run. Tests that talk to a mounted Plaud Note skip themselves when no volume is present.

## Scope

Plaud Decode works with USB `.ASR` dumps from a Plaud Note. Official Plaud apps remain the path for Bluetooth/Wi-Fi transfer, Plaud Intelligence, and firmware V2.1 or later.

This project does not:

- decrypt `PLAUD.AI` containers
- pair over Bluetooth
- talk to Plaud cloud APIs
- upload or sync recordings
- send audio to a cloud speech API; transcription stays local
- restore USB access on firmware that Plaud has closed

Use it on recordings you own or are allowed to process. Product specs, firmware policy, and app features can change; the [Plaud website](https://www.plaud.ai/) and [help center](https://support.plaud.ai/) are the source of truth for the device.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug reports and firmware notes are useful; please omit serial numbers and recording content.

## License

MIT. See [LICENSE](LICENSE).
