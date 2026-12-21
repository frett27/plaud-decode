# Plaud Decode

Local tools for a USB-connected **Plaud Note**. Plug the recorder in, list the files on the volume, decode the `.ASR` audio into standard Ogg Opus, and keep each item in a personal archive with a structured memo.

This project is unofficial and is not affiliated with Plaud.

![Plaud Archive desktop window](docs/images/gui-overview.png)

## What you get

| Surface | Role |
| --- | --- |
| CLI `plaud` | Scan the device, list recordings, decode one file, import, search the catalog, edit memos |
| Desktop GUI | Same workflow in a window: device library, archive, playback, memo editor |
| Archive on disk | `source.asr`, `audio.ogg`, `meta.json`, `memo.md`, plus `catalog.json` |

Everything stays on your machine. The tools read the USB volume and write a folder you choose.

## Requirements

- A Plaud Note that mounts as USB mass storage
- Rust 1.88 or later
- Linux is the primary desktop target. Device discovery looks under `/run/media`, `/media`, `/mnt`, and `/Volumes`
- GUI playback opens `audio.ogg` with `xdg-open`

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
2. **Recording** — kind, start time, duration, frames, source path. **Import & decode** archives the selected item. **Play** opens the decoded Ogg file.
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
      meta.json
      memo.md
    calls/2026/11/17/1794906455/
      source.asr
      audio.ogg
      meta.json
      memo.md
```

Each memo stores title, project, tags, people, summary, notes, and status. `memo.md` is Markdown with YAML front matter, so the archive stays readable without the app.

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

Plaud Decode works with USB `.ASR` dumps from a Plaud Note. It does not:

- decrypt `PLAUD.AI` containers
- pair over Bluetooth
- talk to Plaud cloud APIs
- upload or sync recordings

Use it on recordings you own or are allowed to process.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug reports and firmware notes are useful; please omit serial numbers and recording content.

## License

MIT. See [LICENSE](LICENSE).
