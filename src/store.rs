//! SQLite index over the vault: raw file bookkeeping, normalized sessions/messages, and FTS5 search.
//! Everything except `raw_files` can be rebuilt from the vault with `akashic reindex`.
//!
//! Write path is idempotent: `begin_session(start_seq)` deletes any rows at or after `start_seq`
//! before new ones are inserted, so a sync interrupted between commits never duplicates messages.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::model::{Cursor, Message, PARSER_VERSION, Session};

const SCHEMA_VERSION: i64 = 3;

/// Texts at least this long are stored zstd-compressed.
const COMPRESS_MIN: usize = 256;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS raw_files (
    logical_key  TEXT PRIMARY KEY,
    source       TEXT NOT NULL,
    kind         TEXT NOT NULL,
    src_path     TEXT NOT NULL,
    src_size     INTEGER NOT NULL,
    src_mtime    INTEGER NOT NULL,
    vault_size   INTEGER NOT NULL,
    sha256       TEXT NOT NULL,
    first_seen   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    last_synced  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);
CREATE TABLE IF NOT EXISTS sessions (
    sid            INTEGER PRIMARY KEY,
    id             TEXT NOT NULL UNIQUE,
    source         TEXT NOT NULL,
    native_id      TEXT NOT NULL,
    parent_id      TEXT,
    title          TEXT,
    cwd            TEXT,
    git_repo       TEXT,
    git_branch     TEXT,
    git_commit     TEXT,
    model          TEXT,
    tool_version   TEXT,
    started_at     TEXT,
    updated_at     TEXT,
    message_count  INTEGER NOT NULL DEFAULT 0,
    raw_key        TEXT NOT NULL UNIQUE,
    parser_version INTEGER NOT NULL DEFAULT 0,
    cursor         TEXT
);
CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at);
CREATE TABLE IF NOT EXISTS messages (
    id           INTEGER PRIMARY KEY,
    sid          INTEGER NOT NULL,
    seq          INTEGER NOT NULL,
    native_id    TEXT,
    parent_id    TEXT,
    role         TEXT NOT NULL,
    kind         TEXT NOT NULL,
    ts           TEXT,
    model        TEXT,
    tool_name    TEXT,
    tool_call_id TEXT,
    -- Exactly one of text / ztext (zstd-compressed UTF-8) is set.
    text         TEXT,
    ztext        BLOB,
    raw_line     INTEGER NOT NULL,
    raw_offset   INTEGER NOT NULL,
    UNIQUE (sid, seq)
);
-- Contentless: the index holds only tokens; text lives (compressed) in `messages`.
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    text, content = '', contentless_delete = 1, tokenize = 'unicode61 remove_diacritics 2'
);
"#;

#[derive(Debug, Clone)]
pub struct RawFile {
    pub logical_key: String,
    pub source: String,
    pub kind: String,
    pub src_path: String,
    pub src_size: i64,
    pub src_mtime: i64,
    pub vault_size: i64,
    pub sha256: String,
}

