# Function model

Plaud Decode turns a USB-visible Plaud Note recording into a local archive item: playable audio, optional transcript, speaker labels, and a structured memo.

This document is the consolidated function model. Implementation names are given so a change can be traced from function to code.

## 1. Context

**Actor:** the owner of the recordings, working locally.

**External systems:**

- Plaud Note USB volume, when firmware still exposes mass storage
- Local filesystem archive
- `ffmpeg`, in-process Whisper transcription, optional resume API (local Ollama or any OpenAI-compatible endpoint)
- Desktop audio player through `ffplay`, `mpv`, `vlc`, or `xdg-open`

**Out of scope:** Plaud cloud, Bluetooth/Wi-Fi transfer, `PLAUD.AI` decryption, firmware V2.1+ USB restore.

**Default archive:** `~/Documents/PlaudArchive`  
**Default local data:** `~/.local/share/plaud-decode`  
**Speech home:** `{data_dir}/speech`, unless `PLAUD_SPEECH_HOME` is set.  
**Default transcriptions:** next to each archived recording.  
**Preferences file:** `~/.config/plaud-decode/preferences.json` unless `PLAUD_PREFS_PATH` is set.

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
  archive.sqlite
  device.json
  recordings/{notes\|calls}/YYYY/MM/DD/<id>/
    source.asr
    audio.ogg
    transcript.json    # after speech
    transcript.md      # after speech
    timeline.json      # after the first mark
    meta.json
    memo.md
