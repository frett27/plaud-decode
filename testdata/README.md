Synthetic `.ASR` fixture: three 80-byte frames with TOC `0xB8`.

```bash
cargo run -- decode testdata/sample.asr -o /tmp/sample.ogg
```

The packets are placeholders, so the Ogg file is valid but silent. Real speech comes from a mounted Plaud Note.
