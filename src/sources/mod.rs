//! Source adapters: where each agent keeps its files, and how to parse them line by line.

pub mod claude;
pub mod codex;

use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use crate::config::Config;
use crate::model::{Cursor, MAX_INDEXED_TEXT, Message, Session, TAIL_CHECK_BYTES};
use crate::vault::{Vault, sha256_hex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A Claude Code session or subagent transcript (JSONL).
    ClaudeSession,
    /// A Claude Code subagent's `.meta.json` (raw only; read while parsing its transcript).
    ClaudeMeta,
    /// A Codex rollout (JSONL, possibly zstd-compressed).
    CodexRollout,
    /// Kept in the vault but not parsed (prompt history, session indexes).
    RawOnly,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FileKind::ClaudeSession => "claude_session",
            FileKind::ClaudeMeta => "claude_meta",
            FileKind::CodexRollout => "codex_rollout",
            FileKind::RawOnly => "raw",
        }
    }

    pub fn parse_str(s: &str) -> Self {
        match s {
            "claude_session" => FileKind::ClaudeSession,
            "claude_meta" => FileKind::ClaudeMeta,
            "codex_rollout" => FileKind::CodexRollout,
            _ => FileKind::RawOnly,
        }
    }

    pub fn is_parsed(self) -> bool {
        matches!(self, FileKind::ClaudeSession | FileKind::CodexRollout)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum SourceFilter {
    All,
    Claude,
    Codex,
}

impl SourceFilter {
    pub fn includes(self, source: &str) -> bool {
        match self {
            SourceFilter::All => true,
            SourceFilter::Claude => source == "claude",
            SourceFilter::Codex => source == "codex",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Discovered {
    pub source: &'static str,
    pub kind: FileKind,
    pub src_path: PathBuf,
    /// Stable vault key. Survives the source moving or compressing the file.
    pub logical_key: String,
    pub compressed: bool,
}

pub fn discover(cfg: &Config, filter: SourceFilter) -> Vec<Discovered> {
    let mut found = Vec::new();
    if filter.includes("claude") {
        found.extend(claude::discover(&cfg.claude_home));
    }
    if filter.includes("codex") {
        found.extend(codex::discover(&cfg.codex_home));
    }
    // Codex can briefly hold both `x.jsonl` and `x.jsonl.zst`; keep the uncompressed one.
    found.sort_by(|a, b| {
        a.logical_key
            .cmp(&b.logical_key)
            .then(a.compressed.cmp(&b.compressed))
    });
    found.dedup_by(|later, earlier| later.logical_key == earlier.logical_key);
    found
}

/// Turns one source's JSONL lines into normalized messages, keeping session-level state.
pub trait LineParser: Send {
    fn session(&mut self) -> &mut Session;
    /// Handle one parsed line; push zero or more messages (seq/raw positions are filled in by
    /// the driver).
    fn line(&mut self, line_no: i64, entry: &Value, out: &mut Vec<Message>);
    /// Parser-specific state to persist in the cursor.
    fn extra(&self) -> Value {
        Value::Null
    }
}

/// Build the parser for a vault file, resuming from a previous session state when given.
pub fn new_parser(
    kind: FileKind,
    key: &str,
    vault: &Vault,
    resume: Option<(Session, Value)>,
) -> Option<Box<dyn LineParser>> {
    match kind {
        FileKind::ClaudeSession => Some(Box::new(claude::Parser::new(key, vault, resume))),
        FileKind::CodexRollout => Some(Box::new(codex::Parser::new(key, resume))),
        FileKind::ClaudeMeta | FileKind::RawOnly => None,
    }
}

/// Flush a batch once its message text reaches this many bytes.
const BATCH_BYTES: usize = 2 << 20;

pub struct ParseRun {
    pub session: Session,
    pub cursor: Cursor,
    pub bad_lines: usize,
}

/// Stream `key` from `cursor.offset` to the end, emitting messages in batches of `batch`. A
/// trailing line without a newline (still being written) is left for the next run.
pub fn drive(
    parser: &mut dyn LineParser,
    vault: &Vault,
    key: &str,
    mut cursor: Cursor,
    batch: usize,
    emit: &mut dyn FnMut(Vec<Message>) -> Result<()>,
) -> Result<ParseRun> {
    let mut reader = vault.reader_at(key, cursor.offset)?;
    let mut buf = Vec::with_capacity(64 * 1024);
    let mut out: Vec<Message> = Vec::new();
    let mut bad_lines = 0;
    let partial;
    let mut out_bytes = 0usize;
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 || buf.last() != Some(&b'\n') {
            // EOF, possibly after a line that is still being written.
            partial = n as u64;
            break;
        }
        let line_start = cursor.offset;
        cursor.offset += n as u64;
        cursor.line += 1;
        let line = buf.trim_ascii();
        if line.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(line) else {
            bad_lines += 1;
            continue;
        };
        let first_new = out.len();
        parser.line(cursor.line, &entry, &mut out);
        for m in &mut out[first_new..] {
            m.seq = cursor.next_seq;
            cursor.next_seq += 1;
            m.raw_line = cursor.line;
            m.raw_offset = line_start as i64;
            cap_text(&mut m.text);
            let s = parser.session();
            if let Some(ts) = &m.ts {
                if s.started_at.is_none() {
                    s.started_at = Some(ts.clone());
                }
                s.updated_at = Some(ts.clone());
            }
        }
        out_bytes += out[first_new..].iter().map(|m| m.text.len()).sum::<usize>();
        // Bound memory by bytes as well as count: tool outputs can be large.
        if out.len() >= batch || out_bytes >= BATCH_BYTES {
            emit(std::mem::take(&mut out))?;
            out_bytes = 0;
        }
    }
    if !out.is_empty() {
        emit(out)?;
    }
    cursor.vault_size = cursor.offset + partial;
    cursor.tail_sha = tail_sha(vault, key, cursor.offset)?;
    cursor.extra = parser.extra();
    Ok(ParseRun {
        session: parser.session().clone(),
        cursor,
        bad_lines,
    })
}

/// SHA-256 of the bytes just before `offset`, used to check a file was not rewritten.
pub fn tail_sha(vault: &Vault, key: &str, offset: u64) -> Result<String> {
    let start = offset.saturating_sub(TAIL_CHECK_BYTES);
    Ok(sha256_hex(&vault.read_range(key, start, offset - start)?))
}

fn cap_text(text: &mut String) {
    if text.len() <= MAX_INDEXED_TEXT {
        return;
    }
    let total = text.len();
    let mut cut = MAX_INDEXED_TEXT;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push_str(&format!(
        "\n… [truncated in index: {total} bytes; full text kept in the vault, see `agentlog raw`]"
    ));
}

/// Relative path with forward slashes, for building vault keys.
pub(crate) fn rel_key(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    Some(
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// Pull readable text out of the many shapes content takes: a string, a list of blocks,
/// or a block with `text` / `content`.
pub(crate) fn collect_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(collect_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            let ty = map.get("type").and_then(Value::as_str).unwrap_or("");
            if let Some(Value::String(t)) = map.get("text") {
                t.clone()
            } else if let Some(content) = map.get("content") {
                collect_text(content)
            } else if ty.contains("image") {
                "[image]".to_string()
            } else if ty == "tool_reference" {
                let name = map.get("tool_name").or_else(|| map.get("name"));
                format!("[tool: {}]", name.and_then(Value::as_str).unwrap_or("?"))
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

pub(crate) fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}
