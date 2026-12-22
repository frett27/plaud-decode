---
name: check-qa
description: Run Plaud Decode QA before publication. Use when publishing, releasing, pushing to main, opening a pull request, checking CI, or when the user asks to check QA, run check.sh, or verify a publication.
---

# Check QA before publication

Run this skill before every publication: pull request, push to `main`, release, or Pages deploy.

Do not read, copy, screenshot, or test against personal recordings, memos, transcripts, serial numbers, or `~/Documents/PlaudArchive`. Use fixtures, temp archives, or `--archive` paths created for the check.

## Required check

From the repository root:

```bash
./check.sh
```

`check.sh` is the QA gate. It runs the same quality bar as GitHub CI, plus the CLI-only tests and a GUI release build:

1. `cargo fmt --check`
2. `cargo clippy --all-targets --all-features -- -D warnings`
3. `cargo test --all-features`
4. `cargo test --no-default-features`
5. `cargo build --release --no-default-features`
6. `cargo build --release --all-features`

If `check.sh` fails, stop. Fix the reported step, then run `./check.sh` again. Do not publish on a failed QA run.

## After the local check

1. Confirm the working tree does not include recordings, transcripts, memos, serial numbers, or secrets.
2. If the change touches the desktop GUI, follow [test-plaud-gui](../test-plaud-gui/SKILL.md) against a fixture archive, never the personal archive.
3. If the change adds or splits a product function, confirm [`specs/`](../../../specs/README.md) was updated.
4. After a push or pull request, inspect GitHub CI:

```bash
gh run list --limit 5
gh run view --log-failed
```

Publication is ready only when `./check.sh` passed and the matching CI run is green.

## Report

```markdown
## QA
- check.sh: pass | fail
- Failed step: none | format | clippy | tests | CLI-only tests | CLI-only build | GUI build
- GitHub CI: green | red | not run
- Personal data: none used
```
