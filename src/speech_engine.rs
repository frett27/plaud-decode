use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ct2rs::{ComputeType, Config, Device, Whisper, WhisperOptions};

use crate::error::{Error, Result};
use crate::speech::{Transcript, TranscriptSegment, TranscriptWord};

const SAMPLE_RATE: usize = 16_000;
const DEFAULT_SPEAKER: &str = "Speaker 1";

pub fn transcribe_audio(
    audio: &Path,
    model_name: &str,
    language: Option<&str>,
    diarize: bool,
    summarize: bool,
) -> Result<Transcript> {
    let model_dir = resolve_model_dir(model_name)?;
    ensure_preprocessor(&model_dir)?;

    let wav_path = std::env::temp_dir().join(format!(
        "plaud-speech-{}-{}.wav",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    convert_to_wav(audio, &wav_path)?;
    let samples = load_wav_mono(&wav_path)?;
    let language = language
        .map(str::to_string)
        .or_else(locale_language)
        .filter(|code| !code.is_empty());

    eprintln!(
        "loading whisper model {} from {}",
        model_name,
        model_dir.display()
    );
    let (mut words, language_out) = transcribe_samples(&model_dir, &samples, language.as_deref())?;

    let mut segments = if diarize {
        eprintln!("clustering speakers");
        diarize_words(&samples, &mut words)
    } else {
        words_to_segments(&words)
    };
    let (kept_segments, kept_words) = drop_hallucinations(&segments, &words);
    segments = kept_segments;
    words = kept_words;
    if segments.is_empty() {
        eprintln!("only hallucinated subtitle credits were recognized");
    }

    let mut speakers = Vec::new();
    for segment in &segments {
        if !speakers.iter().any(|name| name == &segment.speaker) {
            speakers.push(segment.speaker.clone());
        }
    }
    if speakers.is_empty() {
        speakers.push(DEFAULT_SPEAKER.into());
    }

    let mut transcript = Transcript {
        language: language_out,
        model: model_name.to_string(),
        speakers,
        words,
        segments,
        text: String::new(),
        summary: None,
    };
    transcript.normalize();

    if summarize && !transcript.text.trim().is_empty() {
        let ollama_model =
            std::env::var("PLAUD_OLLAMA_MODEL").unwrap_or_else(|_| "qwen3.5:4b".into());
        let ollama_host =
            std::env::var("PLAUD_OLLAMA_HOST").unwrap_or_else(|_| "http://127.0.0.1:11434".into());
        eprintln!("summarizing with ollama model {ollama_model}");
        transcript.summary = Some(
            match summarize_with_ollama(
                &transcript.text,
                &transcript.language,
                &ollama_model,
                &ollama_host,
            ) {
                Ok(summary) => summary,
                Err(err) => {
                    eprintln!("summary failed ({err}); keeping the transcript and a short excerpt");
                    fallback_summary(&transcript.text)
                }
            },
        );
    }

    let _ = fs::remove_file(&wav_path);
    Ok(transcript)
}

pub fn resolve_model_dir(model_name: &str) -> Result<PathBuf> {
    let explicit = PathBuf::from(model_name);
    if explicit.is_dir() && explicit.join("model.bin").is_file() {
        return Ok(explicit);
    }

    for root in model_search_roots() {
        let candidate = root.join(model_name);
        if candidate.join("model.bin").is_file() {
            return Ok(candidate);
        }
    }

    if let Some(repo) = model_repo(model_name) {
        if let Some(snapshot) = hf_snapshot(&hf_hub().join(repo)) {
            if snapshot.join("model.bin").is_file() {
                return Ok(snapshot);
            }
        }
    }

    Err(Error::Message(format!(
        "local Whisper model {model_name} was not found; run `plaud speech setup` after placing the CTranslate2 model files on disk"
    )))
}

pub fn model_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(dir) = std::env::var("PLAUD_MODEL_DIR") {
        roots.push(PathBuf::from(dir));
    }
    roots.push(crate::speech::speech_home().join("models"));
    roots.push(PathBuf::from("speech/models"));
    if let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") {
        roots.push(PathBuf::from(dir).join("speech/models"));
    }
    roots
}

