use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::archive::Archive;
use crate::error::Result;
use crate::i18n::Language;
use crate::resume::ResumeConfig;

/// User-chosen folders for local data, archives, and transcriptions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preferences {
    /// Speech models and other local application data.
    #[serde(default = "Preferences::default_data_dir")]
    pub data_dir: PathBuf,
    /// Personal archive of recordings, memos, and the catalog.
    #[serde(default = "Preferences::default_archive_dir")]
    pub archive_dir: PathBuf,
    /// Optional folder for `transcript.json` / `transcript.md`.
    /// When unset, transcripts stay next to each archived recording.
    #[serde(default)]
    pub transcripts_dir: Option<PathBuf>,
    /// Resume writer: local Ollama, or any OpenAI-compatible API.
    #[serde(default)]
    pub resume: ResumeConfig,
    /// Desktop interface language. `system` follows the computer locale.
    #[serde(default)]
    pub language: Language,
}

#[derive(Debug, Clone, Default)]
struct PreferenceOverrides {
    data_dir: Option<PathBuf>,
    archive_dir: Option<PathBuf>,
    transcripts_dir: Option<Option<PathBuf>>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            data_dir: Self::default_data_dir(),
            archive_dir: Self::default_archive_dir(),
            transcripts_dir: None,
            resume: ResumeConfig::default(),
            language: Language::System,
        }
    }
}

impl Preferences {
    pub fn default_data_dir() -> PathBuf {
        if let Some(dirs) = ProjectDirs::from("ai", "plaud", "plaud-decode") {
            return dirs.data_dir().to_path_buf();
        }
        PathBuf::from(".plaud-decode")
    }

    pub fn default_archive_dir() -> PathBuf {
        Archive::default_root()
    }

    pub fn config_path() -> PathBuf {
        if let Ok(path) = std::env::var("PLAUD_PREFS_PATH") {
            return PathBuf::from(path);
        }
        if let Some(dirs) = ProjectDirs::from("ai", "plaud", "plaud-decode") {
            return dirs.config_dir().join("preferences.json");
        }
        PathBuf::from("plaud-decode-preferences.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::config_path()).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path)?;
        let mut prefs: Self = serde_json::from_str(&text)?;
        prefs.normalize();
        Ok(prefs)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::config_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut prefs = self.clone();
        prefs.normalize();
        let text = serde_json::to_string_pretty(&prefs)?;
        fs::write(path, text + "\n")?;
        Ok(())
    }

    pub fn effective() -> Self {
        let mut prefs = Self::load();
        if let Ok(overrides) = runtime_overrides().lock() {
            if let Some(path) = &overrides.data_dir {
                prefs.data_dir = path.clone();
            }
            if let Some(path) = &overrides.archive_dir {
                prefs.archive_dir = path.clone();
            }
            if let Some(path) = &overrides.transcripts_dir {
                prefs.transcripts_dir = path.clone();
            }
        }
        prefs.normalize();
        prefs
    }

    pub fn set_runtime_overrides(
        data_dir: Option<PathBuf>,
        archive_dir: Option<PathBuf>,
        transcripts_dir: Option<Option<PathBuf>>,
    ) {
        if let Ok(mut overrides) = runtime_overrides().lock() {
            if data_dir.is_some() {
                overrides.data_dir = data_dir;
            }
            if archive_dir.is_some() {
                overrides.archive_dir = archive_dir;
            }
            if transcripts_dir.is_some() {
                overrides.transcripts_dir = transcripts_dir;
            }
        }
    }

    pub fn speech_home(&self) -> PathBuf {
        self.data_dir.join("speech")
    }

    pub fn transcripts_label(&self) -> String {
        match &self.transcripts_dir {
            Some(path) => path.display().to_string(),
            None => format!(
                "{} (with each archived recording)",
                self.archive_dir.display()
            ),
        }
    }

    pub fn apply_language(&self) {
        crate::i18n::apply(self.language);
    }

    fn normalize(&mut self) {
        if self.data_dir.as_os_str().is_empty() {
            self.data_dir = Self::default_data_dir();
        }
        if self.archive_dir.as_os_str().is_empty() {
            self.archive_dir = Self::default_archive_dir();
        }
        if let Some(path) = &self.transcripts_dir {
            if path.as_os_str().is_empty() {
                self.transcripts_dir = None;
            }
        }
        self.resume.normalize();
    }
}

fn runtime_overrides() -> &'static Mutex<PreferenceOverrides> {
    static OVERRIDES: OnceLock<Mutex<PreferenceOverrides>> = OnceLock::new();
    OVERRIDES.get_or_init(|| Mutex::new(PreferenceOverrides::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_preferences_json() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("preferences.json");
        let prefs = Preferences {
            data_dir: tmp.path().join("data"),
            archive_dir: tmp.path().join("archive"),
            transcripts_dir: Some(tmp.path().join("transcripts")),
            language: Language::Fr,
            resume: ResumeConfig {
                provider: crate::resume::ResumeProvider::Openai,
                base_url: "https://api.openai.com/v1".into(),
                model: "gpt-4o-mini".into(),
                api_key: Some("test-key".into()),
                ..ResumeConfig::default()
            },
        };
        prefs.save_to(&path).unwrap();
        let loaded = Preferences::load_from(&path).unwrap();
        assert_eq!(loaded, prefs);
        assert_eq!(loaded.speech_home(), tmp.path().join("data").join("speech"));
    }

    #[test]
    fn missing_file_uses_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let loaded = Preferences::load_from(&tmp.path().join("missing.json")).unwrap();
        assert_eq!(loaded.transcripts_dir, None);
        assert_eq!(loaded.archive_dir, Preferences::default_archive_dir());
        assert_eq!(loaded.language, Language::System);
    }

    #[test]
    fn missing_language_defaults_to_system() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("preferences.json");
        std::fs::write(
            &path,
            r#"{
              "data_dir": "/tmp/data",
              "archive_dir": "/tmp/archive"
            }"#,
        )
        .unwrap();
        let loaded = Preferences::load_from(&path).unwrap();
        assert_eq!(loaded.language, Language::System);
    }
}
