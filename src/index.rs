use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

use crate::archive::{Archive, ArchivedRecording};
use crate::error::Result;
use crate::speech::load_archived_transcript;

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "if", "then", "of", "to", "in", "on", "for", "with",
    "at", "by", "from", "as", "is", "are", "was", "were", "be", "been", "it", "this", "that",
    "these", "those", "i", "you", "he", "she", "we", "they", "me", "my", "your", "our", "their",
    "not", "no", "yes", "do", "does", "did", "so", "than", "too", "very", "can", "will", "just",
];

/// Ranked archive search hit from FTS5 plus TF-IDF.
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub id: String,
    pub title: String,
    pub topic: String,
    pub project: String,
    pub snippet: String,
    pub score: f64,
    pub fts_score: f64,
    pub tfidf_score: f64,
}

/// SQLite archive index stored as `{archive}/archive.sqlite`.
#[derive(Debug, Clone)]
pub struct SearchIndex {
    path: PathBuf,
}

impl SearchIndex {
    pub fn open(archive_root: impl AsRef<Path>) -> Result<Self> {
        let path = archive_root.as_ref().join("archive.sqlite");
        let index = Self { path };
        index.with_conn(init_schema)?;
        Ok(index)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rebuild(&self, archive: &Archive) -> Result<usize> {
        let catalog = archive.load_catalog()?;
        self.with_conn(|conn| {
            conn.execute_batch(
                "DELETE FROM documents;
                 DELETE FROM documents_fts;
                 DELETE FROM term_tf;
                 DELETE FROM term_df;
                 DELETE FROM meta;",
            )?;
            Ok(())
        })?;
        for recording in &catalog.recordings {
            self.upsert(archive, recording)?;
        }
        self.refresh_idf()?;
        Ok(catalog.recordings.len())
    }

    pub fn upsert(&self, archive: &Archive, recording: &ArchivedRecording) -> Result<()> {
        let transcript = load_archived_transcript(archive, recording)
            .ok()
            .flatten()
            .map(|item| item.text)
            .unwrap_or_default();
        let timeline = crate::timeline::load_archived_timeline(archive, recording)
            .ok()
            .map(|item| {
                item.markers
                    .iter()
                    .map(|marker| {
                        format!(
                            "{} {} {} {}",
                            marker.kind, marker.state, marker.title, marker.note
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let transcript = if timeline.is_empty() {
            transcript
        } else if transcript.is_empty() {
            timeline.clone()
        } else {
            format!("{transcript}\n{timeline}")
        };
        let tags = recording.memo.tags.join(" ");
        let people = recording.memo.people.join(" ");
        let body = [
            recording.memo.title.as_str(),
            recording.memo.topic.as_str(),
            recording.memo.project.as_str(),
            tags.as_str(),
            people.as_str(),
            recording.memo.summary.as_str(),
            recording.memo.notes.as_str(),
            transcript.as_str(),
            timeline.as_str(),
        ]
        .join("\n");
        let tokens = tokenize(&body);
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            remove_document(&tx, &recording.id)?;
            tx.execute(
                "INSERT INTO documents (
                    id, kind, started_at, duration_secs, title, topic, project, tags, people,
                    summary, notes, transcript, status, relative_dir
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    recording.id,
                    recording.kind.as_str(),
                    recording.started_at.to_rfc3339(),
                    recording.duration_secs,
                    recording.memo.title,
                    recording.memo.topic,
                    recording.memo.project,
                    recording.memo.tags.join(", "),
                    recording.memo.people.join(", "),
                    recording.memo.summary,
                    recording.memo.notes,
                    transcript,
                    recording.memo.status.as_str(),
                    recording.relative_dir,
                ],
            )?;
            tx.execute(
                "INSERT INTO documents_fts (
                    id, title, topic, project, tags, people, summary, notes, transcript
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    recording.id,
                    recording.memo.title,
                    recording.memo.topic,
                    recording.memo.project,
                    recording.memo.tags.join(" "),
                    recording.memo.people.join(" "),
                    recording.memo.summary,
                    recording.memo.notes,
                    transcript,
                ],
            )?;
            let mut tf: HashMap<String, usize> = HashMap::new();
            for token in &tokens {
                *tf.entry(token.clone()).or_insert(0) += 1;
            }
            let length = tokens.len().max(1) as f64;
            for (term, count) in tf {
                tx.execute(
                    "INSERT INTO term_tf (doc_id, term, tf) VALUES (?1, ?2, ?3)",
                    params![recording.id, term, count as f64 / length],
                )?;
            }
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('dirty_idf', '1')
                 ON CONFLICT(key) DO UPDATE SET value = '1'",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        self.refresh_idf()?;
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<SearchHit>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, topic, project, summary
                 FROM documents
                 ORDER BY started_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(SearchHit {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    topic: row.get(2)?,
                    project: row.get(3)?,
                    snippet: row.get::<_, String>(4)?,
                    score: 0.0,
                    fts_score: 0.0,
                    tfidf_score: 0.0,
                })
            })?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let query = query.trim();
        if query.is_empty() {
            let mut rows = self.list()?;
            rows.truncate(limit.max(1));
            return Ok(rows);
        }
        self.refresh_idf()?;
        let tokens = tokenize(query);
        let fts_query = fts_match_query(&tokens, query);
        self.with_conn(|conn| {
            let mut fts_scores: HashMap<String, f64> = HashMap::new();
            if !fts_query.is_empty() {
                let mut stmt = conn.prepare(
                    "SELECT id, bm25(documents_fts) FROM documents_fts WHERE documents_fts MATCH ?1",
                )?;
                let rows = stmt.query_map(params![fts_query], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
                })?;
                for row in rows {
                    let (id, rank) = row?;
                    // bm25() is lower-is-better; invert into a positive score.
                    fts_scores.insert(id, 1.0 / (1.0 + rank.abs()));
                }
            }

            let tfidf_scores = tfidf_scores(conn, &tokens)?;
            let mut ids: HashSet<String> = fts_scores.keys().cloned().collect();
            ids.extend(tfidf_scores.keys().cloned());
            if ids.is_empty() {
                return Ok(Vec::new());
            }

            let max_fts = fts_scores.values().copied().fold(0.0, f64::max).max(1e-9);
            let max_tfidf = tfidf_scores.values().copied().fold(0.0, f64::max).max(1e-9);
            let mut hits = Vec::new();
            for id in ids {
                let fts = fts_scores.get(&id).copied().unwrap_or(0.0) / max_fts;
                let tfidf = tfidf_scores.get(&id).copied().unwrap_or(0.0) / max_tfidf;
                let score = 0.55 * fts + 0.45 * tfidf;
                if score <= 0.0 {
                    continue;
                }
                let mut stmt = conn.prepare(
                    "SELECT title, topic, project, summary, notes FROM documents WHERE id = ?1",
                )?;
                let row = stmt
                    .query_row(params![id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                        ))
                    })
                    .optional()?;
                let Some((title, topic, project, summary, notes)) = row else {
                    continue;
                };
                hits.push(SearchHit {
                    id,
                    title,
                    topic,
                    project,
                    snippet: snippet_for(query, &summary, &notes),
                    score,
                    fts_score: fts,
                    tfidf_score: tfidf,
                });
            }
            hits.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.id.cmp(&b.id))
            });
            hits.truncate(limit.max(1));
            Ok(hits)
        })
    }

    fn refresh_idf(&self) -> Result<()> {
        self.with_conn(|conn| {
            let dirty: Option<String> = conn
                .query_row(
                    "SELECT value FROM meta WHERE key = 'dirty_idf'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            if dirty.as_deref() != Some("1") {
                let n: i64 =
                    conn.query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))?;
                if n == 0 {
                    return Ok(());
                }
                let df_n: i64 =
                    conn.query_row("SELECT COUNT(*) FROM term_df", [], |row| row.get(0))?;
                if df_n > 0 {
                    return Ok(());
                }
            }
            conn.execute_batch("DELETE FROM term_df;")?;
            conn.execute(
                "INSERT INTO term_df (term, df)
                 SELECT term, COUNT(*) FROM term_tf GROUP BY term",
                [],
            )?;
            let n_docs: i64 =
                conn.query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))?;
            conn.execute(
                "INSERT INTO meta (key, value) VALUES ('n_docs', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![n_docs.to_string()],
            )?;
            conn.execute(
                "INSERT INTO meta (key, value) VALUES ('dirty_idf', '0')
                 ON CONFLICT(key) DO UPDATE SET value = '0'",
                [],
            )?;
            Ok(())
        })
    }

    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&self.path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        init_schema(&conn)?;
        f(&conn)
    }
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE IF NOT EXISTS documents (
            id TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            started_at TEXT NOT NULL,
            duration_secs REAL NOT NULL,
            title TEXT NOT NULL,
            topic TEXT NOT NULL DEFAULT '',
            project TEXT NOT NULL DEFAULT '',
            tags TEXT NOT NULL DEFAULT '',
            people TEXT NOT NULL DEFAULT '',
            summary TEXT NOT NULL DEFAULT '',
            notes TEXT NOT NULL DEFAULT '',
            transcript TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'inbox',
            relative_dir TEXT NOT NULL DEFAULT ''
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5(
            id UNINDEXED,
            title,
            topic,
            project,
            tags,
            people,
            summary,
            notes,
            transcript
         );
         CREATE TABLE IF NOT EXISTS term_tf (
            doc_id TEXT NOT NULL,
            term TEXT NOT NULL,
            tf REAL NOT NULL,
            PRIMARY KEY (doc_id, term)
         );
         CREATE TABLE IF NOT EXISTS term_df (
            term TEXT PRIMARY KEY,
            df INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
         );",
    )?;
    Ok(())
}