pub fn vendor_local_models(dest_root: &Path) -> Result<Vec<String>> {
    fs::create_dir_all(dest_root)?;
    let mut vendored = Vec::new();
    for name in [
        "tiny",
        "base",
        "small",
        "medium",
        "large-v3",
        "large-v3-turbo",
    ] {
        let target = dest_root.join(name);
        if target.join("model.bin").is_file() {
            ensure_preprocessor(&target)?;
            vendored.push(name.to_string());
            continue;
        }
        let Some(repo) = model_repo(name) else {
            continue;
        };
        let Some(snapshot) = hf_snapshot(&hf_hub().join(repo)) else {
            continue;
        };
        if !snapshot.join("model.bin").is_file() {
            continue;
        }
        eprintln!("vendoring {name} from {}", snapshot.display());
        link_or_copy_dir(&snapshot, &target)?;
        ensure_preprocessor(&target)?;
        vendored.push(name.to_string());
    }
    Ok(vendored)
}

fn transcribe_samples(
    model_dir: &Path,
    samples: &[f32],
    language: Option<&str>,
) -> Result<(Vec<TranscriptWord>, String)> {
    let whisper = load_whisper(model_dir)?;
    let mut options = WhisperOptions::default();
    options.beam_size = 5;
    options.sampling_temperature = 0.0;

    match whisper.generate_segments(samples, language, &options) {
        Ok(segments) => {
            let mut words = Vec::new();
            for segment in segments {
                eprintln!("segment {:.1}-{:.1}s", segment.start, segment.end);
                if let Some(segment_words) = segment.words {
                    for word in segment_words {
                        let text = word.word.trim();
                        if text.is_empty() {
                            continue;
                        }
                        words.push(TranscriptWord {
                            start: word.start as f64,
                            end: word.end as f64,
                            text: text.to_string(),
                            speaker: DEFAULT_SPEAKER.into(),
                        });
                    }
                } else {
                    let text = segment.text.trim();
                    if !text.is_empty() {
                        words.push(TranscriptWord {
                            start: segment.start as f64,
                            end: segment.end as f64,
                            text: text.to_string(),
                            speaker: DEFAULT_SPEAKER.into(),
                        });
                    }
                }
            }
            if !words.is_empty() {
                return Ok((words, language.unwrap_or("unknown").to_string()));
            }
            eprintln!("whisper returned no words; retrying without word timestamps");
        }
        Err(err) => {
            eprintln!("word timestamps failed ({err}); retrying without word timestamps");
        }
    }

    let texts = whisper
        .generate(samples, language, true, &options)
        .map_err(|err| Error::Message(format!("whisper transcription failed: {err}")))?;
    let mut words = Vec::new();
    let chunk = whisper.n_samples().max(1) as f64 / SAMPLE_RATE as f64;
    for (index, text) in texts.iter().enumerate() {
        let cleaned = strip_timestamp_tokens(text);
        if cleaned.is_empty() {
            continue;
        }
        let start = index as f64 * chunk;
        let end = start + chunk;
        words.push(TranscriptWord {
            start,
            end,
            text: cleaned,
            speaker: DEFAULT_SPEAKER.into(),
        });
    }
    Ok((words, language.unwrap_or("unknown").to_string()))
}

