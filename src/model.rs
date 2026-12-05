//! The normalized schema every source is parsed into.
//!
//! Message `kind` values:
//! - `text`        user or assistant prose
//! - `thinking`    model reasoning (Claude thinking blocks, Codex reasoning summaries)
//! - `tool_call`   a tool invocation; `tool_name` + arguments in `text`
//! - `tool_result` a tool's output; linked by `tool_call_id`
//! - `summary`     a compaction summary that replaced earlier context
//! - `meta`        harness-injected context (environment, AGENTS.md, caveats)
//! - `system`      system / developer messages and harness notices
//! - `image`       an image attachment (bytes stay in the raw vault)

use serde::{Deserialize, Serialize};

/// Bump when parsing changes; sessions indexed by an older parser are re-indexed from the vault.
pub const PARSER_VERSION: i64 = 4;

/// Longest text kept in the index per message. The vault always keeps the full original;
/// `agentlog raw <session> <seq>` prints it.
pub const MAX_INDEXED_TEXT: usize = 64 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    /// Globally unique: `<source>:<native_id>`.
    pub id: String,
    pub source: String,
    pub native_id: String,
    pub parent_id: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub git_repo: Option<String>,
    pub git_branch: Option<String>,
    pub git_commit: Option<String>,
    pub model: Option<String>,
    pub tool_version: Option<String>,
    pub started_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Message {
    /// Position within the session, starting at 0.
    pub seq: i64,
    /// The source's own id for this entry, when it has one.
    pub native_id: Option<String>,
    pub parent_id: Option<String>,
    pub role: String,
    pub kind: String,
    pub ts: Option<String>,
    pub model: Option<String>,
    pub tool_name: Option<String>,
    pub tool_call_id: Option<String>,
    pub text: String,
    /// 1-based line in the vault file this came from.
    pub raw_line: i64,
    /// Byte offset of that line in the vault file.
    pub raw_offset: i64,
}

/// How far a session's vault file has been parsed, so appends are parsed incrementally.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cursor {
    /// Byte offset just past the last complete line parsed.
    pub offset: u64,
    /// Lines consumed so far.
    pub line: i64,
    /// Seq for the next message.
    pub next_seq: i64,
    /// SHA-256 of the 4 KiB ending at `offset`, to detect a rewritten file before resuming.
    pub tail_sha: String,
    /// Vault size when this cursor was taken.
    pub vault_size: u64,
    /// SHA-256 of the whole vault content that was parsed (empty if unknown).
    #[serde(default)]
    pub vault_sha: String,
    /// Parser-specific state (e.g. Codex's current model).
    #[serde(default)]
    pub extra: serde_json::Value,
}

pub const TAIL_CHECK_BYTES: u64 = 4096;
