#!/usr/bin/env python3
"""Local Whisper transcription, speaker clustering, and optional Ollama summary."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
import warnings
from pathlib import Path

warnings.filterwarnings("ignore", message="pkg_resources is deprecated")


def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


def cuda_library_dirs() -> list[str]:
    dirs: list[str] = []
    here = Path(__file__).resolve().parent
    site_roots = [
        here / "venv" / "lib",
        Path(sys.prefix) / "lib",
    ]
    for root in site_roots:
        if not root.exists():
            continue
        for nvidia in root.glob("python*/site-packages/nvidia"):
            for lib in nvidia.glob("**/lib"):
                if lib.is_dir():
                    dirs.append(str(lib))
    for extra in (
        "/usr/local/lib/ollama/cuda_v12",
        "/usr/local/cuda/lib64",
        "/usr/lib/x86_64-linux-gnu",
    ):
        if Path(extra).is_dir():
            dirs.append(extra)
    return dirs


def ensure_cuda_library_path() -> None:
    if os.environ.get("PLAUD_CUDA_LIBS_READY") == "1":
        return
    dirs = cuda_library_dirs()
    current = os.environ.get("LD_LIBRARY_PATH", "")
    merged = ":".join([*dirs, current] if current else dirs)
    env = os.environ.copy()
    env["LD_LIBRARY_PATH"] = merged
    env["PLAUD_CUDA_LIBS_READY"] = "1"
    os.execve(sys.executable, [sys.executable, *sys.argv], env)


def convert_to_wav(src: Path, dst: Path) -> None:
    cmd = [
        "ffmpeg",
        "-y",
        "-i",
        str(src),
        "-ar",
        "16000",
        "-ac",
        "1",
        "-c:a",
        "pcm_s16le",
        str(dst),
    ]
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def load_wav_mono(path: Path):
    import numpy as np
    import wave

    with wave.open(str(path), "rb") as handle:
        frames = handle.readframes(handle.getnframes())
        audio = np.frombuffer(frames, dtype=np.int16).astype(np.float32) / 32768.0
        rate = handle.getframerate()
    peak = float(np.max(np.abs(audio))) if audio.size else 0.0
    if 0.0 < peak < 0.15:
        audio = audio * (0.6 / peak)
        log(f"boosted quiet audio peak {peak:.3f} -> 0.600")
    return audio, rate


def pick_device(requested: str, model_name: str = "") -> tuple[str, str]:
    if requested == "cpu":
        return "cpu", "int8"
    try:
        import ctranslate2

        if requested in {"auto", "cuda"} and ctranslate2.get_cuda_device_count() > 0:
            # large/turbo models share a 6 GB laptop GPU with the desktop and Ollama
            if any(token in model_name for token in ("large", "turbo", "medium")):
                return "cuda", "int8"
            return "cuda", "float16"
    except Exception:
        pass
    if requested == "cuda":
        log("CUDA requested but unavailable; falling back to CPU")
    return "cpu", "int8"


def locale_language() -> str | None:
    for key in ("PLAUD_WHISPER_LANGUAGE", "LC_ALL", "LANG"):
        value = (os.environ.get(key) or "").strip()
        if not value:
            continue
        code = value.split(".")[0].split("_")[0].lower()
        if 2 <= len(code) <= 3 and code.isalpha():
            return code
    return None


def resolve_language(model, audio, requested: str | None) -> str | None:
    if requested:
        return requested
    try:
        detected = model.detect_language(audio)
        if isinstance(detected, tuple):
            language = detected[0]
            probability = float(detected[1]) if len(detected) > 1 else 0.0
        else:
            language, probability = detected, 0.0
        log(f"detected language {language} ({probability:.2f})")
        if probability >= 0.75:
            return language
    except Exception as err:
        log(f"language detection failed ({err})")
        language = None
    fallback = locale_language()
    if fallback:
        log(f"using locale language {fallback}")
        return fallback
    return language


def collect_words(model, audio, language: str | None):
    language = resolve_language(model, audio, language)
    segments_iter, info = model.transcribe(
        audio,
        language=language,
        vad_filter=False,
        beam_size=5,
        word_timestamps=True,
        condition_on_previous_text=False,
    )
    words = []
    for segment in segments_iter:
        if segment.words:
            for word in segment.words:
                text = (word.word or "").strip()
                if not text:
                    continue
                words.append(
                    {
                        "start": float(word.start),
                        "end": float(word.end),
                        "text": text,
                        "speaker": "Speaker 1",
                    }
                )
        else:
            text = (segment.text or "").strip()
            if text:
                words.append(
                    {
                        "start": float(segment.start),
                        "end": float(segment.end),
                        "text": text,
                        "speaker": "Speaker 1",
                    }
                )
        log(f"segment {segment.start:.1f}-{segment.end:.1f}s")
    language_out = language or getattr(info, "language", None) or "unknown"
    return words, language_out


MODEL_REPOS = {
    "tiny": "models--Systran--faster-whisper-tiny",
    "base": "models--Systran--faster-whisper-base",
    "small": "models--Systran--faster-whisper-small",
    "medium": "models--Systran--faster-whisper-medium",
    "large-v3": "models--Systran--faster-whisper-large-v3",
    "large-v3-turbo": "models--mobiuslabsgmbh--faster-whisper-large-v3-turbo",
}


def model_search_roots() -> list[Path]:
    roots: list[Path] = []
    if os.environ.get("PLAUD_MODEL_DIR"):
        roots.append(Path(os.environ["PLAUD_MODEL_DIR"]))
    here = Path(__file__).resolve().parent
    roots.extend(
        [
            here / "models",
            here.parent / "speech" / "models",
            Path.cwd() / "speech" / "models",
        ]
    )
    seen: list[Path] = []
    for root in roots:
        resolved = root.resolve() if root.exists() else root
        if resolved not in seen:
            seen.append(resolved)
    return seen


def hf_snapshot(repo_dir: Path) -> Path | None:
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


def resolve_model_path(model_name: str) -> str:
    explicit = Path(model_name)
    if explicit.is_dir() and (explicit / "model.bin").is_file():
        return str(explicit)

    for root in model_search_roots():
        candidate = root / model_name
        if (candidate / "model.bin").is_file():
            log(f"using local model {candidate}")
            return str(candidate)

    repo = MODEL_REPOS.get(model_name)
    if repo:
        hub = Path(os.environ.get("HF_HOME", Path.home() / ".cache" / "huggingface")) / "hub"
        snapshot = hf_snapshot(hub / repo)
        if snapshot and (snapshot / "model.bin").is_file():
            log(f"using cached model {snapshot}")
            return str(snapshot)

    log(f"local model {model_name} not found; Whisper may download it")
    return model_name


def load_whisper_model(model_name: str, device_name: str, compute_type: str):
    from faster_whisper import WhisperModel

    resolved = resolve_model_path(model_name)
    local_only = Path(resolved).is_dir()
    return WhisperModel(
        resolved,
        device=device_name,
        compute_type=compute_type,
        local_files_only=local_only,
    )


def transcribe_whisper_plain(wav_path: Path, model_name: str, device: str, language: str | None):
    audio, _rate = load_wav_mono(wav_path)
    device_name, compute_type = pick_device(device, model_name)
    try:
        model = load_whisper_model(model_name, device_name, compute_type)
        return collect_words_plain(model, audio, language)
    except Exception as err:
        if device_name != "cuda":
            raise
        log(f"CUDA transcription failed ({err}); retrying on CPU")
        model = load_whisper_model(model_name, "cpu", "int8")
        return collect_words_plain(model, audio, language)


def collect_words_plain(model, audio, language: str | None):
    language = resolve_language(model, audio, language)
    segments_iter, info = model.transcribe(
        audio,
        language=language,
        vad_filter=False,
        beam_size=5,
        word_timestamps=False,
        condition_on_previous_text=False,
    )
    words = []
    for segment in segments_iter:
        text = (segment.text or "").strip()
        if not text:
            continue
        words.append(
            {
                "start": float(segment.start),
                "end": float(segment.end),
                "text": text,
                "speaker": "Speaker 1",
            }
        )
        log(f"segment {segment.start:.1f}-{segment.end:.1f}s")
    language_out = language or getattr(info, "language", None) or "unknown"
    return words, language_out


def transcribe_whisper(wav_path: Path, model_name: str, device: str, language: str | None):
    audio, _rate = load_wav_mono(wav_path)
    device_name, compute_type = pick_device(device, model_name)
    try:
        log(f"loading whisper model {model_name} on {device_name} ({compute_type})")
        model = load_whisper_model(model_name, device_name, compute_type)
        return collect_words(model, audio, language)
    except Exception as err:
        if device_name == "cuda" and compute_type != "int8":
            log(f"CUDA {compute_type} failed ({err}); retrying CUDA int8")
            try:
                model = load_whisper_model(model_name, "cuda", "int8")
                return collect_words(model, audio, language)
            except Exception as err_int8:
                err = err_int8
        if device_name == "cuda":
            log(f"CUDA transcription failed ({err}); retrying on CPU")
            model = load_whisper_model(model_name, "cpu", "int8")
            return collect_words(model, audio, language)
        raise


def cosine_distance(a, b) -> float:
    import numpy as np

    denom = float(np.linalg.norm(a) * np.linalg.norm(b))
    if denom == 0:
        return 1.0
    return 1.0 - float(np.dot(a, b) / denom)


def cluster_embeddings(embeddings, threshold: float = 0.42):
    labels = [-1] * len(embeddings)
    centroids = []
    counts = []
    for index, embedding in enumerate(embeddings):
        best = None
        best_dist = threshold
        for cluster_id, centroid in enumerate(centroids):
            dist = cosine_distance(embedding, centroid)
            if dist < best_dist:
                best = cluster_id
                best_dist = dist
        if best is None:
            labels[index] = len(centroids)
            centroids.append(embedding.copy())
            counts.append(1)
        else:
            labels[index] = best
            counts[best] += 1
            centroids[best] = centroids[best] + (embedding - centroids[best]) / counts[best]
    return labels


def diarize_words(wav_path: Path, words: list[dict]) -> tuple[list[dict], list[str]]:
    if not words:
        return [], ["Speaker 1"]
    try:
        import numpy as np
        import torch
        from resemblyzer import VoiceEncoder

        original_load = torch.load

        def _torch_load(*args, **kwargs):
            kwargs.setdefault("weights_only", False)
            return original_load(*args, **kwargs)

        torch.load = _torch_load
        encoder = VoiceEncoder()
    except Exception as err:
        log(f"speaker model unavailable ({err}); keeping a single speaker")
        segments = words_to_segments(words)
        return segments, ["Speaker 1"]

    audio, rate = load_wav_mono(wav_path)
    window = int(2.0 * rate)
    hop = int(1.0 * rate)
    embeddings = []
    spans = []
    energy_floor = 0.01
    for start in range(0, max(1, len(audio) - window // 3), hop):
        clip = audio[start : start + window]
        if clip.size < int(0.4 * rate):
            continue
        if float(np.sqrt(np.mean(clip * clip))) < energy_floor:
            continue
        embeddings.append(encoder.embed_utterance(clip))
        spans.append((start / rate, (start + len(clip)) / rate))

    if len(embeddings) < 2:
        segments = words_to_segments(words)
        return segments, ["Speaker 1"]

    labels = cluster_embeddings(embeddings)
    mapping: dict[int, str] = {}
    next_speaker = 1
    for cluster_id in labels:
        if cluster_id not in mapping:
            mapping[cluster_id] = f"Speaker {next_speaker}"
            next_speaker += 1

    def speaker_at(moment: float) -> str:
        votes: dict[str, int] = {}
        for (start, end), cluster_id in zip(spans, labels):
            if start <= moment <= end:
                name = mapping[cluster_id]
                votes[name] = votes.get(name, 0) + 1
        if not votes:
            return "Speaker 1"
        return max(votes, key=votes.get)

    for word in words:
        mid = (word["start"] + word["end"]) / 2.0
        word["speaker"] = speaker_at(mid)

    segments = words_to_segments(words)
    speakers: list[str] = []
    for segment in segments:
        if segment["speaker"] not in speakers:
            speakers.append(segment["speaker"])
    return segments, speakers or ["Speaker 1"]


def words_to_segments(words: list[dict]) -> list[dict]:
    segments: list[dict] = []
    for word in words:
        speaker = word.get("speaker") or "Speaker 1"
        if segments and segments[-1]["speaker"] == speaker:
            segments[-1]["end"] = word["end"]
            segments[-1]["text"] = f"{segments[-1]['text']} {word['text']}".strip()
        else:
            segments.append(
                {
                    "start": word["start"],
                    "end": word["end"],
                    "text": word["text"],
                    "speaker": speaker,
                }
            )
    return segments


HALLUCINATION_MARKERS = (
    "sous-titres réalisés par la communauté d'amara.org",
    "sous-titres réalisés para la communauté d'amara.org",
    "sous-titrage st' 501",
    "thank you.",
)


def normalize_asr_text(text: str) -> str:
    cleaned = (
        text.lower()
        .replace("'", "'")
        .replace("'", "'")
        .replace("'", "'")
        .replace("…", "...")
        .replace(" .", ".")
        .replace(" ,", ",")
        .replace(" '", "'")
        .replace("' ", "'")
    )
    return " ".join(cleaned.split())


def is_hallucination(text: str) -> bool:
    cleaned = normalize_asr_text(text)
    if cleaned in {"...", "thank you.", "merci.", "merci"}:
        return True
    if "amara.org" in cleaned or "sous-titr" in cleaned or "st'501" in cleaned or "st' 501" in cleaned:
        return True
    return any(marker in cleaned for marker in HALLUCINATION_MARKERS)


def strip_hallucination_phrases(text: str) -> str:
    cleaned = text
    for phrase in (
        "Sous-titres réalisés par la communauté d'Amara.org",
        "Sous-titres réalisés para la communauté d'Amara.org",
        "Sous-titrage ST' 501",
        "Sous -titrage ST' 501",
        "Sous - titrage ST' 501",
    ):
        cleaned = cleaned.replace(phrase, " ")
        cleaned = cleaned.replace(phrase.lower(), " ")
    return " ".join(cleaned.split())


def drop_hallucinations(segments: list[dict], words: list[dict]) -> tuple[list[dict], list[dict]]:
    kept_segments = []
    for segment in segments:
        text = strip_hallucination_phrases(segment.get("text") or "")
        if not text or is_hallucination(text) or is_hallucination(segment.get("text") or ""):
            continue
        cleaned = dict(segment)
        cleaned["text"] = text
        kept_segments.append(cleaned)
    if not kept_segments:
        return [], []
    spans = [(segment["start"], segment["end"]) for segment in kept_segments]
    kept_words = [
        word
        for word in words
        if any(start - 0.05 <= ((word["start"] + word["end"]) / 2.0) <= end + 0.05 for start, end in spans)
        and not is_hallucination(word.get("text") or "")
        and "titr" not in (word.get("text") or "").lower()
        and "amara" not in (word.get("text") or "").lower()
    ]
    return kept_segments, kept_words


def render_transcript(segments: list[dict]) -> str:
    return "\n".join(
        f"{segment.get('speaker') or 'Speaker 1'}: {segment['text']}" for segment in segments
    )


def ollama_generate(prompt: str, model: str, host: str) -> str:
    payload = json.dumps(
        {
            "model": model,
            "prompt": prompt,
            "stream": False,
            "think": False,
            "options": {"temperature": 0.2, "num_predict": 400},
        }
    ).encode("utf-8")
    request = urllib.request.Request(
        host.rstrip("/") + "/api/generate",
        data=payload,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=300) as response:
        body = json.loads(response.read().decode("utf-8"))
    text = (body.get("response") or "").strip()
    if text:
        return text
    thinking = (body.get("thinking") or "").strip()
    if thinking:
        # Some local models put the only usable text in the thinking field.
        lines = [line.strip() for line in thinking.splitlines() if line.strip()]
        useful = [line for line in lines if not line.lower().startswith("thinking")]
        if useful:
            return "\n".join(useful[-12:])
    return ""


def chunk_transcript(transcript: str, limit: int = 6000) -> list[str]:
    text = transcript.strip()
    if len(text) <= limit:
        return [text]
    chunks = []
    current = []
    size = 0
    for line in text.splitlines():
        extra = len(line) + 1
        if current and size + extra > limit:
            chunks.append("\n".join(current))
            current = [line]
            size = extra
        else:
            current.append(line)
            size += extra
    if current:
        chunks.append("\n".join(current))
    return chunks


def fallback_summary(transcript: str) -> str:
    lines = [line.strip() for line in transcript.splitlines() if line.strip()]
    excerpt = " ".join(lines[:8])
    if len(excerpt) > 500:
        excerpt = excerpt[:497].rstrip() + "..."
    return excerpt


def summarize_with_ollama(transcript: str, language: str, model: str, host: str) -> str:
    chunks = chunk_transcript(transcript)
    partials = []
    for index, chunk in enumerate(chunks, start=1):
        prompt = (
            "Write a concise resume of this voice recording. "
            "Use the same language as the transcript. "
            "Include the purpose, key points, decisions, and action items. "
            "If several speakers are present, mention who said what when it matters. "
            "Keep it under 180 words. Do not invent facts. "
            "Reply with the resume only.\n\n"
            f"Language hint: {language}\n"
            f"Part {index} of {len(chunks)}\n\n"
            f"{chunk}"
        )
        text = ollama_generate(prompt, model, host)
        if text:
            partials.append(text)
    if not partials:
        raise RuntimeError("ollama returned an empty summary")
    if len(partials) == 1:
        return partials[0]
    joined = "\n\n".join(partials)
    prompt = (
        "Merge these partial resumes into one concise resume. "
        "Use the same language. Keep it under 180 words. "
        "Do not invent facts. Reply with the resume only.\n\n"
        f"{joined}"
    )
    merged = ollama_generate(prompt, model, host)
    return merged or joined


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--audio", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--model", default=os.environ.get("PLAUD_WHISPER_MODEL", "large-v3-turbo"))
    parser.add_argument("--device", default=os.environ.get("PLAUD_WHISPER_DEVICE", "auto"))
    parser.add_argument("--language", default=os.environ.get("PLAUD_WHISPER_LANGUAGE"))
    parser.add_argument("--diarize", action="store_true", default=True)
    parser.add_argument("--no-diarize", action="store_false", dest="diarize")
    parser.add_argument("--summarize", action="store_true")
    parser.add_argument(
        "--ollama-model",
        default=os.environ.get("PLAUD_OLLAMA_MODEL", "qwen3.5:4b"),
    )
    parser.add_argument(
        "--ollama-host",
        default=os.environ.get("PLAUD_OLLAMA_HOST", "http://127.0.0.1:11434"),
    )
    args = parser.parse_args()

    if not args.audio.exists():
        raise SystemExit(f"audio file not found: {args.audio}")

    with tempfile.TemporaryDirectory(prefix="plaud-speech-") as tmp:
        wav_path = Path(tmp) / "audio.wav"
        log(f"converting {args.audio} to 16 kHz wav")
        convert_to_wav(args.audio, wav_path)
        words, language = transcribe_whisper(
            wav_path, args.model, args.device, args.language
        )
        if not words:
            log("whisper returned no words; retrying without word timestamps")
            words, language = transcribe_whisper_plain(
                wav_path, args.model, args.device, args.language or locale_language()
            )
        speakers = ["Speaker 1"]
        if args.diarize:
            log("clustering speakers")
            segments, speakers = diarize_words(wav_path, words)
        else:
            segments = words_to_segments(words)
        segments, words = drop_hallucinations(segments, words)
        if not segments:
            log("only hallucinated subtitle credits were recognized")
        speakers = []
        for segment in segments:
            name = segment.get("speaker") or "Speaker 1"
            if name not in speakers:
                speakers.append(name)
        if not speakers:
            speakers = ["Speaker 1"]
        transcript = render_transcript(segments)
        summary = None

    result = {
        "language": language,
        "model": args.model,
        "speakers": speakers,
        "words": words,
        "segments": segments,
        "text": transcript,
        "summary": summary,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    log(f"wrote transcript {args.out} ({len(words)} words)")

    if args.summarize and transcript.strip():
        log(f"summarizing with ollama model {args.ollama_model}")
        try:
            summary = summarize_with_ollama(
                transcript, language, args.ollama_model, args.ollama_host
            )
        except Exception as err:
            log(f"summary failed ({err}); keeping the transcript and a short excerpt")
            summary = fallback_summary(transcript)
        result["summary"] = summary
        args.out.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        log(f"wrote summary to {args.out}")
    return 0


if __name__ == "__main__":
    ensure_cuda_library_path()
    raise SystemExit(main())
