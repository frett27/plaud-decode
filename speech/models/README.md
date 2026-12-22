# Local speech models

This folder holds Whisper CTranslate2 model binaries used by the Rust transcription engine.

The files are large, so they stay on disk and are not committed. `plaud speech setup` hardlinks or copies any models already present in the Hugging Face cache into:

- `speech/models/` in this repository
- the speech data directory used at runtime

Transcription loads these local folders first and does not download a model that is already vendored.

Expected layout:

```text
speech/models/
  tiny/
  small/
  medium/
  large-v3-turbo/
```

Each Whisper folder must contain `model.bin` and `config.json`.