```

| Entity | Fields |
| --- | --- |
| `Memo` | title, topic, tags, people, project, summary, notes, status (`inbox`/`reviewed`/`archived`) |
| `ArchivedRecording` | id, kind, started_at, duration, frames, size, sha256, source_name, device_serial, relative_dir, archived_at, memo |
| `Catalog` | version, updated_at, recordings |
| `Transcript` | language, model, speakers, words, segments, text, summary |
| `TranscriptSegment` | start, end, text, speaker |
| `TranscriptWord` | start, end, text, speaker |
| `Timeline` | recording_id, markers |
| `TimelineMarker` | id, at, optional end, kind (`decision`/`exchange`/`status`), title, note, state (`open`/`done`), optional speaker |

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

#### F-DEV-05 Delete recording from volume
- **Purpose:** remove one `.ASR` file from the USB volume.
- **Inputs:** `DeviceInfo`, `DeviceRecording`.
- **Outputs:** the file is gone; an empty date folder under `NOTES/` or `CALLS/` is removed.
- **Rules:** the path must resolve under this mount’s `NOTES/` or `CALLS/` and end in `.ASR`. `MODEL.txt`, `NOTES/`, and `CALLS/` stay in place.
- **Errors:** `UnsafeDevicePath`.
- **Impl:** `device::delete_recording`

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

#### F-AUD-05 Play time range
- **Purpose:** play `audio.ogg`, optionally limited to a start/end clip.
- **Inputs:** audio path, optional start and end seconds.
- **Outputs:** local playback process.
- **Rules:** prefer `ffplay`, then `mpv`, then `vlc`; pad short clips so a word remains audible; stop any previous clip first.
- **Impl:** `playback::ClipPlayer`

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
- **Match fields:** id, title, topic, project, summary, notes, kind, status, tags, people. Ranked search uses F-ARC-11.
- **Impl:** `ArchivedRecording::matches_query`, `Archive::search_index`

#### F-ARC-07 Update memo
- **Purpose:** replace memo fields and rewrite `meta.json`, `memo.md`, `catalog.json`.
- **Inputs:** id + `Memo`.
- **Outputs:** updated `ArchivedRecording`.
- **Impl:** `Archive::update_memo`

#### F-ARC-08 Resolve artifact paths
- **Purpose:** locate `audio.ogg`, recording dir, transcript files.
- **Rules:** if a transcriptions folder is configured, new transcripts are written under `{transcripts_dir}/{id}/`. Existing files next to the recording still resolve.
- **Impl:** `Archive::audio_path`, `recording_dir_for`, `transcript_json_path`, `transcript_markdown_path`, `transcript_write_dir`

#### F-ARC-09 Remove archived recordings from device
- **Purpose:** free space on the Note after recordings have been imported.
- **Inputs:** `Archive`, `DeviceInfo`, `DeviceRecording[]`.
- **Outputs:** `DeviceClearReport` (`removed`, `kept_unarchived`, `failed`).
- **Rules:**
  - delete a device file only when the catalog still has that id
  - require the local `source.asr` copy
  - require the device SHA-256 to match the archived hash
  - leave unarchived recordings on the device
  - never delete the local archive copy
- **Composes:** F-DEV-05, F-AUD-03, F-ARC-04
- **Impl:** `Archive::remove_archived_from_device`

#### F-ARC-10 Load / save timeline
- **Purpose:** persist decision, exchange, and status marks for one archived recording.
- **Inputs:** archive id, `Timeline`.
- **Outputs:** `timeline.json`, updated `memo.md`.
- **Rules:** marks sort by time; empty titles fall back to the mark kind; saving a timeline rewrites the memo Timeline section.
- **Impl:** `timeline::load_archived_timeline`, `timeline::save_timeline`

#### F-ARC-11 Index archive for search
- **Purpose:** keep a SQLite database in the archive folder that lists conversations and ranks search hits.
- **Inputs:** `Archive`.
- **Outputs:** `archive.sqlite` with document rows, FTS5, and TF-IDF term tables.
- **Rules:** rebuild when the catalog length and index length differ; upsert after import, memo save, transcript save, and timeline save.
- **Impl:** `SearchIndex::rebuild`, `SearchIndex::search`, `Archive::ensure_index`

### 3.4 Speech

#### F-SPH-01 Setup speech environment
- **Purpose:** create the local speech home and vendor already-downloaded Whisper models.
- **Inputs:** optional `PLAUD_SPEECH_HOME`, `PLAUD_MODEL_DIR`.
- **Outputs:** speech home path.
- **Rules:** require `ffmpeg`; hardlink or copy local CTranslate2 models; do not create a Python environment.
- **Impl:** `speech::setup_speech`

#### F-SPH-02 Ensure speech ready
- **Purpose:** require `ffmpeg` and refresh vendored local models when they are already on disk.
- **Errors:** `ffmpeg` missing.
- **Impl:** `speech::ensure_speech_ready`

#### F-SPH-03 Transcribe archived recording
- **Purpose:** produce transcript, speakers, and optional resume for one archive id.
- **Inputs:** archive, id, `TranscribeOptions` (`model`, `language`, `diarize`, `summarize`, `force`).
- **Outputs:** updated recording + `Transcript`.
- **Rules:**
  - requires F-SPH-02
  - if `transcript.json` exists and `force` is false, return the existing transcript and do not rewrite the memo
  - otherwise transcribe `audio.ogg` in process
  - write `transcript.json` (including word timestamps) and `transcript.md`
  - fill memo summary if empty, notes if empty, people if empty
- **Impl:** `speech::transcribe_archived`

#### F-SPH-04 Convert audio
- **Purpose:** convert archive audio to 16 kHz mono WAV.
- **Impl:** `speech_engine::convert_to_wav`

#### F-SPH-05 Whisper decode
- **Purpose:** transcribe WAV with the in-process CTranslate2 Whisper runtime, word timestamps, language hint or locale fallback.
- **Rules:** prefer CUDA when the runtime was built with it; fall back to CPU if CUDA is unavailable.
- **Impl:** `speech_engine::transcribe_samples`

#### F-SPH-06 Cluster speakers
- **Purpose:** label words as `Speaker 1`, `Speaker 2`, …
- **Rules:** sliding-window spectral embeddings, cosine clustering; if too few voiced windows exist, keep one speaker.
- **Impl:** `speech_engine::diarize_words`

#### F-SPH-07 Write resume
- **Purpose:** ask the configured resume API for a short resume in the transcript language.
- **Inputs:** transcript text, `ResumeConfig` (`provider`, `base_url`, `model`, optional `api_key`).
- **Rules:** default provider is local Ollama `qwen3.5:4b`; `openai` uses Chat Completions so any compatible server can be plugged in; `cursor` uses the local `agent` CLI in ask mode. Cursor authentication is the signed-in local account or a user API key in `CURSOR_API_KEY`. Environment overrides are `PLAUD_RESUME_*`, plus legacy `PLAUD_OLLAMA_HOST` / `PLAUD_OLLAMA_MODEL`.
- **Impl:** `resume::summarize_transcript`

#### F-SPH-12 Synthesize memo fields
- **Purpose:** ask the configured AI API for topic, project, and tags from the conversation.
- **Inputs:** transcript text, current memo, `ResumeConfig`.
- **Outputs:** `MemoSynthesis`.
- **Rules:** fill empty topic, project, and tags after transcription; GUI **Synthesize with AI** rewrites those fields.
- **Impl:** `resume::synthesize_conversation`, `resume::apply_synthesis`

#### F-SPH-08 Apply transcript to memo
- **Purpose:** copy speech results into empty memo fields only.
- **Impl:** `speech::apply_transcript_to_memo`

#### F-SPH-09 Normalize transcript
- **Purpose:** keep word timings, sentence text, speakers, and dialogue text consistent.
- **Inputs:** `Transcript`.
- **Rules:** if `words` is missing, interpolate timings from each sentence; rebuild `text` from segments.
- **Impl:** `Transcript::normalize`

#### F-SPH-10 Save edited transcript
- **Purpose:** persist a corrected transcript into the archive.
- **Inputs:** archive id, edited `Transcript`.
- **Outputs:** `transcript.json` and timed `transcript.md`.
- **Impl:** `speech::save_transcript`

#### F-SPH-11 Consolidate transcript into memo
- **Purpose:** archive the cleaned dialogue as the memo notes.
- **Inputs:** archive id, edited `Transcript`.
- **Rules:** save the transcript first; copy dialogue into notes; fill people if empty; move `inbox` to `reviewed`.
- **Impl:** `speech::consolidate_transcript_into_memo`

### 3.5 CLI

Global inputs: `--archive`, `--data-dir`, `--transcripts`, `--device`, `--mcp`. No subcommand means F-GUI-01. `--mcp` starts the embedded GUI debug MCP server and skips the other commands.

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
| F-CLI-10 | `transcript <id>` | F-ARC-05, F-SPH-09 |
| F-CLI-11 | `prefs` / `prefs set` | F-PREF-01, F-PREF-02 |
| F-CLI-12 | `clear [--id] --yes` | F-DEV-04, F-ARC-09 |
| F-CLI-13 | `--mcp` | GUI debug socket, archive search and retrieve |
| F-CLI-14 | `timeline <id> [--add]` | F-ARC-05, F-ARC-10 |
| F-CLI-15 | `index` / `search` | F-ARC-11 |

### 3.6 GUI

#### F-GUI-01 Open desktop app
- **Purpose:** show device, archive, recording, and memo panes.
- **Rules:**
  - the top bar switches the three perspectives: On device, Archive, and History
  - the recording pane opens on **Processed**, which shows archive and pipeline status
  - the recording pane **Collected** tab shows timeline and transcript
  - the memo pane opens on **Memo**, which shows the filed memo
  - the memo pane **Synthesis** tab shows summary, topic, project, and tags
- **Impl:** `gui::run`

#### F-GUI-02 Refresh
- **Purpose:** reload catalog and device recordings.
- **Composes:** F-ARC-04, F-DEV-01/02, F-DEV-04

#### F-GUI-03 Import selected / import all
- **Purpose:** background import of one or all device recordings.
- **Composes:** F-ARC-02

#### F-GUI-04 Play audio
- **Purpose:** play the full `audio.ogg` through F-AUD-05.
- **Rule:** recording must already be archived.

#### F-GUI-05 Transcribe selected
- **Purpose:** background F-SPH-03 with default options.
- **Rule:** recording must already be archived.

#### F-GUI-06 Edit and save memo
- **Purpose:** edit draft fields and persist with F-ARC-07.
- **Rules:**
  - memo editing is enabled only after import
  - **Memo** holds title, status, people, tags, and notes
  - **Synthesis** holds summary, topic, project, tags, and **Synthesize with AI**

#### F-GUI-07 Search library
- **Purpose:** filter device list or archive list.
- **Device filter:** id, kind, default title.
- **Archive filter:** F-ARC-06.

#### F-GUI-08 Master transcript
- **Purpose:** show timed sentences and words, edit speaker and text, play the original time frame, save, and consolidate.
- **Composes:** F-SPH-09, F-SPH-10, F-SPH-11, F-AUD-05
- **Rules:**
  - available after the recording is archived and `transcript.json` exists
  - shown on the recording pane **Collected** tab, with the timeline

#### F-GUI-09 Play transcript clip
- **Purpose:** play the original audio for one sentence or one word.
- **Composes:** F-AUD-05

#### F-GUI-10 Preferences
- **Purpose:** show and save the interface language, folders for local data, archives, and transcriptions, plus the AI API.
- **Composes:** F-PREF-01, F-PREF-02, F-ARC-01
- **Rule:** existing files stay in their current folders; later imports and transcripts use the saved paths. The interface language is System, English, or French. The AI API can use Ollama, any OpenAI-compatible API, or the local Cursor CLI. Cursor API access uses a user API key in `CURSOR_API_KEY`.

#### F-GUI-11 Clear archived recordings from device
- **Purpose:** delete imported notes and calls from the USB volume so the Note can record again.
- **Composes:** F-ARC-09
- **Rule:** confirmation is required; unarchived recordings stay on the device; local archive copies stay on the computer.

#### F-GUI-12 Timeline view
- **Purpose:** give a historical calendar of discussions, separate from operational archive and transcription work.
- **Composes:** F-ARC-04, F-ARC-06, F-ARC-10, F-SPH-09, F-AUD-05
- **Rules:**
  - the History tab shows a month calendar, the selected day, clock time, note titles, topics, and the time distance between notes
  - History first shows every note on a linear visual timeline
  - project and topic filters then keep only those notes on the same timeline, with dates and time distance
  - search on History finds discussions by topic, title, people, tags, summary, and notes
  - selecting a note opens its historical notes; speaker-exchange marks stay on the recording Collected tab
  - available after import

### 3.7 Preferences

#### F-PREF-01 Load preferences
- **Purpose:** read saved folders, interface language, and resume API settings, or fall back to defaults.
- **Outputs:** `Preferences` (`data_dir`, `archive_dir`, optional `transcripts_dir`, `resume`, `language`).
- **Impl:** `Preferences::load`, `Preferences::effective`

#### F-PREF-02 Save preferences
- **Purpose:** persist the chosen folders, interface language, and resume API settings.
- **Impl:** `Preferences::save`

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
    -> F-GUI-08 Master transcript
         -> F-GUI-09 Play sentence or word clip
         -> F-SPH-10 Save edited transcript
         -> F-SPH-11 Consolidate transcript into memo
    -> F-GUI-04 Play / F-CLI-06 or F-GUI-06 Edit memo
    -> F-ARC-09 Remove archived recordings from device
```

