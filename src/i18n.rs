use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::archive::MemoStatus;
use crate::device::RecordingKind;
use crate::timeline::{MarkerKind, MarkerState, TimelineCounts};

const EN_JSON: &str = include_str!("../locales/en.json");
const FR_JSON: &str = include_str!("../locales/fr.json");

static CURRENT: AtomicU8 = AtomicU8::new(Locale::En as u8);

/// Saved UI language. `System` follows the computer locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    System,
    En,
    Fr,
}

/// Resolved interface locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Locale {
    En = 0,
    Fr = 1,
}

impl Language {
    pub fn from_locale(locale: Locale) -> Self {
        match locale {
            Locale::En => Self::En,
            Locale::Fr => Self::Fr,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::En => "en",
            Self::Fr => "fr",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" | "default" => Some(Self::System),
            "en" | "eng" | "english" => Some(Self::En),
            "fr" | "fra" | "fre" | "french" | "francais" | "français" => Some(Self::Fr),
            other => {
                let code = other
                    .split(['.', '_', '-'])
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match code.as_str() {
                    "en" => Some(Self::En),
                    "fr" => Some(Self::Fr),
                    _ => None,
                }
            }
        }
    }

    pub fn resolve(self) -> Locale {
        match self {
            Self::En => Locale::En,
            Self::Fr => Locale::Fr,
            Self::System => system_locale(),
        }
    }
}

impl Locale {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Fr => "fr",
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Fr,
            _ => Self::En,
        }
    }
}

/// Apply a saved language preference, honoring `PLAUD_UI_LANGUAGE` when set.
pub fn apply(language: Language) {
    let chosen = std::env::var("PLAUD_UI_LANGUAGE")
        .ok()
        .and_then(|value| Language::parse(&value))
        .unwrap_or(language);
    apply_choice(chosen);
}

/// Apply a language chosen in Preferences, ignoring environment overrides.
pub fn apply_choice(language: Language) {
    set_locale(language.resolve());
}

pub fn set_locale(locale: Locale) {
    CURRENT.store(locale as u8, Ordering::Relaxed);
}

pub fn current_locale() -> Locale {
    Locale::from_u8(CURRENT.load(Ordering::Relaxed))
}

pub fn t(key: &str) -> &'static str {
    lookup(current_locale(), key)
}

pub fn tf(key: &str, pairs: &[(&str, &str)]) -> String {
    interpolate(t(key), pairs)
}

pub fn language_name(language: Language) -> &'static str {
    match language {
        Language::System => t("prefs.language.system"),
        Language::En => t("prefs.language.en"),
        Language::Fr => t("prefs.language.fr"),
    }
}

pub fn kind_label(kind: RecordingKind) -> &'static str {
    match kind {
        RecordingKind::Note => t("kind.note"),
        RecordingKind::Call => t("kind.call"),
    }
}

pub fn kind_chip(kind: RecordingKind) -> &'static str {
    match kind {
        RecordingKind::Note => t("kind.note_chip"),
        RecordingKind::Call => t("kind.call_chip"),
    }
}

pub fn kind_title(kind: RecordingKind) -> &'static str {
    match kind {
        RecordingKind::Note => t("kind.note_title"),
        RecordingKind::Call => t("kind.call_title"),
    }
}

pub fn memo_status_label(status: MemoStatus) -> &'static str {
    match status {
        MemoStatus::Inbox => t("status.inbox"),
        MemoStatus::Reviewed => t("status.reviewed"),
        MemoStatus::Archived => t("status.archived"),
    }
}

pub fn marker_kind_label(kind: MarkerKind) -> &'static str {
    match kind {
        MarkerKind::Decision => t("marker.decision"),
        MarkerKind::Exchange => t("marker.exchange"),
        MarkerKind::Status => t("marker.status"),
    }
}

pub fn marker_state_label(state: MarkerState) -> &'static str {
    match state {
        MarkerState::Open => t("marker.open"),
        MarkerState::Done => t("marker.done"),
    }
}

pub fn timeline_counts_label(counts: TimelineCounts) -> String {
    if counts.total() == 0 {
        return t("timeline.no_marks").to_string();
    }
    tf(
        "timeline.counts_detail",
        &[
            (
                "decisions",
                &plural(
                    counts.decisions,
                    "marker.decision_one",
                    "marker.decision_many",
                ),
            ),
            (
                "exchanges",
                &plural(
                    counts.exchanges,
                    "marker.exchange_one",
                    "marker.exchange_many",
                ),
            ),
            (
                "statuses",
                &plural(counts.statuses, "marker.status_one", "marker.status_many"),
            ),
        ],
    )
}

pub fn discussion_count(count: usize) -> String {
    plural(count, "history.one_discussion", "history.many_discussions")
}