fn remove_document(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM documents WHERE id = ?1", params![id])?;
    conn.execute("DELETE FROM documents_fts WHERE id = ?1", params![id])?;
    conn.execute("DELETE FROM term_tf WHERE doc_id = ?1", params![id])?;
    Ok(())
}

fn tfidf_scores(conn: &Connection, tokens: &[String]) -> Result<HashMap<String, f64>> {
    let mut scores = HashMap::new();
    if tokens.is_empty() {
        return Ok(scores);
    }
    let n_docs: f64 = conn
        .query_row("SELECT value FROM meta WHERE key = 'n_docs'", [], |row| {
            row.get::<_, String>(0)
        })
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| {
            conn.query_row("SELECT COUNT(*) FROM documents", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap_or(0) as f64
        })
        .max(1.0);

    let mut query_tf: HashMap<String, f64> = HashMap::new();
    for token in tokens {
        *query_tf.entry(token.clone()).or_insert(0.0) += 1.0;
    }
    let qlen = tokens.len() as f64;
    for value in query_tf.values_mut() {
        *value /= qlen;
    }

    let mut query_vec: HashMap<String, f64> = HashMap::new();
    let mut query_norm = 0.0;
    for (term, tf) in &query_tf {
        let df: f64 = conn
            .query_row(
                "SELECT df FROM term_df WHERE term = ?1",
                params![term],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0) as f64;
        let idf = ((n_docs + 1.0) / (df + 1.0)).ln() + 1.0;
        let weight = tf * idf;
        query_norm += weight * weight;
        query_vec.insert(term.clone(), weight);
    }
    query_norm = query_norm.sqrt().max(1e-9);

    let mut stmt = conn.prepare("SELECT doc_id, term, tf FROM term_tf")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, f64>(2)?,
        ))
    })?;
    let mut docs: HashMap<String, HashMap<String, f64>> = HashMap::new();
    for row in rows {
        let (doc_id, term, tf) = row?;
        docs.entry(doc_id).or_default().insert(term, tf);
    }
    for (doc_id, tf_map) in docs {
        let mut dot = 0.0;
        let mut doc_norm = 0.0;
        for (term, tf) in &tf_map {
            let df: f64 = conn
                .query_row(
                    "SELECT df FROM term_df WHERE term = ?1",
                    params![term],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0) as f64;
            let idf = ((n_docs + 1.0) / (df + 1.0)).ln() + 1.0;
            let weight = tf * idf;
            doc_norm += weight * weight;
            if let Some(qw) = query_vec.get(term) {
                dot += qw * weight;
            }
        }
        let denom = query_norm * doc_norm.sqrt().max(1e-9);
        if denom > 0.0 && dot > 0.0 {
            scores.insert(doc_id, dot / denom);
        }
    }
    Ok(scores)
}

