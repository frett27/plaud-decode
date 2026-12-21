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
from pathlib import Path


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
        "-af",
        "loudnorm=I=-16:TP=-1.5:LRA=11",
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
    return audio, rate


def pick_device(requested: str) -> tuple[str, str]:
    if requested == "cpu":
        return "cpu", "int8"
    try:
        import ctranslate2

        if requested in {"auto", "cuda"} and ctranslate2.get_cuda_device_count() > 0:
            return "cuda", "float16"
    except Exception:
        pass
    if requested == "cuda":
        log("CUDA requested but unavailable; falling back to CPU")
    return "cpu", "int8"


def collect_words(model, audio, language: str | None):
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


def transcribe_whisper(wav_path: Path, model_name: str, device: str, language: str | None):
    from faster_whisper import WhisperModel

    audio, _rate = load_wav_mono(wav_path)
    device_name, compute_type = pick_device(device)
    try:
        log(f"loading whisper model {model_name} on {device_name} ({compute_type})")
        model = WhisperModel(model_name, device=device_name, compute_type=compute_type)
        return collect_words(model, audio, language)
    except Exception as err:
        if device_name != "cuda":
            raise
        log(f"CUDA transcription failed ({err}); retrying on CPU")
        model = WhisperModel(model_name, device="cpu", compute_type="int8")
        return collect_words(model, audio, language)


def cosine_distance(a, b) -> float:
    import numpy as np

    denom = float(np.linalg.norm(a) * np.linalg.norm(b))
    if denom == 0:
        return 1.0
    return 1.0 - float(np.dot(a, b) / denom)


def cluster_embeddings(embeddings, threshold: float = 0.28):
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
    window = int(1.4 * rate)
    hop = int(0.7 * rate)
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


def render_transcript(segments: list[dict]) -> str:
    return "\n".join(
        f"{segment.get('speaker') or 'Speaker 1'}: {segment['text']}" for segment in segments
    )


def summarize_with_ollama(transcript: str, language: str, model: str, host: str) -> str:
    prompt = (
        "Write a concise resume of this voice recording. "
        "Use the same language as the transcript. "
        "Include the purpose, key points, decisions, and action items. "
        "If several speakers are present, mention who said what when it matters. "
        "Keep it under 180 words. Do not invent facts.\n\n"
        f"Language hint: {language}\n\n"
        f"{transcript}"
    )
    payload = json.dumps(
        {
            "model": model,
            "prompt": prompt,
            "stream": False,
        }
    ).encode("utf-8")
    request = urllib.request.Request(
        host.rstrip("/") + "/api/generate",
        data=payload,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=180) as response:
            body = json.loads(response.read().decode("utf-8"))
    except urllib.error.URLError as err:
        raise SystemExit(f"ollama summary failed: {err}") from err
    text = (body.get("response") or "").strip()
    if not text:
        raise SystemExit("ollama returned an empty summary")
    return text


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--audio", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--model", default=os.environ.get("PLAUD_WHISPER_MODEL", "small"))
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
        speakers = ["Speaker 1"]
        if args.diarize:
            log("clustering speakers")
            segments, speakers = diarize_words(wav_path, words)
        else:
            segments = words_to_segments(words)
        transcript = render_transcript(segments)
        summary = None
        if args.summarize and transcript.strip():
            log(f"summarizing with ollama model {args.ollama_model}")
            summary = summarize_with_ollama(
                transcript, language, args.ollama_model, args.ollama_host
            )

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
    log(f"wrote {args.out}")
    return 0


if __name__ == "__main__":
    ensure_cuda_library_path()
    raise SystemExit(main())