pub fn format_month_year(date: NaiveDate) -> String {
    tf(
        "date.month_year",
        &[
            ("month", month_name(date.month())),
            ("year", &date.year().to_string()),
        ],
    )
}

pub fn format_weekday_day_month(date: NaiveDate) -> String {
    tf(
        "date.weekday_day_month",
        &[
            ("weekday", weekday_name(date.weekday().number_from_monday())),
            ("day", &date.day().to_string()),
            ("month", month_name(date.month())),
        ],
    )
}

pub fn format_weekday_day_month_year(date: NaiveDate) -> String {
    tf(
        "date.weekday_day_month_year",
        &[
            ("weekday", weekday_name(date.weekday().number_from_monday())),
            ("day", &date.day().to_string()),
            ("month", month_name(date.month())),
            ("year", &date.year().to_string()),
        ],
    )
}

pub fn format_weekday_day_month_year_time(date: NaiveDate, time: &str) -> String {
    tf(
        "date.weekday_day_month_year_time",
        &[
            ("weekday", weekday_name(date.weekday().number_from_monday())),
            ("day", &date.day().to_string()),
            ("month", month_name(date.month())),
            ("year", &date.year().to_string()),
            ("time", time),
        ],
    )
}

pub fn weekday_short(monday_based: u32) -> &'static str {
    t(match monday_based {
        1 => "weekday.short.1",
        2 => "weekday.short.2",
        3 => "weekday.short.3",
        4 => "weekday.short.4",
        5 => "weekday.short.5",
        6 => "weekday.short.6",
        _ => "weekday.short.7",
    })
}

pub fn format_relative(when: DateTime<Utc>) -> String {
    format_relative_at(when, Utc::now())
}

pub fn format_relative_time(when: DateTime<Utc>) -> String {
    format!("{} · {}", format_relative(when), when.format("%H:%M"))
}

pub fn format_relative_day(date: NaiveDate) -> String {
    format_relative_days((Utc::now().date_naive() - date).num_days())
}

pub fn format_relative_at(when: DateTime<Utc>, now: DateTime<Utc>) -> String {
    format_relative_days((now.date_naive() - when.date_naive()).num_days())
}

fn format_relative_days(days: i64) -> String {
    if days == 0 {
        t("relative.today").to_string()
    } else if days == 1 {
        t("relative.yesterday").to_string()
    } else if days == -1 {
        t("relative.tomorrow").to_string()
    } else if days < 0 {
        format_relative_future((-days) as u32)
    } else if days < 7 {
        tf("relative.days", &[("n", &days.to_string())])
    } else if days < 30 {
        let weeks = (days / 7).max(1);
        if weeks == 1 {
            t("relative.week").to_string()
        } else {
            tf("relative.weeks", &[("n", &weeks.to_string())])
        }
    } else if days < 365 {
        let months = (days / 30).max(1);
        if months == 1 {
            t("relative.month").to_string()
        } else {
            tf("relative.months", &[("n", &months.to_string())])
        }
    } else {
        let years = (days / 365).max(1);
        if years == 1 {
            t("relative.year").to_string()
        } else {
            tf("relative.years", &[("n", &years.to_string())])
        }
    }
}

fn format_relative_future(days: u32) -> String {
    if days < 7 {
        tf("relative.in_days", &[("n", &days.to_string())])
    } else if days < 30 {
        let weeks = (days / 7).max(1);
        if weeks == 1 {
            t("relative.in_week").to_string()
        } else {
            tf("relative.in_weeks", &[("n", &weeks.to_string())])
        }
    } else if days < 365 {
        let months = (days / 30).max(1);
        if months == 1 {
            t("relative.in_month").to_string()
        } else {
            tf("relative.in_months", &[("n", &months.to_string())])
        }
    } else {
        let years = (days / 365).max(1);
        if years == 1 {
            t("relative.in_year").to_string()
        } else {
            tf("relative.in_years", &[("n", &years.to_string())])
        }
    }
}

pub fn format_gap(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        tf(
            "gap.days",
            &[("days", &days.to_string()), ("hours", &hours.to_string())],
        )
    } else if hours > 0 {
        tf(
            "gap.hours",
            &[
                ("hours", &hours.to_string()),
                ("minutes", &format!("{minutes:02}")),
            ],
        )
    } else if minutes > 0 {
        tf("gap.minutes", &[("minutes", &minutes.to_string())])
    } else {
        tf("gap.seconds", &[("seconds", &seconds.to_string())])
    }
}

pub fn transcripts_label(archive_dir: &str, transcripts_dir: Option<&str>) -> String {
    match transcripts_dir {
        Some(path) => path.to_string(),
        None => tf(
            "prefs.transcripts_with_archive",
            &[("archive", archive_dir)],
        ),
    }
}