/// What a previous sync recorded for a session: enough to resume parsing.
#[derive(Debug, Clone)]
pub struct SessionState {
    pub session: Session,
    pub cursor: Option<Cursor>,
    pub parser_version: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionRow {
    #[serde(flatten)]
    pub session: Session,
    pub message_count: i64,
    pub raw_key: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SearchHit {
    pub session_id: String,
    pub seq: i64,
    pub role: String,
    pub kind: String,
    pub ts: Option<String>,
    pub snippet: String,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Stats {
    pub sessions_by_source: Vec<(String, i64)>,
    pub messages: i64,
    pub raw_files: i64,
    /// Total size of the archived content (uncompressed).
    pub archived_bytes: i64,
    /// Files whose source is gone (e.g. deleted by Claude Code's cleanup) but live on in the vault.
    pub preserved_only_in_vault: i64,
    pub oldest: Option<String>,
    pub newest: Option<String>,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.execute_batch(
            // page_size must precede WAL and only affects a new file: larger pages pack
            // compressed rows and FTS segments with less waste.
            "PRAGMA page_size=16384; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;
             PRAGMA cache_size=-65536; PRAGMA mmap_size=268435456; PRAGMA foreign_keys=OFF;",
        )?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < SCHEMA_VERSION {
            // Index tables are derived data: drop and let the next sync rebuild them from the vault.
            conn.execute_batch(
                "DROP TABLE IF EXISTS messages_fts; DROP TABLE IF EXISTS messages;
                 DROP TABLE IF EXISTS sessions;",
            )?;
        }
        let fresh = version < SCHEMA_VERSION;
        conn.execute_batch(SCHEMA)?;
        if fresh {
            // Merge full-text segments less eagerly while writing: measured ~25% faster bulk
            // imports with no loss in query speed. Stored in the FTS config, so set once.
            conn.execute(
                "INSERT INTO messages_fts (messages_fts, rank) VALUES ('automerge', 16)",
                [],
            )?;
            // Buffer 64 MiB of pending tokens in memory before writing a segment (default 1 MiB):
            // fewer, larger segments to merge; measured ~2x faster bulk imports.
            conn.execute(
                "INSERT INTO messages_fts (messages_fts, rank) VALUES ('hashsize', 67108864)",
                [],
            )?;
        }
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
        Ok(Self { conn })
    }

    /// Set an FTS5 configuration option (e.g. `automerge`, `crisismerge`).
    pub fn fts_config(&self, key: &str, value: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO messages_fts (messages_fts, rank) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn begin(&self) -> Result<()> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(())
    }

    pub fn commit(&self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    pub fn raw_file(&self, key: &str) -> Result<Option<RawFile>> {
        Ok(self
            .conn
            .query_row(
                &format!("{RAW_SELECT} WHERE logical_key = ?1"),
                [key],
                raw_row,
            )
            .optional()?)
    }

    pub fn all_raw_files(&self) -> Result<Vec<RawFile>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{RAW_SELECT} ORDER BY logical_key"))?;
        let rows = stmt.query_map([], raw_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn raw_files_by_key(&self) -> Result<HashMap<String, RawFile>> {
        Ok(self
            .all_raw_files()?
            .into_iter()
            .map(|f| (f.logical_key.clone(), f))
            .collect())
    }

    pub fn upsert_raw_file(&self, f: &RawFile) -> Result<()> {
        // UPDATE-then-INSERT instead of an UPSERT: see `begin_session` (FTS5 savepoint flushes).
        let updated = self
            .conn
            .prepare_cached(
                "UPDATE raw_files SET source = ?2, kind = ?3, src_path = ?4, src_size = ?5, src_mtime = ?6,
                   vault_size = ?7, sha256 = ?8, last_synced = strftime('%Y-%m-%dT%H:%M:%SZ','now')
                 WHERE logical_key = ?1",
            )?
            .execute(params![
                f.logical_key, f.source, f.kind, f.src_path, f.src_size, f.src_mtime, f.vault_size,
                f.sha256
            ])?;
        if updated == 0 {
            self.conn
                .prepare_cached(
                    "INSERT INTO raw_files (logical_key, source, kind, src_path, src_size, src_mtime,
                       vault_size, sha256) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )?
                .execute(params![
                    f.logical_key, f.source, f.kind, f.src_path, f.src_size, f.src_mtime,
                    f.vault_size, f.sha256
                ])?;
        }
        Ok(())
    }

    /// Parse state for every session, keyed by its vault key.
    pub fn session_states(&self) -> Result<HashMap<String, SessionState>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SESSION_SELECT_COLS}, parser_version, cursor FROM sessions"
        ))?;
        let rows = stmt.query_map([], |r| {
            let row = session_row(r)?;
            let cursor: Option<String> = r.get(16)?;
            Ok((
                row.raw_key.clone(),
                SessionState {
                    session: row.session,
                    parser_version: r.get(15)?,
                    cursor: cursor.and_then(|c| serde_json::from_str(&c).ok()),
                },
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Start (or resume) writing a session: returns its integer key and drops any messages at or
    /// after `start_seq` left by an interrupted run.
    pub fn begin_session(&self, session: &Session, raw_key: &str, start_seq: i64) -> Result<i64> {
        // A plain lookup plus a plain single-row INSERT on purpose: an UPSERT (or any statement
        // needing a statement journal) opens a savepoint, and FTS5 flushes its pending in-memory
        // index on every savepoint, which made bulk imports ~25% slower.
        let existing: Option<i64> = self
            .conn
            .prepare_cached("SELECT sid FROM sessions WHERE id = ?1")?
            .query_row([&session.id], |r| r.get(0))
            .optional()?;
        let sid = match existing {
            Some(sid) => sid,
            None => {
                self.conn
                    .prepare_cached(
                        "INSERT INTO sessions (id, source, native_id, raw_key) VALUES (?1, ?2, ?3, ?4)",
                    )?
                    .execute(params![session.id, session.source, session.native_id, raw_key])?;
                self.conn.last_insert_rowid()
            }
        };
        // Normally there is nothing to remove (a new session, or a clean resume). Leftovers only
        // exist after an interrupted run; delete them by rowid, which FTS5 resolves by lookup
        // (an `IN (subquery)` constraint would scan the whole full-text index).
        let stale: Vec<i64> = self
            .conn
            .prepare_cached("SELECT id FROM messages WHERE sid = ?1 AND seq >= ?2")?
            .query_map(params![sid, start_seq], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if !stale.is_empty() {
            let mut fts = self
                .conn
                .prepare_cached("DELETE FROM messages_fts WHERE rowid = ?1")?;
            for id in &stale {
                fts.execute([id])?;
            }
            self.conn
                .prepare_cached("DELETE FROM messages WHERE sid = ?1 AND seq >= ?2")?
                .execute(params![sid, start_seq])?;
        }
        Ok(sid)
    }

    pub fn insert_messages(&self, sid: i64, messages: &[Packed]) -> Result<()> {
        let mut insert = self.conn.prepare_cached(
            "INSERT INTO messages (sid, seq, native_id, parent_id, role, kind, ts, model, tool_name,
               tool_call_id, text, ztext, raw_line, raw_offset)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )?;
        let mut fts = self
            .conn
            .prepare_cached("INSERT INTO messages_fts (rowid, text) VALUES (?1, ?2)")?;
        for Packed { message: m, ztext } in messages {
            let plain = if ztext.is_some() { None } else { Some(&m.text) };
            insert.execute(params![
                sid,
                m.seq,
                m.native_id,
                m.parent_id,
                m.role,
                m.kind,
                m.ts,
                m.model,
                m.tool_name,
                m.tool_call_id,
                plain,
                ztext,
                m.raw_line,
                m.raw_offset
            ])?;
            fts.execute(params![self.conn.last_insert_rowid(), m.text])?;
        }
        Ok(())
    }

    pub fn finish_session(&self, sid: i64, s: &Session, cursor: &Cursor) -> Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE sessions SET parent_id = ?2, title = ?3, cwd = ?4, git_repo = ?5, git_branch = ?6,
                   git_commit = ?7, model = ?8, tool_version = ?9, started_at = ?10, updated_at = ?11,
                   message_count = ?12, parser_version = ?13, cursor = ?14
                 WHERE sid = ?1",
            )?
            .execute(params![
                sid, s.parent_id, s.title, s.cwd, s.git_repo, s.git_branch, s.git_commit, s.model,
                s.tool_version, s.started_at, s.updated_at, cursor.next_seq, PARSER_VERSION,
                serde_json::to_string(cursor)?
            ])?;
        Ok(())
    }

    /// Remove every session and message (raw file bookkeeping is kept).
    pub fn clear_index(&self) -> Result<()> {
        self.conn.execute_batch(
            "INSERT INTO messages_fts (messages_fts) VALUES ('delete-all');
             DELETE FROM messages; DELETE FROM sessions;",
        )?;
        Ok(())
    }

    /// Merge FTS segments and reclaim space; worth running after large syncs.
    pub fn optimize(&self) -> Result<()> {
        self.conn.execute_batch(
            "INSERT INTO messages_fts (messages_fts) VALUES ('optimize');
             PRAGMA wal_checkpoint(TRUNCATE); VACUUM; PRAGMA optimize;",
        )?;
        Ok(())
    }

    pub fn list_sessions(&self, source: Option<&str>, limit: i64) -> Result<Vec<SessionRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SESSION_SELECT_COLS} FROM sessions WHERE (?1 IS NULL OR source = ?1)
             ORDER BY COALESCE(updated_at, started_at) DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![source, limit], session_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Find one session by full id, native id, or a unique prefix of either.
    pub fn find_session(&self, needle: &str) -> Result<SessionRow> {
        let mut stmt = self.conn.prepare(&format!(
            "{SESSION_SELECT_COLS} FROM sessions
             WHERE id = ?1 OR native_id = ?1 OR substr(id, 1, length(?1)) = ?1
                OR substr(native_id, 1, length(?1)) = ?1
             ORDER BY (id = ?1 OR native_id = ?1) DESC, length(id) LIMIT 50"
        ))?;
        let rows: Vec<SessionRow> = stmt
            .query_map(params![needle], session_row)?
            .collect::<Result<_, _>>()?;
        let Some(first) = rows.first() else {
            bail!("no session matches '{needle}'");
        };
        let exact = first.session.id == needle || first.session.native_id == needle;
        // A prefix that matches a session and only its own subagents means that session.
        let family = rows.iter().all(|r| {
            r.session.id == first.session.id
                || r.session.id.starts_with(&format!("{}/", first.session.id))
        });
        if exact || family {
            return Ok(first.clone());
        }
        bail!(
            "'{needle}' matches several sessions: {}",
            rows.iter()
                .take(8)
                .map(|r| r.session.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    /// The rollout a Codex thread currently uses. Editing an earlier prompt (`thread/revert`)
    /// moves the thread to a new `<thread>_<rollout>` file and leaves the old one as history;
    /// the newest file (the timestamp leads the file name) is the one Codex resumes.
    pub fn current_codex_rollout(&self, thread_id: &str) -> Result<Option<SessionRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SESSION_SELECT_COLS} FROM sessions
             WHERE source = 'codex' AND parent_id IS NULL
               AND (native_id = ?1 OR substr(native_id, 1, length(?1) + 1) = ?1 || '_')
             ORDER BY raw_key DESC LIMIT 1"
        ))?;
        let mut rows = stmt.query_map(params![thread_id], session_row)?;
        Ok(rows.next().transpose()?)
    }

