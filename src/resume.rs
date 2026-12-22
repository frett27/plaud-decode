use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::archive::{split_csv, Memo};
use crate::error::{Error, Result};
use crate::prefs::Preferences;

const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
const DEFAULT_OLLAMA_MODEL: &str = "qwen3.5:4b";
const DEFAULT_OPENAI_URL: &str = "https://api.openai.com/v1";
const DEFAULT_OPENAI_MODEL: &str = "gpt-4o-mini";
const DEFAULT_CURSOR_URL: &str = "local";
const DEFAULT_CURSOR_MODEL: &str = "auto";
const DEFAULT_TEMPERATURE: f32 = 0.2;
const DEFAULT_MAX_TOKENS: u32 = 700;
const DEFAULT_TIMEOUT_SECS: u64 = 300;

/// Which API writes the recording resume and memo synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ResumeProvider {
    #[default]
    Ollama,
    /// Any server that speaks OpenAI Chat Completions, including OpenAI, Groq,
    /// OpenRouter, LM Studio, vLLM, and Ollama's `/v1` endpoint.
    Openai,
    /// Local Cursor CLI (`agent`), using the Cursor account already signed in
    /// on this computer.
    Cursor,
}

impl ResumeProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::Openai => "openai",
            Self::Cursor => "cursor",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ollama" => Ok(Self::Ollama),
            "openai" | "openai-compatible" | "api" => Ok(Self::Openai),
            "cursor" | "cursor-agent" | "agent" => Ok(Self::Cursor),
            other => Err(Error::Message(format!(
                "unknown resume provider {other}; use ollama, openai, or cursor"
            ))),
        }
    }

    pub fn default_url(self) -> &'static str {
        match self {
            Self::Ollama => DEFAULT_OLLAMA_URL,
            Self::Openai => DEFAULT_OPENAI_URL,
            Self::Cursor => DEFAULT_CURSOR_URL,
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Ollama => DEFAULT_OLLAMA_MODEL,
            Self::Openai => DEFAULT_OPENAI_MODEL,
            Self::Cursor => DEFAULT_CURSOR_MODEL,
        }
    }
}

impl std::fmt::Display for ResumeProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Saved AI endpoint: local Ollama, any OpenAI-compatible API, or the local Cursor account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumeConfig {
    #[serde(default)]
    pub provider: ResumeProvider,
    #[serde(default = "ResumeConfig::default_url")]
    pub base_url: String,
    #[serde(default = "ResumeConfig::default_model")]
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "ResumeConfig::default_temperature")]
    pub temperature: f32,
    #[serde(default = "ResumeConfig::default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "ResumeConfig::default_timeout_secs")]
    pub timeout_secs: u64,
    /// Optional path to the Cursor `agent` CLI. Empty means auto-detect.
    #[serde(default)]
    pub cli_path: Option<String>,
}

impl Default for ResumeConfig {
    fn default() -> Self {
        Self {
            provider: ResumeProvider::Ollama,
            base_url: DEFAULT_OLLAMA_URL.into(),
            model: DEFAULT_OLLAMA_MODEL.into(),
            api_key: None,
            temperature: DEFAULT_TEMPERATURE,
            max_tokens: DEFAULT_MAX_TOKENS,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            cli_path: None,
        }
    }
}

/// Structured conversation summary plus memo tags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MemoSynthesis {
    pub summary: String,
    pub topic: String,
    pub project: String,
    pub tags: Vec<String>,
}

impl ResumeConfig {
    fn default_url() -> String {
        DEFAULT_OLLAMA_URL.into()
    }

    fn default_model() -> String {
        DEFAULT_OLLAMA_MODEL.into()
    }

    fn default_temperature() -> f32 {
        DEFAULT_TEMPERATURE
    }

    fn default_max_tokens() -> u32 {
        DEFAULT_MAX_TOKENS
    }

    fn default_timeout_secs() -> u64 {
        DEFAULT_TIMEOUT_SECS
    }

