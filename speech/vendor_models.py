#!/usr/bin/env python3
"""Copy or hardlink already-downloaded speech models into the project."""

from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path

WHISPER_REPOS = {
    "tiny": "models--Systran--faster-whisper-tiny",
    "base": "models--Systran--faster-whisper-base",
    "small": "models--Systran--faster-whisper-small",
    "medium": "models--Systran--faster-whisper-medium",
    "large-v3": "models--Systran--faster-whisper-large-v3",
    "large-v3-turbo": "models--mobiuslabsgmbh--faster-whisper-large-v3-turbo",
}


def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


def hf_hub() -> Path:
    if os.environ.get("HF_HOME"):
        return Path(os.environ["HF_HOME"]) / "hub"
    return Path.home() / ".cache" / "huggingface" / "hub"


def snapshot_dir(repo_dir: Path) -> Path | None:
    snapshots = repo_dir / "snapshots"
    if not snapshots.is_dir():
        return None
    ref = repo_dir / "refs" / "main"
    if ref.is_file():
        candidate = snapshots / ref.read_text(encoding="utf-8").strip()
        if candidate.is_dir():
            return candidate
    dirs = sorted(path for path in snapshots.iterdir() if path.is_dir())
    return dirs[-1] if dirs else None


def is_complete_whisper(path: Path) -> bool:
    return (path / "model.bin").is_file() and (path / "config.json").is_file()


def link_or_copy_file(src: Path, dst: Path) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    real = src.resolve()
    if dst.exists() or dst.is_symlink():
        dst.unlink()
    try:
        os.link(real, dst)
    except OSError:
        shutil.copy2(real, dst)


def link_or_copy(src: Path, dst: Path) -> None:
    if dst.exists() or dst.is_symlink():
        if dst.is_dir() and not dst.is_symlink():
            shutil.rmtree(dst)
        else:
            dst.unlink()
    if src.is_dir():
        dst.mkdir(parents=True, exist_ok=True)
        for item in src.iterdir():
            if item.is_file() or item.is_symlink():
                link_or_copy_file(item, dst / item.name)
    else:
        link_or_copy_file(src, dst)


def vendor_whisper(dest_root: Path) -> list[str]:
    vendored = []
    hub = hf_hub()
    for name, repo in WHISPER_REPOS.items():
        snapshot = snapshot_dir(hub / repo)
        if snapshot is None or not is_complete_whisper(snapshot):
            continue
        target = dest_root / name
        if is_complete_whisper(target):
            vendored.append(name)
            continue
        log(f"vendoring {name} from {snapshot}")
        link_or_copy(snapshot, target)
        vendored.append(name)
    return vendored


def vendor_resemblyzer(dest_root: Path) -> bool:
    target = dest_root / "resemblyzer" / "pretrained.pt"
    if target.is_file():
        return True
    candidates = [
        Path(sys.prefix) / "lib",
        Path(__file__).resolve().parent / "venv" / "lib",
    ]
    for root in candidates:
        if not root.exists():
            continue
        for weight in root.glob("python*/site-packages/resemblyzer/pretrained.pt"):
            log(f"vendoring resemblyzer from {weight}")
            link_or_copy(weight, target)
            return True
    return False


def vendor_models(dest_root: Path | None = None) -> Path:
    dest = dest_root or Path(__file__).resolve().parent / "models"
    dest.mkdir(parents=True, exist_ok=True)
    whisper = vendor_whisper(dest)
    speaker = vendor_resemblyzer(dest)
    log(
        "local models: "
        + (", ".join(whisper) if whisper else "none")
        + ("; resemblyzer" if speaker else "")
    )
    return dest


def main() -> int:
    dest = Path(sys.argv[1]) if len(sys.argv) > 1 else None
    vendor_models(dest)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
