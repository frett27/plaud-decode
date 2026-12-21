# Function model

Plaud Decode turns a USB-visible Plaud Note recording into a local archive item: playable audio, optional transcript, speaker labels, and a structured memo.

This document is the consolidated function model. Implementation names are given so a change can be traced from function to code.

## 1. Context

**Actor:** the owner of the recordings, working locally.

**External systems:**

- Plaud Note USB volume, when firmware still exposes mass storage
- Local filesystem archive
- `ffmpeg`, Python speech environment, optional local Ollama
- Desktop audio player through `xdg-open`

**Out of scope:** Plaud cloud, Bluetooth/Wi-Fi transfer, `PLAUD.AI` decryption, firmware V2.1+ USB restore.

**Default archive:** `~/Documents/PlaudArchive`  
**Speech home:** `~/.local/share/plaud-decode/speech` unless `PLAUD_SPEECH_HOME` is set.

## 2. Data model

### 2.1 Device volume

```text
PLAUD_NOTE/
  MODEL.txt
  NOTES/YYYYMMDD/<unix-id>.ASR
  CALLS/YYYYMMDD/<unix-id>.ASR
```

| Entity | Fields |
| --- | --- |
| `DeviceInfo` | mount, model, firmware, serial |
| `DeviceRecording` | id, kind (`note`/`call`), started_at, source_path, size_bytes, frame_count, duration_secs |

A volume is a Plaud device when `MODEL.txt` contains `PLAUD`, or the folder name contains `PLAUD` and `NOTES/` or `CALLS/` exists.

### 2.2 ASR audio

| Constant | Value |
| --- | --- |
| Frame size | 80 bytes |
| Frame duration | 20 ms |
| Sample rate | 16 kHz mono |
| Typical TOC | `0xB8` / `0xB9` |

`AsrAudio` holds frames, SHA-256 of the source bytes, and size. Duration is `frame_count * 0.02`.

A file starting with `PLAUD.AI` is an encrypted container and is rejected.

### 2.3 Archive

```text
PlaudArchive/
  catalog.json
  device.json
  recordings/{notes\|calls}/YYYY/MM/DD/<id>/
    source.asr
    audio.ogg
    transcript.json    # after speech
    transcript.md      # after speech
    meta.json
    memo.md
```

| Entity | Fields |
| --- | --- |
| `Memo` | title, tags, people, project, summary, notes, status (`inbox`/`reviewed`/`archived`) |
| `ArchivedRecording` | id, kind, started_at, duration, frames, size, sha256, source_name, device_serial, relative_dir, archived_at, memo |
| `Catalog` | version, updated_at, recordings |
| `Transcript` | language, model, speakers, segments, text, summary |
| `TranscriptSegment` | start, end, text, speaker |

## 3. Function catalog

Each function lists: purpose, inputs, outputs, rules, and implementation.

### 3.1 Device

#### F-DEV-01 Discover volumes
- **Purpose:** find mounted Plaud Note volumes.
- **Inputs:** candidate roots `/run/media`, `/media`, `/mnt`, `/Volumes`, plus `$USER` media dirs.
- **Outputs:** list of `DeviceInfo`.
- **Rules:** skip unreadable roots; deduplicate by mount path.
- **Impl:** `device::discover_devices`

#### F-DEV-02 Open volume
- **Purpose:** accept an explicit mount path.
- **Inputs:** path.
- **Outputs:** `DeviceInfo`.
- **Errors:** `NotADevice`.
- **Impl:** `device::open_device`

#### F-DEV-03 Read identity
- **Purpose:** parse `MODEL.txt`.
- **Inputs:** volume path.
- **Outputs:** model, firmware, serial.
- **Impl:** `device::read_model_txt`

#### F-DEV-04 List recordings
- **Purpose:** enumerate `.ASR` files under `NOTES/` and `CALLS/`.
- **Inputs:** `DeviceInfo`.
- **Outputs:** `DeviceRecording[]` sorted by start time then id.
- **Rules:** filename stem must be a Unix timestamp; inspect uses F-AUD-02.
- **Impl:** `device::list_recordings`

### 3.2 Audio

#### F-AUD-01 Detect container
- **Purpose:** distinguish USB ASR dumps from encrypted `PLAUD.AI` files.
- **Inputs:** bytes or file header.
- **Outputs:** asr / encrypted / invalid.
- **Impl:** `asr::looks_like_plaud_ai`, `asr::looks_like_asr_frames`

#### F-AUD-02 Inspect ASR
- **Purpose:** compute size, frame count, duration without full decode.
- **Inputs:** `.ASR` path.
- **Outputs:** `(size, frames, duration)`.
- **Errors:** empty, bad size, encrypted.
- **Impl:** `asr::inspect_asr_file`

#### F-AUD-03 Decode ASR
- **Purpose:** split a dump into 80-byte Opus frames and hash the source.
- **Inputs:** path or bytes.
- **Outputs:** `AsrAudio`.
- **Errors:** empty, size not multiple of 80, encrypted.
- **Impl:** `asr::decode_asr_file`, `asr::decode_asr_bytes`