    pub fn normalize(&mut self) {
        if self.base_url.trim().is_empty() {
            self.base_url = self.provider.default_url().into();
        } else {
            self.base_url = self.base_url.trim().trim_end_matches('/').to_string();
        }
        if self.model.trim().is_empty() {
            self.model = self.provider.default_model().into();
        } else {
            self.model = self.model.trim().to_string();
        }
        if let Some(key) = &self.api_key {
            let trimmed = key.trim();
            self.api_key = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if !(0.0..=2.0).contains(&self.temperature) {
            self.temperature = DEFAULT_TEMPERATURE;
        }
        if self.max_tokens == 0 {
            self.max_tokens = DEFAULT_MAX_TOKENS;
        }
        if self.timeout_secs == 0 {
            self.timeout_secs = DEFAULT_TIMEOUT_SECS;
        }
        if let Some(path) = &self.cli_path {
            let trimmed = path.trim();
            self.cli_path = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
    }

    /// Preferences plus environment overrides.
    pub fn effective() -> Self {
        let mut config = Preferences::effective().resume;
        if let Ok(value) = std::env::var("PLAUD_RESUME_PROVIDER") {
            if let Ok(provider) = ResumeProvider::parse(&value) {
                if provider != config.provider && config.base_url == config.provider.default_url() {
                    config.base_url = provider.default_url().into();
                }
                if provider != config.provider && config.model == config.provider.default_model() {
                    config.model = provider.default_model().into();
                }
                config.provider = provider;
            }
        }
        if let Ok(value) = std::env::var("PLAUD_RESUME_URL") {
            if !value.trim().is_empty() {
                config.base_url = value;
            }
        } else if config.provider == ResumeProvider::Ollama {
            if let Ok(value) = std::env::var("PLAUD_OLLAMA_HOST") {
                if !value.trim().is_empty() {
                    config.base_url = value;
                }
            }
        }
        if let Ok(value) = std::env::var("PLAUD_RESUME_MODEL") {
            if !value.trim().is_empty() {
                config.model = value;
            }
        } else if config.provider == ResumeProvider::Ollama {
            if let Ok(value) = std::env::var("PLAUD_OLLAMA_MODEL") {
                if !value.trim().is_empty() {
                    config.model = value;
                }
            }
        }
        if let Ok(value) = std::env::var("PLAUD_RESUME_API_KEY") {
            config.api_key = Some(value);
        } else if config.api_key.is_none() && config.provider == ResumeProvider::Openai {
            if let Ok(value) = std::env::var("OPENAI_API_KEY") {
                config.api_key = Some(value);
            }
        }
        if let Ok(value) = std::env::var("PLAUD_RESUME_TEMPERATURE") {
            if let Ok(parsed) = value.parse::<f32>() {
                config.temperature = parsed;
            }
        }
        if let Ok(value) = std::env::var("PLAUD_RESUME_MAX_TOKENS") {
            if let Ok(parsed) = value.parse::<u32>() {
                config.max_tokens = parsed;
            }
        }
        if let Ok(value) = std::env::var("PLAUD_RESUME_TIMEOUT") {
            if let Ok(parsed) = value.parse::<u64>() {
                config.timeout_secs = parsed;
            }
        }
        if let Ok(value) = std::env::var("PLAUD_CURSOR_AGENT") {
            if !value.trim().is_empty() {
                config.cli_path = Some(value);
            }
        }
        config.normalize();
        config
    }

    pub fn label(&self) -> String {
        format!("{} · {} · {}", self.provider, self.model, self.base_url)
    }

    pub fn api_key_label(&self) -> &'static str {
        if self.api_key.as_ref().is_some_and(|key| !key.is_empty()) {
            "set"
        } else {
            "unset"
        }
    }

    pub fn cursor_cli(&self) -> PathBuf {
        resolve_cursor_cli(self.cli_path.as_deref())
    }
}

/// Detect the local Cursor CLI and whether this computer is signed in.
pub fn cursor_account_status(cli_path: Option<&str>) -> Result<String> {
    let bin = resolve_cursor_cli(cli_path);
    let output = Command::new(&bin)
        .arg("status")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| {
            Error::Message(format!(
                "could not run Cursor CLI {}: {err}. Install it or set the CLI path in Preferences.",
                bin.display()
            ))
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if output.status.success() {
        let text = if stdout.is_empty() { stderr } else { stdout };
        if text.to_ascii_lowercase().contains("logged in") {
            return Ok(text);
        }
        return Ok(if text.is_empty() {
            "Cursor CLI is available".into()
        } else {
            text
        });
    }
    Err(Error::Message(format!(
        "Cursor account is not connected locally: {}",
        if stderr.is_empty() { stdout } else { stderr }
    )))
}

pub fn connect_local_cursor_account(config: &mut ResumeConfig) -> Result<String> {
    let status = cursor_account_status(config.cli_path.as_deref())?;
    config.provider = ResumeProvider::Cursor;
    if config.base_url.trim().is_empty()
        || config.base_url == ResumeProvider::Ollama.default_url()
        || config.base_url == ResumeProvider::Openai.default_url()
    {
        config.base_url = ResumeProvider::Cursor.default_url().into();
    }
    if config.model.trim().is_empty()
        || config.model == ResumeProvider::Ollama.default_model()
        || config.model == ResumeProvider::Openai.default_model()
    {
        config.model = ResumeProvider::Cursor.default_model().into();
    }
    if config.cli_path.is_none() {
        let detected = resolve_cursor_cli(None);
        if detected.as_os_str() != "agent" {
            config.cli_path = Some(detected.display().to_string());
        }
    }
    config.normalize();
    Ok(status)
}

pub fn summarize_transcript(transcript: &str, language: &str) -> Result<String> {
    summarize_transcript_with(transcript, language, &ResumeConfig::effective())
}

pub fn summarize_transcript_with(
    transcript: &str,
    language: &str,
    config: &ResumeConfig,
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
        let text = generate(&prompt, config)?;
        if !text.is_empty() {
            partials.push(text);
        }
    }
    if partials.is_empty() {
        return Err(Error::Message(
            "resume API returned an empty summary".into(),
        ));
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
    let merged = generate(&prompt, config)?;
    Ok(if merged.is_empty() { joined } else { merged })
}

pub fn synthesize_conversation(
    transcript: &str,
    language: &str,
    memo: Option<&Memo>,
) -> Result<MemoSynthesis> {
    synthesize_conversation_with(transcript, language, memo, &ResumeConfig::effective())
}

pub fn synthesize_memo_fields(
    transcript: &str,
    language: &str,
    summary: &str,
    memo: Option<&Memo>,
) -> Result<MemoSynthesis> {
    synthesize_memo_fields_with(
        transcript,
        language,
        summary,
        memo,
        &ResumeConfig::effective(),
    )
}

pub fn synthesize_conversation_with(
    transcript: &str,
    language: &str,
    memo: Option<&Memo>,
    config: &ResumeConfig,
) -> Result<MemoSynthesis> {
    let summary = summarize_transcript_with(transcript, language, config)?;
    synthesize_memo_fields_with(transcript, language, &summary, memo, config)
}

pub fn synthesize_memo_fields_with(
    transcript: &str,
    language: &str,
    summary: &str,
    memo: Option<&Memo>,
    config: &ResumeConfig,
) -> Result<MemoSynthesis> {
    let existing_topic = memo.map(|item| item.topic.as_str()).unwrap_or("");
    let existing_project = memo.map(|item| item.project.as_str()).unwrap_or("");
    let existing_tags = memo.map(|item| item.tags.join(", ")).unwrap_or_default();
    let excerpt: String = transcript.chars().take(2500).collect();
    let prompt = format!(
        "Synthesize memo fields for this conversation. \
         Use the same language as the transcript. Do not invent facts. \
         Reply with JSON only, no markdown, using this shape:\n\
         {{\"topic\":\"short topic\",\"project\":\"project or empty\",\"tags\":[\"tag1\",\"tag2\"]}}\n\
         Keep topic under 8 words. Prefer 2 to 5 tags. \
         Reuse an existing project name when it still fits.\n\n\
         Language hint: {language}\n\
         Existing topic: {existing_topic}\n\
         Existing project: {existing_project}\n\
         Existing tags: {existing_tags}\n\n\
         Resume:\n{summary}\n\n\
         Transcript excerpt:\n{excerpt}"
    );
    match generate(&prompt, config) {
        Ok(raw) => {
            let mut synthesis = parse_synthesis(&raw);
            synthesis.summary = summary.to_string();
            if synthesis.topic.is_empty() {
                synthesis.topic = existing_topic.to_string();
            }
            if synthesis.project.is_empty() {
                synthesis.project = existing_project.to_string();
            }
            if synthesis.tags.is_empty() {
                synthesis.tags = memo.map(|item| item.tags.clone()).unwrap_or_default();
            }
            Ok(synthesis)
        }
        Err(_) => Ok(MemoSynthesis {
            summary: summary.to_string(),
            topic: existing_topic.to_string(),
            project: existing_project.to_string(),
            tags: memo.map(|item| item.tags.clone()).unwrap_or_default(),
        }),
    }
}

pub fn apply_synthesis(memo: &mut Memo, synthesis: &MemoSynthesis, force: bool) {
    if (force || memo.summary.trim().is_empty()) && !synthesis.summary.trim().is_empty() {
        memo.summary = synthesis.summary.clone();
    }
    if (force || memo.topic.trim().is_empty()) && !synthesis.topic.trim().is_empty() {
        memo.topic = synthesis.topic.clone();
    }
    if (force || memo.project.trim().is_empty()) && !synthesis.project.trim().is_empty() {
        memo.project = synthesis.project.clone();
    }
    if (force || memo.tags.is_empty() || memo.tags.iter().all(|tag| tag == "note" || tag == "call"))
        && !synthesis.tags.is_empty()
    {
        let mut tags = memo.tags.clone();
        for tag in &synthesis.tags {
            if !tags
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(tag))
            {
                tags.push(tag.clone());
            }
        }
        memo.tags = tags;
    }
}

fn generate(prompt: &str, config: &ResumeConfig) -> Result<String> {
    match config.provider {
        ResumeProvider::Ollama => ollama_generate(prompt, config),
        ResumeProvider::Openai => openai_generate(prompt, config),
        ResumeProvider::Cursor => cursor_generate(prompt, config),
    }
}

fn ollama_generate(prompt: &str, config: &ResumeConfig) -> Result<String> {
    let payload = json!({
        "model": config.model,
        "prompt": prompt,
        "stream": false,
        "think": false,
        "options": { "temperature": config.temperature, "num_predict": config.max_tokens }
    });
    let body = post_json(&ollama_generate_url(&config.base_url), config, &payload)?;
    parse_ollama_response(&body)
}

fn openai_generate(prompt: &str, config: &ResumeConfig) -> Result<String> {
    let payload = json!({
        "model": config.model,
        "temperature": config.temperature,
        "max_tokens": config.max_tokens,
        "messages": [
            {
                "role": "system",
                "content": "You write concise resumes of voice recordings. Reply with the resume only."
            },
            { "role": "user", "content": prompt }
        ]
    });
    let body = post_json(&openai_chat_url(&config.base_url), config, &payload)?;
    parse_openai_response(&body)
}

fn ollama_generate_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/api/generate") {
        base.to_string()
    } else {
        format!("{base}/api/generate")
    }
}