Decode-only path:

```text
F-AUD-03 -> F-AUD-04
```

## 5. Invariants

1. USB `.ASR` dumps are the only accepted device audio. `PLAUD.AI` files are left untouched.
2. Import is idempotent by id and by SHA-256.
3. Archive writes stay under the chosen archive root, except transcripts when a separate transcriptions folder is configured. Speech tools stay under the chosen local data folder.
4. Transcription is local. Setup vendors models already on disk; transcription does not upload audio. A resume may send transcript text to the API configured in Preferences.
5. Automatic transcript application never overwrites a non-empty summary, notes, or people list. Explicit consolidation writes the cleaned dialogue into notes.
6. Re-running transcribe without `--force` reuses `transcript.json` and does not refresh the memo.
7. GUI long work runs off the UI thread; the window stays busy until import, transcription, or device clear finishes.
8. Serial numbers and recording content are operational data, not spec examples.
9. Device deletion is allowed only for recordings that already have a matching local archive copy.

## 6. Surfaces to code map

| Function | CLI | GUI | Library |
| --- | --- | --- | --- |
| Discover / list | `scan`, `list` | Refresh, On device | `discover_*`, `list_recordings` |
| Decode | `decode` | Import path | `decode_asr_file`, `write_ogg_opus` |
| Import | `import` | Import & decode, Import all | `Archive::import_recording` |
| Clear device | `clear --yes` | Clear archived, Remove from device | `Archive::remove_archived_from_device` |
| Search | `catalog --query`, `search`, `index` | search box | `Archive::search_index` |
| Memo | `memo` | Save memo, Synthesize with AI | `Archive::update_memo` |
| Speech setup | `speech setup` | none | `setup_speech` |
| Transcribe | `transcribe` | Transcribe / Transcribe & resume | `transcribe_archived` |
| Timed transcript | `transcript` | Transcript mastering | `load_archived_transcript`, `save_transcript` |
| Timeline | `timeline` | Timeline tab, mark buttons | `load_archived_timeline`, `save_timeline` |
| Preferences | `prefs`, `prefs set`, `prefs set --language` | File → Preferences | `Preferences::load`, `Preferences::save` |
| AI API | `prefs set --resume-provider`, `--connect-cursor`, `CURSOR_API_KEY` | Preferences → AI API | `resume::summarize_transcript` |
| Archive MCP | `--mcp` | none | `archive_search`, `archive_get`, `archive_get_notes` |

## 7. Modeling gaps

These are current limits, useful as the next function-model improvements:

1. Import does not offer an automatic transcribe step.
2. GUI transcription cannot choose model, language, diarization, or force.
3. Speakers can be edited on each sentence; there is no bulk rename of `Speaker N` to a person.
4. Ranked archive search reads transcripts and timeline marks from `archive.sqlite`.
5. Speech setup is CLI-only.
6. Device discovery is filesystem-mount based and depends on firmware that still exposes USB storage.
7. Word timings on older transcripts are interpolated from sentence spans until the recording is transcribed again.

When improving the product, add or split functions in this catalog first, then change CLI, GUI, and library to match.
