use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::prefs::Preferences;

const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
const DEFAULT_OLLAMA_MODEL: &str = "qwen3.5:4b";
const DEFAULT_OPENAI_URL: &str = "https://api.openai.com/v1";
const DEFAULT_OPENAI_MODEL: &str = "gpt-4o-mini";

/// Which HTTP API writes the recording resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ResumeProvider {
    #[default]
    Ollama,
    /// Any server that speaks OpenAI Chat Completions, including OpenAI, Groq,
    /// OpenRouter, LM Studio, vLLM, and Ollama's `/v1` endpoint.
    Openai,
}

impl ResumeProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::Openai => "openai",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ollama" => Ok(Self::Ollama),
            "openai" | "openai-compatible" | "api" => Ok(Self::Openai),
            other => Err(Error::Message(format!(
                "unknown resume provider {other}; use ollama or openai"
            ))),
        }
    }

    pub fn default_url(self) -> &'static str {
        match self {
            Self::Ollama => DEFAULT_OLLAMA_URL,
            Self::Openai => DEFAULT_OPENAI_URL,
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Ollama => DEFAULT_OLLAMA_MODEL,
            Self::Openai => DEFAULT_OPENAI_MODEL,
        }
    }
}

impl std::fmt::Display for ResumeProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Saved resume endpoint: local Ollama, or any OpenAI-compatible API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeConfig {
    #[serde(default)]
    pub provider: ResumeProvider,
    #[serde(default = "ResumeConfig::default_url")]
    pub base_url: String,
    #[serde(default = "ResumeConfig::default_model")]
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
}

impl Default for ResumeConfig {
    fn default() -> Self {
        Self {
            provider: ResumeProvider::Ollama,
            base_url: DEFAULT_OLLAMA_URL.into(),
            model: DEFAULT_OLLAMA_MODEL.into(),
            api_key: None,
        }
    }
}

impl ResumeConfig {
    fn default_url() -> String {
        DEFAULT_OLLAMA_URL.into()
    }

    fn default_model() -> String {
        DEFAULT_OLLAMA_MODEL.into()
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

fn generate(prompt: &str, config: &ResumeConfig) -> Result<String> {
    match config.provider {
        ResumeProvider::Ollama => ollama_generate(prompt, config),
        ResumeProvider::Openai => openai_generate(prompt, config),
    }
}

fn ollama_generate(prompt: &str, config: &ResumeConfig) -> Result<String> {
    let payload = json!({
        "model": config.model,
        "prompt": prompt,
        "stream": false,
        "think": false,
        "options": { "temperature": 0.2, "num_predict": 400 }
    });
    let body = post_json(&ollama_generate_url(&config.base_url), config, &payload)?;
    parse_ollama_response(&body)
}

fn openai_generate(prompt: &str, config: &ResumeConfig) -> Result<String> {
    let payload = json!({
        "model": config.model,
        "temperature": 0.2,
        "max_tokens": 400,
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
        .timeout_global(Some(Duration::from_secs(300)))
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
        };
        let summary = summarize_transcript_with("Speaker 1: hello", "en", &config).unwrap();
        assert_eq!(summary, "Discussed the Tuesday notes.");
    }
}