fn openai_chat_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

fn post_json(url: &str, config: &ResumeConfig, payload: &Value) -> Result<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(config.timeout_secs.max(1))))
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = agent.post(url).header("Content-Type", "application/json");
    if let Some(key) = config.api_key.as_deref().filter(|key| !key.is_empty()) {
        request = request.header("Authorization", format!("Bearer {key}"));
    }
    let mut response = request
        .send_json(payload)
        .map_err(|err| Error::Message(format!("resume API request to {url} failed: {err}")))?;
    let status = response.status();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| Error::Message(format!("resume API response from {url} failed: {err}")))?;
    if !status.is_success() {
        let detail = extract_api_error(&body).unwrap_or(body);
        return Err(Error::Message(format!(
            "resume API {url} returned HTTP {status}: {detail}"
        )));
    }
    Ok(body)
}

fn parse_ollama_response(body: &str) -> Result<String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| Error::Message(format!("ollama response was not JSON: {err}")))?;
    let text = value
        .get("response")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !text.is_empty() {
        return Ok(text);
    }
    let thinking = value
        .get("thinking")
        .and_then(Value::as_str)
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

fn parse_openai_response(body: &str) -> Result<String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| Error::Message(format!("resume API response was not JSON: {err}")))?;
    if let Some(error) = extract_api_error(body) {
        return Err(Error::Message(error));
    }
    let content = value
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/choices/0/text").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(content)
}