    pub fn messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.seq, m.native_id, m.parent_id, m.role, m.kind, m.ts, m.model, m.tool_name,
                    m.tool_call_id, m.text, m.ztext, m.raw_line, m.raw_offset
             FROM messages m JOIN sessions s ON s.sid = m.sid WHERE s.id = ?1 ORDER BY m.seq",
        )?;
        let rows = stmt.query_map([session_id], |r| {
            Ok(Message {
                seq: r.get(0)?,
                native_id: r.get(1)?,
                parent_id: r.get(2)?,
                role: r.get(3)?,
                kind: r.get(4)?,
                ts: r.get(5)?,
                model: r.get(6)?,
                tool_name: r.get(7)?,
                tool_call_id: r.get(8)?,
                text: unpack(r.get(9)?, r.get(10)?),
                raw_line: r.get(11)?,
                raw_offset: r.get(12)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Vault key and byte offset of the raw line behind one message.
    pub fn raw_location(&self, session_id: &str, seq: i64) -> Result<(String, u64)> {
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT s.raw_key, m.raw_offset FROM messages m JOIN sessions s ON s.sid = m.sid
                 WHERE s.id = ?1 AND m.seq = ?2",
                params![session_id, seq],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((key, offset)) => Ok((key, offset as u64)),
            None => bail!("session {session_id} has no message #{seq}"),
        }
    }

    /// Full-text search. Plain words are matched as-is; if the query is not valid FTS5
    /// syntax it is retried as a quoted phrase.
    pub fn search(&self, query: &str, source: Option<&str>, limit: i64) -> Result<Vec<SearchHit>> {
        self.search_with(
            query,
            source,
            limit,
            SearchOrder::Relevance {
                candidates: Some(RANK_CANDIDATES),
            },
        )
    }

    /// Like `search`, but newest-archived first. Streams from the index, so it stays fast for
    /// very common terms in very large archives.
    pub fn search_recent(
        &self,
        query: &str,
        source: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SearchHit>> {
        self.search_with(query, source, limit, SearchOrder::Recent)
    }

    pub fn search_with(
        &self,
        query: &str,
        source: Option<&str>,
        limit: i64,
        order: SearchOrder,
    ) -> Result<Vec<SearchHit>> {
        match self.search_raw(query, source, limit, order) {
            Ok(hits) => Ok(hits),
            Err(_) => self.search_raw(
                &format!("\"{}\"", query.replace('"', "\"\"")),
                source,
                limit,
                order,
            ),
        }
    }

    fn search_raw(
        &self,
        query: &str,
        source: Option<&str>,
        limit: i64,
        order: SearchOrder,
    ) -> Result<Vec<SearchHit>> {
        // Matches are streamed newest first; relevance ranking (bm25) is computed only for the
        // candidates it needs, so a term that matches most of a huge archive stays fast.
        const MATCHES: &str = "SELECT f.rowid, f.rank AS r FROM messages_fts f
             JOIN messages m ON m.id = f.rowid JOIN sessions s ON s.sid = m.sid
             WHERE messages_fts MATCH ?1 AND (?2 IS NULL OR s.source = ?2)";
        let (sql, cap) = match order {
            SearchOrder::Recent => (
                format!("{MATCHES} ORDER BY f.rowid DESC LIMIT min(?3, ?4)"),
                limit,
            ),
            SearchOrder::Relevance {
                candidates: Some(c),
            } => (
                format!(
                    "SELECT rowid, r FROM ({MATCHES} ORDER BY f.rowid DESC LIMIT ?4) ORDER BY r LIMIT ?3"
                ),
                c,
            ),
            SearchOrder::Relevance { candidates: None } => {
                (format!("{MATCHES} ORDER BY r LIMIT min(?3, ?4)"), limit)
            }
        };
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT s.id, m.seq, m.role, m.kind, m.ts, m.text, m.ztext
             FROM ({sql}) hit JOIN messages m ON m.id = hit.rowid JOIN sessions s ON s.sid = m.sid"
        ))?;
        let terms = query_terms(query);
        let rows = stmt.query_map(params![query, source, limit, cap], |r| {
            let text = unpack(r.get(5)?, r.get(6)?);
            Ok(SearchHit {
                session_id: r.get(0)?,
                seq: r.get(1)?,
                role: r.get(2)?,
                kind: r.get(3)?,
                ts: r.get(4)?,
                snippet: snippet(&text, &terms),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn stats(&self) -> Result<Stats> {
        let mut stats = Stats::default();
        let mut stmt = self
            .conn
            .prepare("SELECT source, COUNT(*) FROM sessions GROUP BY source ORDER BY source")?;
        stats.sessions_by_source = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        stats.messages = self.conn.query_row(
            "SELECT COALESCE(SUM(message_count), 0) FROM sessions",
            [],
            |r| r.get(0),
        )?;
        let (files, bytes): (i64, Option<i64>) =
            self.conn
                .query_row("SELECT COUNT(*), SUM(vault_size) FROM raw_files", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        stats.raw_files = files;
        stats.archived_bytes = bytes.unwrap_or(0);
        stats.preserved_only_in_vault = self
            .all_raw_files()?
            .iter()
            .filter(|f| !Path::new(&f.src_path).exists())
            .count() as i64;
        let (oldest, newest) = self.conn.query_row(
            "SELECT MIN(started_at), MAX(COALESCE(updated_at, started_at)) FROM sessions",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        stats.oldest = oldest;
        stats.newest = newest;
        Ok(stats)
    }
}

const RAW_SELECT: &str =
    "SELECT logical_key, source, kind, src_path, src_size, src_mtime, vault_size, sha256
    FROM raw_files";

fn raw_row(r: &Row<'_>) -> rusqlite::Result<RawFile> {
    Ok(RawFile {
        logical_key: r.get(0)?,
        source: r.get(1)?,
        kind: r.get(2)?,
        src_path: r.get(3)?,
        src_size: r.get(4)?,
        src_mtime: r.get(5)?,
        vault_size: r.get(6)?,
        sha256: r.get(7)?,
    })
}

const SESSION_SELECT_COLS: &str = "SELECT id, source, native_id, parent_id, title, cwd, git_repo,
    git_branch, git_commit, model, tool_version, started_at, updated_at, message_count, raw_key";

fn session_row(r: &Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        session: Session {
            id: r.get(0)?,
            source: r.get(1)?,
            native_id: r.get(2)?,
            parent_id: r.get(3)?,
            title: r.get(4)?,
            cwd: r.get(5)?,
            git_repo: r.get(6)?,
            git_branch: r.get(7)?,
            git_commit: r.get(8)?,
            model: r.get(9)?,
            tool_version: r.get(10)?,
            started_at: r.get(11)?,
            updated_at: r.get(12)?,
        },
        message_count: r.get(13)?,
        raw_key: r.get(14)?,
    })
}

/// How many of the newest matches are ranked by relevance by default.
pub const RANK_CANDIDATES: i64 = 20_000;

#[derive(Debug, Clone, Copy)]
pub enum SearchOrder {
    /// Newest archived first.
    Recent,
    /// Best match first, among the newest `candidates` matches (`None` = all matches).
    Relevance { candidates: Option<i64> },
}

/// A message ready to insert, with its text compressed (off the writer thread) when worthwhile.
pub struct Packed {
    pub message: Message,
    pub ztext: Option<Vec<u8>>,
}

pub fn pack(message: Message) -> Packed {
    let ztext = (message.text.len() >= COMPRESS_MIN)
        .then(|| zstd::bulk::compress(message.text.as_bytes(), 3).ok())
        .flatten()
        .filter(|z| z.len() < message.text.len() * 9 / 10);
    Packed { message, ztext }
}

fn unpack(text: Option<String>, ztext: Option<Vec<u8>>) -> String {
    match (text, ztext) {
        (Some(t), _) => t,
        (None, Some(z)) => zstd::decode_all(&z[..])
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default(),
        (None, None) => String::new(),
    }
}

/// Lower-cased words from an FTS query, without operators, for highlighting.
fn query_terms(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty() && !matches!(*w, "AND" | "OR" | "NOT" | "NEAR"))
        .map(str::to_lowercase)
        .collect()
}

/// About 200 characters of `text` around the first query term, with terms in [brackets].
fn snippet(text: &str, terms: &[String]) -> String {
    let lower = text.to_lowercase();
    if lower.len() != text.len() {
        // Case mapping changed byte lengths (rare scripts); fall back to the start of the text.
        return text.chars().take(200).collect();
    }
    let first = terms
        .iter()
        .filter_map(|t| lower.find(t.as_str()))
        .min()
        .unwrap_or(0);
    let mut start = first.saturating_sub(80);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (first + 120).min(text.len());
    while !text.is_char_boundary(end) {
        end += 1;
    }
    let window = &text[start..end];
    let lower_window = &lower[start..end];
    let mut marks: Vec<(usize, usize)> = Vec::new();
    for t in terms {
        let mut from = 0;
        while let Some(i) = lower_window[from..].find(t.as_str()) {
            marks.push((from + i, from + i + t.len()));
            from += i + t.len().max(1);
        }
    }
    marks.sort_unstable();
    let mut out = String::new();
    if start > 0 {
        out.push_str("… ");
    }
    let mut pos = 0;
    for (a, b) in marks {
        if a < pos || !window.is_char_boundary(a) || !window.is_char_boundary(b) {
            continue;
        }
        out.push_str(&window[pos..a]);
        out.push('[');
        out.push_str(&window[a..b]);
        out.push(']');
        pos = b;
    }
    out.push_str(&window[pos..]);
    if end < text.len() {
        out.push_str(" …");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_highlights_terms() {
        let s = snippet(
            "The Circuit breaker tripped twice",
            &query_terms("circuit AND breaker"),
        );
        assert_eq!(s, "The [Circuit] [breaker] tripped twice");
        let long = format!("{}needle{}", "a ".repeat(200), " b".repeat(200));
        let s = snippet(&long, &query_terms("needle"));
        assert!(s.starts_with("… ") && s.contains("[needle]") && s.ends_with(" …"));
        assert_eq!(
            snippet("héllo wörld", &query_terms("wörld")),
            "héllo [wörld]"
        );
    }

    #[test]
    fn pack_round_trips() {
        let m = Message {
            text: "x".repeat(10_000),
            ..Default::default()
        };
        let p = pack(m);
        let z = p.ztext.clone().expect("compressed");
        assert_eq!(unpack(None, Some(z)).len(), 10_000);
        let small = pack(Message {
            text: "hi".into(),
            ..Default::default()
        });
        assert!(small.ztext.is_none());
    }
}