#### F-AUD-04 Wrap Ogg Opus
- **Purpose:** write a standard Ogg Opus file from frames.
- **Inputs:** `AsrAudio`, output path.
- **Outputs:** `audio.ogg` with OpusHead, OpusTags, 50 frames per page.
- **Impl:** `ogg::write_ogg_opus`

### 3.3 Archive

#### F-ARC-01 Open archive
- **Purpose:** create the archive root, recordings dir, and empty catalog if needed.
- **Inputs:** optional root path.
- **Outputs:** `Archive`.
- **Impl:** `Archive::open`, `Archive::default_root`

#### F-ARC-02 Import recording
- **Purpose:** copy, decode, and catalog one device recording.
- **Inputs:** `Archive`, `DeviceInfo`, `DeviceRecording`.
- **Outputs:** `ArchivedRecording`.
- **Rules:**
  - if the id already exists, return the existing item
  - if the SHA-256 already exists, return the existing item
  - otherwise write `source.asr`, `audio.ogg`, `meta.json`, `memo.md`, update `catalog.json` and `device.json`
  - new memo: default title, tag = kind, status = `inbox`
- **Impl:** `Archive::import_recording`

#### F-ARC-03 Import many
- **Purpose:** import a list of device recordings.
- **Inputs:** device + recordings.
- **Outputs:** archived items, including already-present ones.
- **Impl:** `Archive::import_all`

#### F-ARC-04 Load / save catalog
- **Purpose:** read and write `catalog.json`.
- **Rules:** save sorts by start time then id and stamps `updated_at`.
- **Impl:** `Archive::load_catalog`, `Archive::save_catalog`

#### F-ARC-05 Find recording
- **Purpose:** resolve an archive id.
- **Errors:** `NotArchived`.
- **Impl:** `Archive::find`

#### F-ARC-06 Search catalog
- **Purpose:** filter archived items by free text.
- **Inputs:** query string.
- **Match fields:** id, title, project, summary, notes, kind, status, tags, people.
- **Impl:** `ArchivedRecording::matches_query`

#### F-ARC-07 Update memo
- **Purpose:** replace memo fields and rewrite `meta.json`, `memo.md`, `catalog.json`.
- **Inputs:** id + `Memo`.
- **Outputs:** updated `ArchivedRecording`.
- **Impl:** `Archive::update_memo`

#### F-ARC-08 Resolve artifact paths
- **Purpose:** locate `audio.ogg`, recording dir, transcript files.
- **Impl:** `Archive::audio_path`, `recording_dir_for`, `transcript_json_path`, `transcript_markdown_path`

### 3.4 Speech

#### F-SPH-01 Setup speech environment
- **Purpose:** create the local speech home, write helper files, create a venv, install requirements.
- **Inputs:** optional `PLAUD_SPEECH_HOME`, `PLAUD_SPEECH_PYTHON`.
- **Outputs:** speech home path.
- **Rules:** prefer `uv` + Python 3.12 when available.
- **Impl:** `speech::setup_speech`

#### F-SPH-02 Ensure speech ready
- **Purpose:** require an installed venv and refresh `transcribe.py`.
- **Errors:** speech tools missing; user must run setup.
- **Impl:** `speech::ensure_speech_ready`

#### F-SPH-03 Transcribe archived recording
- **Purpose:** produce transcript, speakers, and optional resume for one archive id.
- **Inputs:** archive, id, `TranscribeOptions` (`model`, `language`, `diarize`, `summarize`, `force`).
- **Outputs:** updated recording + `Transcript`.
- **Rules:**
  - requires F-SPH-02
  - if `transcript.json` exists and `force` is false, return the existing transcript and do not rewrite the memo
  - otherwise run the Python helper on `audio.ogg`
  - write `transcript.json` and `transcript.md`
  - fill memo summary if empty, notes if empty, people if empty
- **Impl:** `speech::transcribe_archived`

#### F-SPH-04 Convert audio
- **Purpose:** convert archive audio to 16 kHz mono WAV with loudness normalization.
- **Impl:** `speech/transcribe.py::convert_to_wav`

#### F-SPH-05 Whisper decode
- **Purpose:** transcribe WAV with faster-whisper, word timestamps, language auto-detect unless hinted.
- **Rules:** prefer CUDA; fall back to CPU if CUDA libraries fail.
- **Impl:** `transcribe.py::transcribe_whisper`

#### F-SPH-06 Cluster speakers
- **Purpose:** label words as `Speaker 1`, `Speaker 2`, …
- **Rules:** sliding-window speaker embeddings, cosine clustering; if the speaker model is unavailable, keep one speaker.
- **Impl:** `transcribe.py::diarize_words`

#### F-SPH-07 Write resume
- **Purpose:** ask local Ollama for a short resume in the transcript language.
- **Inputs:** transcript text, `PLAUD_OLLAMA_MODEL` default `qwen3.5:4b`.
- **Impl:** `transcribe.py::summarize_with_ollama`