fn extract_api_error(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

fn cursor_generate(prompt: &str, config: &ResumeConfig) -> Result<String> {
    let bin = resolve_cursor_cli(config.cli_path.as_deref());
    let workspace = std::env::temp_dir().join(format!(
        "plaud-cursor-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&workspace)?;
    let wrapped = format!(
        "You write concise results for a local voice-recording archive. \
         Do not edit files, do not run tools, and do not ask questions. \
         Reply with the requested content only.\n\n{prompt}"
    );
    let mut command = Command::new(&bin);
    command
        .args([
            "-p",
            "--mode",
            "ask",
            "--output-format",
            "json",
            "--trust",
            "--sandbox",
            "enabled",
        ])
        .arg("--workspace")
        .arg(&workspace)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !config.model.trim().is_empty() && config.model != "auto" {
        command.arg("--model").arg(config.model.trim());
    }
    command.arg(wrapped);
    let mut child = command.spawn().map_err(|err| {
        Error::Message(format!(
            "could not start Cursor CLI {}: {err}",
            bin.display()
        ))
    })?;
    let timeout = Duration::from_secs(config.timeout_secs.max(1));
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = std::fs::remove_dir_all(&workspace);
                return Err(Error::Message(format!(
                    "Cursor CLI timed out after {}s",
                    timeout.as_secs()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(150)),
            Err(err) => {
                let _ = std::fs::remove_dir_all(&workspace);
                return Err(Error::Message(format!("Cursor CLI wait failed: {err}")));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|err| Error::Message(format!("Cursor CLI output failed: {err}")))?;
    let _ = std::fs::remove_dir_all(&workspace);
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() {
        return Err(Error::Message(format!(
            "Cursor CLI failed: {}",
            if stderr.is_empty() { stdout } else { stderr }
        )));
    }
    parse_cursor_output(&stdout)
}

fn parse_cursor_output(stdout: &str) -> Result<String> {
    if let Ok(value) = serde_json::from_str::<Value>(stdout) {
        if value.get("is_error").and_then(Value::as_bool) == Some(true) {
            let detail = value
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or("Cursor CLI returned an error");
            return Err(Error::Message(detail.to_string()));
        }
        if let Some(result) = value.get("result").and_then(Value::as_str) {
            return Ok(result.trim().to_string());
        }
    }
    Ok(stdout.trim().to_string())
}

fn parse_synthesis(raw: &str) -> MemoSynthesis {
    let trimmed = raw.trim();
    let json_slice = trimmed
        .find('{')
        .and_then(|start| trimmed.rfind('}').map(|end| &trimmed[start..=end]))
        .unwrap_or(trimmed);
    if let Ok(value) = serde_json::from_str::<Value>(json_slice) {
        let topic = value
            .get("topic")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let project = value
            .get("project")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let tags = match value.get("tags") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .map(ToOwned::to_owned)
                .collect(),
            Some(Value::String(text)) => split_csv(text),
            _ => Vec::new(),
        };
        return MemoSynthesis {
            summary: String::new(),
            topic,
            project,
            tags,
        };
    }
    MemoSynthesis::default()
}

fn resolve_cursor_cli(explicit: Option<&str>) -> PathBuf {
    if let Some(path) = explicit.map(str::trim).filter(|path| !path.is_empty()) {
        return PathBuf::from(path);
    }
    if let Ok(path) = std::env::var("PLAUD_CURSOR_AGENT") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
    }
    for candidate in ["agent", "cursor-agent"] {
        if command_exists(candidate) {
            return PathBuf::from(candidate);
        }
    }
    if let Some(home) = directories::UserDirs::new() {
        let local = home.home_dir().join(".local/bin/agent");
        if local.is_file() {
            return local;
        }
    }
    PathBuf::from("agent")
}

fn command_exists(name: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {name} >/dev/null 2>&1"))
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn parses_openai_chat_content() {
        let body =
            r#"{"choices":[{"message":{"role":"assistant","content":"  Short resume.  "}}]}"#;
        assert_eq!(parse_openai_response(body).unwrap(), "Short resume.");
    }

    #[test]
    fn builds_openai_and_ollama_urls() {
        assert_eq!(
            openai_chat_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            openai_chat_url("http://127.0.0.1:1234"),
            "http://127.0.0.1:1234/v1/chat/completions"
        );
        assert_eq!(
            ollama_generate_url("http://127.0.0.1:11434"),
            "http://127.0.0.1:11434/api/generate"
        );
    }

    #[test]
    fn openai_compatible_server_writes_resume() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = stream.read(&mut buf);
            let body = r#"{"choices":[{"message":{"content":"Discussed the Tuesday notes."}}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        });
        let config = ResumeConfig {
            provider: ResumeProvider::Openai,
            base_url: format!("http://{addr}/v1"),
            model: "test-model".into(),
            api_key: Some("test-key".into()),
            ..ResumeConfig::default()
        };
        let summary = summarize_transcript_with("Speaker 1: hello", "en", &config).unwrap();
        assert_eq!(summary, "Discussed the Tuesday notes.");
    }

    #[test]
    fn parses_cursor_json_and_synthesis() {
        let body = r#"{"type":"result","is_error":false,"result":"  Short resume.  "}"#;
        assert_eq!(parse_cursor_output(body).unwrap(), "Short resume.");
        let synthesis = parse_synthesis(
            "```json\n{\"topic\":\"Budget review\",\"project\":\"Plaud\",\"tags\":[\"finance\",\"hiring\"]}\n```",
        );
        assert_eq!(synthesis.topic, "Budget review");
        assert_eq!(synthesis.project, "Plaud");
        assert_eq!(synthesis.tags, vec!["finance", "hiring"]);
    }

    #[test]
    fn apply_synthesis_fills_empty_topic_and_project() {
        let mut memo = Memo {
            title: "Note".into(),
            topic: String::new(),
            tags: vec!["note".into()],
            people: Vec::new(),
            project: String::new(),
            summary: String::new(),
            notes: String::new(),
            status: crate::archive::MemoStatus::Inbox,
        };
        apply_synthesis(
            &mut memo,
            &MemoSynthesis {
                summary: "Discussed the budget.".into(),
                topic: "finance".into(),
                project: "Plaud".into(),
                tags: vec!["budget".into()],
            },
            false,
        );
        assert_eq!(memo.summary, "Discussed the budget.");
        assert_eq!(memo.topic, "finance");
        assert_eq!(memo.project, "Plaud");
        assert!(memo.tags.iter().any(|tag| tag == "budget"));
    }
}