fn load_whisper(model_dir: &Path) -> Result<Whisper> {
    let requested = std::env::var("PLAUD_WHISPER_DEVICE").unwrap_or_else(|_| "auto".into());
    let try_cuda = requested != "cpu";
    if try_cuda {
        let mut config = Config::default();
        config.device = Device::CUDA;
        config.compute_type = ComputeType::INT8;
        match Whisper::new(model_dir, config) {
            Ok(whisper) => {
                eprintln!("using CUDA int8");
                return Ok(whisper);
            }
            Err(err) => {
                if requested == "cuda" {
                    eprintln!("CUDA requested but unavailable ({err}); falling back to CPU");
                } else {
                    eprintln!("CUDA unavailable ({err}); using CPU");
                }
            }
        }
    }

    let mut config = Config::default();
    config.device = Device::CPU;
    config.compute_type = ComputeType::INT8;
    Whisper::new(model_dir, config)
        .map_err(|err| Error::Message(format!("failed to load Whisper model: {err}")))
}

fn convert_to_wav(src: &Path, dst: &Path) -> Result<()> {
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-i",
            src.to_str().unwrap_or_default(),
            "-ar",
            "16000",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            dst.to_str().unwrap_or_default(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|err| Error::Message(format!("failed to start ffmpeg: {err}")))?;
    if !status.success() {
        return Err(Error::Message(format!(
            "ffmpeg could not convert {}",
            src.display()
        )));
    }
    Ok(())
}

fn load_wav_mono(path: &Path) -> Result<Vec<f32>> {
    let bytes = fs::read(path)?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(Error::Message(format!(
            "converted audio is not a WAV file: {}",
            path.display()
        )));
    }
    let mut offset = 12;
    let mut data = None;
    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start.saturating_add(chunk_size).min(bytes.len());
        if chunk_id == b"data" {
            data = Some(&bytes[start..end]);
            break;
        }
        offset = end + (chunk_size % 2);
    }
    let data = data.ok_or_else(|| Error::Message("WAV file has no data chunk".into()))?;
    let mut samples = Vec::with_capacity(data.len() / 2);
    for pair in data.chunks_exact(2) {
        let value = i16::from_le_bytes([pair[0], pair[1]]);
        samples.push(value as f32 / 32768.0);
    }
    let peak = samples
        .iter()
        .fold(0.0_f32, |acc, sample| acc.max(sample.abs()));
    if peak > 0.0 && peak < 0.15 {
        let gain = 0.6 / peak;
        for sample in &mut samples {
            *sample *= gain;
        }
        eprintln!("boosted quiet audio peak {peak:.3} -> 0.600");
    }
    Ok(samples)
}

fn diarize_words(samples: &[f32], words: &mut [TranscriptWord]) -> Vec<TranscriptSegment> {
    if words.is_empty() {
        return Vec::new();
    }
    let window = SAMPLE_RATE * 2;
    let hop = SAMPLE_RATE;
    let mut embeddings = Vec::new();
    let mut spans = Vec::new();
    let mut start = 0;
    while start < samples.len() {
        let end = (start + window).min(samples.len());
        if end - start < SAMPLE_RATE * 2 / 5 {
            break;
        }
        let clip = &samples[start..end];
        let energy = (clip.iter().map(|s| s * s).sum::<f32>() / clip.len() as f32).sqrt();
        if energy >= 0.01 {
            embeddings.push(spectral_embedding(clip));
            spans.push((
                start as f32 / SAMPLE_RATE as f32,
                end as f32 / SAMPLE_RATE as f32,
            ));
        }
        if end == samples.len() {
            break;
        }
        start += hop;
    }

    if embeddings.len() < 2 {
        return words_to_segments(words);
    }

    let labels = cluster_embeddings(&embeddings, 0.42);
    let mut mapping = Vec::new();
    for cluster_id in &labels {
        if !mapping.iter().any(|(id, _)| id == cluster_id) {
            let name = format!("Speaker {}", mapping.len() + 1);
            mapping.push((*cluster_id, name));
        }
    }

    for word in words.iter_mut() {
        let mid = ((word.start + word.end) / 2.0) as f32;
        let mut votes: Vec<(String, usize)> = Vec::new();
        for ((span_start, span_end), cluster_id) in spans.iter().zip(labels.iter()) {
            if *span_start <= mid && mid <= *span_end {
                let name = mapping
                    .iter()
                    .find(|(id, _)| id == cluster_id)
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| DEFAULT_SPEAKER.into());
                if let Some((_, count)) = votes.iter_mut().find(|(speaker, _)| speaker == &name) {
                    *count += 1;
                } else {
                    votes.push((name, 1));
                }
            }
        }
        word.speaker = votes
            .into_iter()
            .max_by_key(|(_, count)| *count)
            .map(|(name, _)| name)
            .unwrap_or_else(|| DEFAULT_SPEAKER.into());
    }
    words_to_segments(words)
}