pub fn tokenize(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .map(|token| token.to_ascii_lowercase())
        .filter(|token| token.len() > 1 && !STOPWORDS.contains(&token.as_str()))
        .collect()
}

fn fts_match_query(tokens: &[String], raw: &str) -> String {
    if tokens.is_empty() {
        let cleaned: String = raw
            .chars()
            .filter(|ch| ch.is_alphanumeric() || ch.is_whitespace())
            .collect();
        return cleaned
            .split_whitespace()
            .map(|token| format!("\"{token}\""))
            .collect::<Vec<_>>()
            .join(" AND ");
    }
    tokens
        .iter()
        .map(|token| format!("\"{token}\"*"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn snippet_for(query: &str, summary: &str, notes: &str) -> String {
    let haystack = if !summary.trim().is_empty() {
        summary
    } else {
        notes
    };
    let lower = haystack.to_ascii_lowercase();
    let needle = query.to_ascii_lowercase();
    if let Some(at) = lower.find(needle.trim()) {
        let start = at.saturating_sub(40);
        let end = (at + needle.len() + 80).min(haystack.len());
        return slice_chars(haystack, start, end).trim().to_string();
    }
    haystack.chars().take(160).collect()
}

fn slice_chars(text: &str, start: usize, end: usize) -> String {
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{Catalog, Memo, MemoStatus};
    use crate::device::RecordingKind;
    use chrono::{TimeZone, Utc};

    fn sample_recording(id: &str, title: &str, topic: &str, notes: &str) -> ArchivedRecording {
        ArchivedRecording {
            id: id.into(),
            kind: RecordingKind::Note,
            started_at: Utc.with_ymd_and_hms(2026, 11, 10, 15, 40, 8).unwrap(),
            duration_secs: 12.0,
            frame_count: 600,
            size_bytes: 48000,
            sha256: id.into(),
            source_name: format!("{id}.ASR"),
            device_serial: "TEST".into(),
            relative_dir: format!("recordings/notes/2026/11/10/{id}"),
            archived_at: Utc::now(),
            memo: Memo {
                title: title.into(),
                topic: topic.into(),
                tags: vec!["note".into()],
                people: vec!["Alex".into()],
                project: "Plaud".into(),
                summary: format!("Summary about {topic}"),
                notes: notes.into(),
                status: MemoStatus::Inbox,
            },
        }
    }

    #[test]
    fn indexes_and_ranks_with_fts_and_tfidf() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = Archive::open(tmp.path()).unwrap();
        let first = sample_recording(
            "1",
            "Budget meeting",
            "finance",
            "We reviewed the quarterly budget and hiring plan.",
        );
        let second = sample_recording(
            "2",
            "Kitchen notes",
            "home",
            "Buy oat milk and replace the kitchen lamp.",
        );
        archive
            .save_catalog(&Catalog {
                version: 1,
                updated_at: Utc::now(),
                recordings: vec![first, second],
            })
            .unwrap();
        let index = SearchIndex::open(tmp.path()).unwrap();
        assert_eq!(index.rebuild(&archive).unwrap(), 2);
        let hits = index.search("quarterly budget", 5).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].id, "1");
        assert!(hits[0].score > 0.0);
        let listed = index.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(tmp.path().join("archive.sqlite").is_file());
    }
}
