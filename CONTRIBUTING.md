# Contributing

Thanks for helping improve Plaud Decode. Issues and pull requests are welcome.

## Ways to contribute

- Report a firmware, mount path, or `.ASR` layout that the tools do not yet handle
- Keep official device specs and USB policy linked to [plaud.ai](https://www.plaud.ai/) and [support.plaud.ai](https://support.plaud.ai/)
- Improve device discovery on Linux, macOS, or other desktops
- Tighten the CLI, GUI, archive format, or documentation
- Add tests that run without a physical recorder attached
- Update [`specs/`](specs/README.md) when a function is added, split, or changed

Please keep recordings, serial numbers, and personal memos out of issues and pull requests.

## Development

```bash
git clone git@github.com:frett27/plaud-decode.git
cd plaud-decode
./check.sh
cargo test
cargo run -- --help
cargo run -- gui
cargo run -- speech setup
cargo run -- transcribe --help
cargo run -- transcript --help
cargo run -- timeline --help
cargo run -- --mcp
```

GUI checks use the embedded MCP. See [`.cursor/skills/test-plaud-gui/SKILL.md`](.cursor/skills/test-plaud-gui/SKILL.md).

CLI-only build:

```bash
cargo test --no-default-features
cargo build --release --no-default-features
```

## Pull requests

1. Fork the repository and create a branch from `main`.
2. Keep changes focused.
3. Run `./check.sh` and fix every reported QA failure.
4. Describe the user-facing effect in the pull request.

By contributing, you agree that your work is licensed under the MIT License.