fn spectral_embedding(clip: &[f32]) -> Vec<f32> {
    const BANDS: usize = 20;
    let frame = 400;
    let hop = 160;
    let mut means = vec![0.0_f32; BANDS];
    let mut sq = vec![0.0_f32; BANDS];
    let mut frames = 0_usize;
    let mut offset = 0;
    while offset + frame <= clip.len() {
        let spectrum = power_spectrum(&clip[offset..offset + frame]);
        let mut bands = [0.0_f32; BANDS];
        for (index, value) in spectrum.iter().enumerate() {
            let band = (index * BANDS / spectrum.len()).min(BANDS - 1);
            bands[band] += *value;
        }
        for band in 0..BANDS {
            let logged = (bands[band] + 1e-8).ln();
            means[band] += logged;
            sq[band] += logged * logged;
        }
        frames += 1;
        offset += hop;
    }
    if frames == 0 {
        return vec![0.0; BANDS * 2];
    }
    let mut embedding = Vec::with_capacity(BANDS * 2);
    for band in 0..BANDS {
        let mean = means[band] / frames as f32;
        let variance = (sq[band] / frames as f32 - mean * mean).max(0.0);
        embedding.push(mean);
        embedding.push(variance.sqrt());
    }
    let norm = embedding.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut embedding {
            *value /= norm;
        }
    }
    embedding
}

fn power_spectrum(frame: &[f32]) -> Vec<f32> {
    let n = frame.len();
    let mut spectrum = vec![0.0_f32; n / 2];
    for (k, bin) in spectrum.iter_mut().enumerate() {
        let mut re = 0.0_f32;
        let mut im = 0.0_f32;
        for (i, sample) in frame.iter().enumerate() {
            let window =
                0.5 - 0.5 * ((2.0 * std::f32::consts::PI * i as f32) / (n as f32 - 1.0)).cos();
            let angle = 2.0 * std::f32::consts::PI * k as f32 * i as f32 / n as f32;
            re += sample * window * angle.cos();
            im -= sample * window * angle.sin();
        }
        *bin = re * re + im * im;
    }
    spectrum
}

fn cluster_embeddings(embeddings: &[Vec<f32>], threshold: f32) -> Vec<usize> {
    let mut labels = vec![0; embeddings.len()];
    let mut centroids: Vec<Vec<f32>> = Vec::new();
    let mut counts: Vec<usize> = Vec::new();
    for (index, embedding) in embeddings.iter().enumerate() {
        let mut best = None;
        let mut best_dist = threshold;
        for (cluster_id, centroid) in centroids.iter().enumerate() {
            let dist = cosine_distance(embedding, centroid);
            if dist < best_dist {
                best = Some(cluster_id);
                best_dist = dist;
            }
        }
        if let Some(cluster_id) = best {
            labels[index] = cluster_id;
            counts[cluster_id] += 1;
            let count = counts[cluster_id] as f32;
            for (centroid, value) in centroids[cluster_id].iter_mut().zip(embedding.iter()) {
                *centroid += (*value - *centroid) / count;
            }
        } else {
            labels[index] = centroids.len();
            centroids.push(embedding.clone());
            counts.push(1);
        }
    }
    labels
}

