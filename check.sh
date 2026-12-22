#!/usr/bin/env bash
# Local QA gate for Plaud Decode. Run this before every publication.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"

step() {
  printf '\n== %s ==\n' "$1"
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "missing required command: $1" >&2
    exit 1
  fi
}

need cargo
need rustc

echo "Plaud Decode QA"
echo "repo: $ROOT"
echo "rustc: $(rustc --version)"
echo "cargo: $(cargo --version)"

step "Format"
cargo fmt --check

step "Clippy"
cargo clippy --all-targets --all-features -- -D warnings

step "Tests"
cargo test --all-features

step "CLI-only tests"
cargo test --no-default-features

step "CLI-only release build"
cargo build --release --no-default-features

step "GUI release build"
cargo build --release --all-features

printf '\nQA passed\n'