fn plural(count: usize, one_key: &str, many_key: &str) -> String {
    let singular = match current_locale() {
        Locale::Fr => count <= 1,
        Locale::En => count == 1,
    };
    tf(
        if singular { one_key } else { many_key },
        &[("n", &count.to_string())],
    )
}

fn month_name(month: u32) -> &'static str {
    t(match month {
        1 => "month.1",
        2 => "month.2",
        3 => "month.3",
        4 => "month.4",
        5 => "month.5",
        6 => "month.6",
        7 => "month.7",
        8 => "month.8",
        9 => "month.9",
        10 => "month.10",
        11 => "month.11",
        _ => "month.12",
    })
}

fn weekday_name(monday_based: u32) -> &'static str {
    t(match monday_based {
        1 => "weekday.1",
        2 => "weekday.2",
        3 => "weekday.3",
        4 => "weekday.4",
        5 => "weekday.5",
        6 => "weekday.6",
        _ => "weekday.7",
    })
}

fn lookup(locale: Locale, key: &str) -> &'static str {
    catalogs()
        .get(locale)
        .and_then(|catalog| catalog.get(key))
        .or_else(|| catalogs().en.get(key))
        .map(String::as_str)
        .unwrap_or("")
}

fn interpolate(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut text = template.to_string();
    for (name, value) in pairs {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

fn system_locale() -> Locale {
    for key in ["PLAUD_UI_LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(value) = std::env::var(key) else {
            continue;
        };
        if let Some(language) = Language::parse(&value) {
            if language != Language::System {
                return language.resolve();
            }
        }
    }
    Locale::En
}

struct Catalogs {
    en: BTreeMap<String, String>,
    fr: BTreeMap<String, String>,
}

impl Catalogs {
    fn get(&self, locale: Locale) -> Option<&BTreeMap<String, String>> {
        Some(match locale {
            Locale::En => &self.en,
            Locale::Fr => &self.fr,
        })
    }
}

fn catalogs() -> &'static Catalogs {
    static CATALOGS: OnceLock<Catalogs> = OnceLock::new();
    CATALOGS.get_or_init(|| Catalogs {
        en: parse_catalog(EN_JSON),
        fr: parse_catalog(FR_JSON),
    })
}

fn parse_catalog(text: &str) -> BTreeMap<String, String> {
    serde_json::from_str(text).expect("locale catalog must be valid JSON")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static LOCALE_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn catalogs_share_the_same_keys() {
        let catalogs = catalogs();
        let missing_fr: Vec<_> = catalogs
            .en
            .keys()
            .filter(|key| !catalogs.fr.contains_key(*key))
            .cloned()
            .collect();
        let missing_en: Vec<_> = catalogs
            .fr
            .keys()
            .filter(|key| !catalogs.en.contains_key(*key))
            .cloned()
            .collect();
        assert!(missing_fr.is_empty(), "French missing keys: {missing_fr:?}");
        assert!(
            missing_en.is_empty(),
            "English missing keys: {missing_en:?}"
        );
        for (key, value) in catalogs.en.iter().chain(catalogs.fr.iter()) {
            assert!(!value.trim().is_empty(), "empty translation for {key}");
        }
    }

    #[test]
    fn interpolates_placeholders() {
        let _guard = LOCALE_LOCK.lock().unwrap();
        set_locale(Locale::En);
        assert_eq!(tf("header.serial", &[("serial", "ABC")]), "serial ABC");
        set_locale(Locale::Fr);
        assert_eq!(t("menu.file"), "Fichier");
        set_locale(Locale::En);
    }

    #[test]
    fn parses_language_codes() {
        assert_eq!(Language::parse("system"), Some(Language::System));
        assert_eq!(Language::parse("en_US.UTF-8"), Some(Language::En));
        assert_eq!(Language::parse("fr_FR"), Some(Language::Fr));
        assert_eq!(Language::parse("french"), Some(Language::Fr));
    }

    #[test]
    fn french_uses_singular_for_zero() {
        let _guard = LOCALE_LOCK.lock().unwrap();
        set_locale(Locale::Fr);
        assert_eq!(discussion_count(0), "0 discussion");
        assert_eq!(discussion_count(1), "1 discussion");
        set_locale(Locale::En);
        assert_eq!(discussion_count(0), "0 discussions");
        assert_eq!(discussion_count(1), "1 discussion");
    }

    #[test]
    fn formats_relative_dates() {
        let _guard = LOCALE_LOCK.lock().unwrap();
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        set_locale(Locale::Fr);
        assert_eq!(
            format_relative_at(now - chrono::Duration::days(7), now),
            "il y a 1 semaine"
        );
        assert_eq!(
            format_relative_at(now - chrono::Duration::days(30), now),
            "il y a 1 mois"
        );
        set_locale(Locale::En);
        assert_eq!(
            format_relative_at(now - chrono::Duration::days(1), now),
            "yesterday"
        );
    }
}