fn cosine_distance(a: &[f32], b: &[f32]) -> f32 {
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for (left, right) in a.iter().zip(b.iter()) {
        dot += left * right;
        na += left * left;
        nb += right * right;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 {
        1.0
    } else {
        1.0 - dot / denom
    }
}

fn words_to_segments(words: &[TranscriptWord]) -> Vec<TranscriptSegment> {
    let mut segments = Vec::new();
    for word in words {
        if let Some(last) = segments.last_mut() {
            let last: &mut TranscriptSegment = last;
            if last.speaker == word.speaker {
                last.end = word.end;
                last.text = format!("{} {}", last.text, word.text).trim().to_string();
                continue;
            }
        }
        segments.push(TranscriptSegment {
            start: word.start,
            end: word.end,
            text: word.text.clone(),
            speaker: word.speaker.clone(),
        });
    }
    segments
}

fn drop_hallucinations(
    segments: &[TranscriptSegment],
    words: &[TranscriptWord],
) -> (Vec<TranscriptSegment>, Vec<TranscriptWord>) {
    let mut kept_segments = Vec::new();
    for segment in segments {
        let text = strip_hallucination_phrases(&segment.text);
        if text.is_empty() || is_hallucination(&text) || is_hallucination(&segment.text) {
            continue;
        }
        let mut cleaned = segment.clone();
        cleaned.text = text;
        kept_segments.push(cleaned);
    }
    if kept_segments.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let kept_words = words
        .iter()
        .filter(|word| {
            let mid = (word.start + word.end) / 2.0;
            kept_segments
                .iter()
                .any(|segment| segment.start - 0.05 <= mid && mid <= segment.end + 0.05)
                && !is_hallucination(&word.text)
                && !word.text.to_lowercase().contains("titr")
                && !word.text.to_lowercase().contains("amara")
        })
        .cloned()
        .collect();
    (kept_segments, kept_words)
}

fn is_hallucination(text: &str) -> bool {
    let cleaned = normalize_asr_text(text);
    if matches!(cleaned.as_str(), "..." | "thank you." | "merci." | "merci") {
        return true;
    }
    cleaned.contains("amara.org")
        || cleaned.contains("sous-titr")
        || cleaned.contains("st'501")
        || cleaned.contains("st' 501")
}

fn strip_hallucination_phrases(text: &str) -> String {
    let mut cleaned = text.to_string();
    for phrase in [
        "Sous-titres réalisés par la communauté d'Amara.org",
        "Sous-titres réalisés para la communauté d'Amara.org",
        "Sous-titrage ST' 501",
        "Sous -titrage ST' 501",
        "Sous - titrage ST' 501",
    ] {
        cleaned = cleaned.replace(phrase, " ");
        cleaned = cleaned.replace(&phrase.to_lowercase(), " ");
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_asr_text(text: &str) -> String {
    text.to_lowercase()
        .replace(['’', '‘', '`'], "'")
        .replace('…', "...")
        .replace(" .", ".")
        .replace(" ,", ",")
        .replace(" '", "'")
        .replace("' ", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_timestamp_tokens(text: &str) -> String {
    let mut cleaned = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            for next in chars.by_ref() {
                if next == '>' {
                    break;
                }
            }
            continue;
        }
        cleaned.push(ch);
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn summarize_with_ollama(
    transcript: &str,
    language: &str,
    model: &str,
    host: &str,
) -> Result<String> {
    let chunks = chunk_transcript(transcript, 6000);
    let mut partials = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let prompt = format!(
            "Write a concise resume of this voice recording. \
             Use the same language as the transcript. \
             Include the purpose, key points, decisions, and action items. \
             If several speakers are present, mention who said what when it matters. \
             Keep it under 180 words. Do not invent facts. \
             Reply with the resume only.\n\n\
             Language hint: {language}\n\
             Part {} of {}\n\n\
             {chunk}",
            index + 1,
            chunks.len()
        );
        let text = ollama_generate(&prompt, model, host)?;
        if !text.is_empty() {
            partials.push(text);
        }
    }
    if partials.is_empty() {
        return Err(Error::Message("ollama returned an empty summary".into()));
    }
    if partials.len() == 1 {
        return Ok(partials.remove(0));
    }
    let joined = partials.join("\n\n");
    let prompt = format!(
        "Merge these partial resumes into one concise resume. \
         Use the same language. Keep it under 180 words. \
         Do not invent facts. Reply with the resume only.\n\n{joined}"
    );
    let merged = ollama_generate(&prompt, model, host)?;
    Ok(if merged.is_empty() { joined } else { merged })
}

fn ollama_generate(prompt: &str, model: &str, host: &str) -> Result<String> {
    let payload = serde_json::json!({
        "model": model,
        "prompt": prompt,
        "stream": false,
        "think": false,
        "options": { "temperature": 0.2, "num_predict": 400 }
    })
    .to_string();
    let body = http_post_json(host, "/api/generate", &payload)?;
    let body: serde_json::Value = serde_json::from_str(&body)
        .map_err(|err| Error::Message(format!("ollama response was not JSON: {err}")))?;
    let text = body
        .get("response")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !text.is_empty() {
        return Ok(text);
    }
    let thinking = body
        .get("thinking")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim();
    if thinking.is_empty() {
        return Ok(String::new());
    }
    let useful: Vec<&str> = thinking
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.to_lowercase().starts_with("thinking"))
        .collect();
    Ok(useful
        .into_iter()
        .rev()
        .take(12)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n"))
}

fn http_post_json(host: &str, path: &str, payload: &str) -> Result<String> {
    let trimmed = host.trim_end_matches('/');
    let without_scheme = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| Error::Message(format!("unsupported Ollama host {host}")))?;
    let (authority, base_path) = without_scheme
        .split_once('/')
        .map(|(authority, rest)| (authority, format!("/{rest}")))
        .unwrap_or((without_scheme, String::new()));
    let (hostname, port) = authority
        .rsplit_once(':')
        .and_then(|(name, port)| port.parse::<u16>().ok().map(|port| (name, port)))
        .unwrap_or((authority, 80));
    let request_path = format!("{base_path}{path}");
    let mut stream = TcpStream::connect((hostname, port))
        .map_err(|err| Error::Message(format!("ollama request failed: {err}")))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(300)))
        .map_err(|err| Error::Message(format!("ollama request failed: {err}")))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(30)))
        .map_err(|err| Error::Message(format!("ollama request failed: {err}")))?;
    let request = format!(
        "POST {request_path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|err| Error::Message(format!("ollama request failed: {err}")))?;
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .map_err(|err| Error::Message(format!("ollama request failed: {err}")))?;
    let Some((_, body)) = response.split_once("\r\n\r\n") else {
        return Err(Error::Message(
            "ollama returned an empty HTTP response".into(),
        ));
    };
    Ok(body.to_string())
}