#### F-SPH-08 Apply transcript to memo
- **Purpose:** copy speech results into empty memo fields only.
- **Impl:** `speech::apply_transcript_to_memo`

### 3.5 CLI

Global inputs: `--archive`, `--device`. No subcommand means F-GUI-01.

| ID | Command | Composes |
| --- | --- | --- |
| F-CLI-01 | `scan` | F-DEV-01 or F-DEV-02, F-DEV-04 |
| F-CLI-02 | `list` | F-DEV-02/01, F-DEV-04 |
| F-CLI-03 | `decode` | F-AUD-03, F-AUD-04 |
| F-CLI-04 | `import [--id]` | F-DEV, F-ARC-01, F-ARC-02/03 |
| F-CLI-05 | `catalog [--query]` | F-ARC-01, F-ARC-04, F-ARC-06 |
| F-CLI-06 | `memo` | F-ARC-05, F-ARC-07 |
| F-CLI-07 | `speech setup` | F-SPH-01 |
| F-CLI-08 | `transcribe [id] [--all]` | F-ARC-01, F-SPH-03 |
| F-CLI-09 | `gui` | F-GUI-01 |

### 3.6 GUI

#### F-GUI-01 Open desktop app
- **Purpose:** show device, archive, recording, and memo panes.
- **Impl:** `gui::run`

#### F-GUI-02 Refresh
- **Purpose:** reload catalog and device recordings.
- **Composes:** F-ARC-04, F-DEV-01/02, F-DEV-04

#### F-GUI-03 Import selected / import all
- **Purpose:** background import of one or all device recordings.
- **Composes:** F-ARC-02

#### F-GUI-04 Play audio
- **Purpose:** open `audio.ogg` with `xdg-open`.
- **Rule:** recording must already be archived.

#### F-GUI-05 Transcribe selected
- **Purpose:** background F-SPH-03 with default options.
- **Rule:** recording must already be archived.

#### F-GUI-06 Edit and save memo
- **Purpose:** edit draft fields and persist with F-ARC-07.
- **Rule:** memo editing is enabled only after import.

#### F-GUI-07 Search library
- **Purpose:** filter device list or archive list.
- **Device filter:** id, kind, default title.
- **Archive filter:** F-ARC-06.

## 4. Composition

Primary user pipeline:

```text
F-DEV-01/02 Discover or open volume
  -> F-DEV-04 List recordings
    -> F-ARC-02 Import recording
         -> F-AUD-03 Decode ASR
         -> F-AUD-04 Wrap Ogg
         -> F-ARC-04 Save catalog
         -> F-ARC-07 Write initial memo
    -> F-SPH-03 Transcribe archived recording
         -> F-SPH-04 Convert audio
         -> F-SPH-05 Whisper decode
         -> F-SPH-06 Cluster speakers
         -> F-SPH-07 Write resume
         -> F-SPH-08 Apply transcript to memo
    -> F-GUI-04 Play / F-CLI-06 or F-GUI-06 Edit memo
```

Decode-only path:

```text
F-AUD-03 -> F-AUD-04
```

## 5. Invariants

1. USB `.ASR` dumps are the only accepted device audio. `PLAUD.AI` files are left untouched.
2. Import is idempotent by id and by SHA-256.
3. Archive writes stay under the chosen archive root.
4. Speech is local. Setup may download models and Python packages; transcription does not upload audio.
5. Transcript application never overwrites a non-empty summary, notes, or people list.
6. Re-running transcribe without `--force` reuses `transcript.json` and does not refresh the memo.
7. GUI long work runs off the UI thread; the window stays busy until import or transcription finishes.
8. Serial numbers and recording content are operational data, not spec examples.

## 6. Surfaces to code map

| Function | CLI | GUI | Library |
| --- | --- | --- | --- |
| Discover / list | `scan`, `list` | Refresh, On device | `discover_*`, `list_recordings` |
| Decode | `decode` | Import path | `decode_asr_file`, `write_ogg_opus` |
| Import | `import` | Import & decode, Import all | `Archive::import_recording` |
| Search | `catalog --query` | search box | `matches_query` |
| Memo | `memo` | Save memo | `Archive::update_memo` |
| Speech setup | `speech setup` | none | `setup_speech` |
| Transcribe | `transcribe` | Transcribe / Transcribe & resume | `transcribe_archived` |

## 7. Modeling gaps

These are current limits, useful as the next function-model improvements:

1. Import does not offer an automatic transcribe step.
2. GUI transcription cannot choose model, language, diarization, or force.
3. Speakers stay `Speaker N`; there is no rename-to-person function.
4. Catalog search does not read `transcript.json` unless notes were filled.
5. Playback is `xdg-open` only.
6. Speech setup is CLI-only.
7. There is no function to re-apply a transcript onto a memo after the user has edited it.
8. Device discovery is filesystem-mount based and depends on firmware that still exposes USB storage.

When improving the product, add or split functions in this catalog first, then change CLI, GUI, and library to match.