fn chunk_transcript(transcript: &str, limit: usize) -> Vec<String> {
    let text = transcript.trim();
    if text.len() <= limit {
        return vec![text.to_string()];
    }
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut size = 0;
    for line in text.lines() {
        let extra = line.len() + 1;
        if !current.is_empty() && size + extra > limit {
            chunks.push(current.join("\n"));
            current = vec![line.to_string()];
            size = extra;
        } else {
            current.push(line.to_string());
            size += extra;
        }
    }
    if !current.is_empty() {
        chunks.push(current.join("\n"));
    }
    chunks
}

fn fallback_summary(transcript: &str) -> String {
    let excerpt = transcript
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(8)
        .collect::<Vec<_>>()
        .join(" ");
    if excerpt.len() > 500 {
        format!("{}...", excerpt[..497].trim_end())
    } else {
        excerpt
    }
}

fn locale_language() -> Option<String> {
    for key in ["PLAUD_WHISPER_LANGUAGE", "LC_ALL", "LANG"] {
        let Ok(value) = std::env::var(key) else {
            continue;
        };
        let code = value
            .split('.')
            .next()
            .unwrap_or("")
            .split('_')
            .next()
            .unwrap_or("")
            .to_lowercase();
        if (2..=3).contains(&code.len()) && code.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return Some(code);
        }
    }
    None
}

fn ensure_preprocessor(model_dir: &Path) -> Result<()> {
    let path = model_dir.join("preprocessor_config.json");
    if path.is_file() {
        return Ok(());
    }
    let feature_size = match model_dir.file_name().and_then(|name| name.to_str()) {
        Some(name) if name.contains("large") || name.contains("turbo") => 128,
        _ => 80,
    };
    fs::write(
        path,
        format!(
            r#"{{
  "chunk_length": 30,
  "feature_extractor_type": "WhisperFeatureExtractor",
  "feature_size": {feature_size},
  "hop_length": 160,
  "n_fft": 400,
  "n_samples": 480000,
  "nb_max_frames": 3000,
  "padding_side": "right",
  "padding_value": 0.0,
  "processor_class": "WhisperProcessor",
  "return_attention_mask": false,
  "sampling_rate": 16000
}}
"#
        ),
    )?;
    Ok(())
}

fn model_repo(name: &str) -> Option<&'static str> {
    Some(match name {
        "tiny" => "models--Systran--faster-whisper-tiny",
        "base" => "models--Systran--faster-whisper-base",
        "small" => "models--Systran--faster-whisper-small",
        "medium" => "models--Systran--faster-whisper-medium",
        "large-v3" => "models--Systran--faster-whisper-large-v3",
        "large-v3-turbo" => "models--mobiuslabsgmbh--faster-whisper-large-v3-turbo",
        _ => return None,
    })
}

fn hf_hub() -> PathBuf {
    if let Ok(home) = std::env::var("HF_HOME") {
        return PathBuf::from(home).join("hub");
    }
    dirs_home().join(".cache/huggingface/hub")
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn hf_snapshot(repo_dir: &Path) -> Option<PathBuf> {
    let snapshots = repo_dir.join("snapshots");
    if !snapshots.is_dir() {
        return None;
    }
    let ref_main = repo_dir.join("refs/main");
    if ref_main.is_file() {
        if let Ok(name) = fs::read_to_string(&ref_main) {
            let candidate = snapshots.join(name.trim());
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(&snapshots)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs.pop()
}

fn link_or_copy_dir(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        if !from.is_file() {
            continue;
        }
        let to = dst.join(entry.file_name());
        if to.exists() {
            fs::remove_file(&to)?;
        }
        if fs::hard_link(&from, &to).is_err() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_subtitle_hallucinations() {
        let segments = vec![TranscriptSegment {
            start: 0.0,
            end: 1.0,
            text: "Sous-titres réalisés par la communauté d'Amara.org".into(),
            speaker: "Speaker 1".into(),
        }];
        let words = vec![TranscriptWord {
            start: 0.0,
            end: 1.0,
            text: "Sous-titres".into(),
            speaker: "Speaker 1".into(),
        }];
        let (kept_segments, kept_words) = drop_hallucinations(&segments, &words);
        assert!(kept_segments.is_empty());
        assert!(kept_words.is_empty());
    }

    #[test]
    fn clusters_two_distant_embeddings() {
        let embeddings = vec![vec![1.0, 0.0], vec![0.99, 0.01], vec![0.0, 1.0]];
        let labels = cluster_embeddings(&embeddings, 0.2);
        assert_eq!(labels[0], labels[1]);
        assert_ne!(labels[0], labels[2]);
    }

    #[test]
    #[ignore]
    fn transcribes_env_audio_sample() {
        let path = std::env::var("PLAUD_TEST_AUDIO").expect("PLAUD_TEST_AUDIO");
        let transcript = transcribe_audio(Path::new(&path), "tiny", Some("fr"), true, false)
            .expect("transcription");
        eprintln!("{}", transcript.text);
        assert!(!transcript.words.is_empty());
        assert!(!transcript.text.trim().is_empty());
    }
}
