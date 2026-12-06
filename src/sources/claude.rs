//! Claude Code adapter.
//!
//! Layout (under $CLAUDE_CONFIG_DIR or ~/.claude):
//! - `projects/<cwd-with-dashes>/<session-uuid>.jsonl`                       main transcript
//! - `projects/<cwd-with-dashes>/<session-uuid>/subagents/agent-<id>.jsonl`  subagent transcript
//! - `projects/<cwd-with-dashes>/<session-uuid>/subagents/agent-<id>.meta.json`
//! - `projects/<cwd-with-dashes>/<session-uuid>/tool-results/<id>.txt`                 large tool outputs
//! - `history.jsonl`                                                          typed-prompt history
//!
//! Each transcript line is one entry with `type`, `uuid`, `parentUuid`, `timestamp`, `cwd`,
//! `gitBranch`, `version`. `user`/`assistant` entries carry an Anthropic API `message`; an assistant
//! response is split across several lines, one content block each. Claude Code deletes these files
//! after `cleanupPeriodDays` (default 30), which is why the vault copy matters.

use std::path::Path;

use serde_json::Value;
use walkdir::WalkDir;

use super::{Discovered, FileKind, LineParser, collect_text, rel_key, str_field};
use crate::model::{Message, Session};
use crate::vault::Vault;

pub fn discover(claude_home: &Path) -> Vec<Discovered> {
    let mut found = Vec::new();
    let projects = claude_home.join("projects");
    for entry in WalkDir::new(&projects).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy();
        let kind = if name.ends_with(".meta.json") && in_subagents_dir(path) {
            FileKind::ClaudeMeta
        } else if name.ends_with(".jsonl") && !in_dir(path, "tool-results") {
            FileKind::ClaudeSession
        } else if in_dir(path, "tool-results") {
            // Large tool outputs Claude Code saved outside the transcript; the transcript only
            // keeps a preview and this path.
            FileKind::RawOnly
        } else {
            continue;
        };
        if let Some(rel) = rel_key(&projects, path) {
            found.push(Discovered {
                source: "claude",
                kind,
                src_path: path.to_path_buf(),
                logical_key: format!("claude/projects/{rel}"),
                compressed: false,
            });
        }
    }
    let history = claude_home.join("history.jsonl");
    if history.is_file() {
        found.push(Discovered {
            source: "claude",
            kind: FileKind::RawOnly,
            src_path: history,
            logical_key: "claude/history.jsonl".into(),
            compressed: false,
        });
    }
    found
}

fn in_dir(path: &Path, dir: &str) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == dir)
}

fn in_subagents_dir(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == "subagents")
}

/// Transcript key a subagent `.meta.json` key belongs to.
pub fn transcript_key_for_meta(meta_key: &str) -> Option<String> {
    meta_key
        .strip_suffix(".meta.json")
        .map(|base| format!("{base}.jsonl"))
}

/// The session a vault key describes, before any line is read.
pub fn base_session(key: &str) -> Session {
    let rel = key.strip_prefix("claude/projects/").unwrap_or(key);
    let parts: Vec<&str> = rel.split('/').collect();
    let stem = |s: &str| s.trim_end_matches(".jsonl").to_string();
    let mut session = Session {
        source: "claude".into(),
        ..Default::default()
    };
    match parts.as_slice() {
        [_project, file] => session.native_id = stem(file),
        [_project, parent, "subagents", file] => {
            session.native_id = format!("{parent}/{}", stem(file));
            session.parent_id = Some(format!("claude:{parent}"));
        }
        _ => session.native_id = stem(rel),
    }
    session.id = format!("claude:{}", session.native_id);
    session
}

pub struct Parser {
    session: Session,
}

impl Parser {
    pub fn new(key: &str, vault: &Vault, resume: Option<(Session, Value)>) -> Self {
        let mut session = resume.map(|(s, _)| s).unwrap_or_else(|| base_session(key));
        // A subagent's title and model come from its sidecar metadata.
        if let Some(meta_key) = key
            .strip_suffix(".jsonl")
            .filter(|_| key.contains("/subagents/"))
            .map(|b| format!("{b}.meta.json"))
            && let Some(meta) = vault
                .read_all(&meta_key)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            if let Some(d) = str_field(&meta, "description") {
                session.title = Some(d);
            }
            if let Some(m) = str_field(&meta, "model") {
                session.model = Some(m);
            }
        }
        Self { session }
    }
}

impl LineParser for Parser {
    fn session(&mut self) -> &mut Session {
        &mut self.session
    }

    fn line(&mut self, line_no: i64, entry: &Value, out: &mut Vec<Message>) {
        let session = &mut self.session;
        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        if session.cwd.is_none() {
            session.cwd = str_field(entry, "cwd");
        }
        if let Some(branch) = str_field(entry, "gitBranch").filter(|b| !b.is_empty()) {
            session.git_branch = Some(branch);
        }
        if let Some(version) = str_field(entry, "version") {
            session.tool_version = Some(version);
        }
        match entry_type {
            "ai-title" => {
                if let Some(title) = str_field(entry, "aiTitle") {
                    session.title = Some(title);
                }
            }
            // Older Claude Code versions wrote conversation summaries as their own entries.
            "summary" => {
                if session.title.is_none() {
                    session.title = str_field(entry, "summary");
                }
            }
            "user" | "assistant" => push_api_message(out, session, entry, line_no),
            "system" => {
                let subtype = str_field(entry, "subtype");
                let mut text = collect_text(entry.get("content").unwrap_or(&Value::Null));
                if text.is_empty()
                    && let Some(ms) = entry.get("durationMs").and_then(Value::as_i64)
                {
                    text = format!("{ms} ms");
                }
                out.push(Message {
                    native_id: str_field(entry, "uuid"),
                    parent_id: str_field(entry, "parentUuid"),
                    role: "system".into(),
                    kind: "system".into(),
                    ts: str_field(entry, "timestamp"),
                    tool_name: subtype,
                    text,
                    ..Default::default()
                });
            }
            // Everything else (permission modes, file snapshots, request telemetry...) stays
            // in the raw vault but is not part of the conversation.
            _ => {}
        }
    }
}

fn push_api_message(out: &mut Vec<Message>, session: &mut Session, entry: &Value, _line: i64) {
    let Some(message) = entry.get("message") else {
        return;
    };
    let role = str_field(message, "role")
        .or_else(|| str_field(entry, "type"))
        .unwrap_or_default();
    let model = str_field(message, "model").filter(|m| !m.starts_with('<'));
    if role == "assistant"
        && let Some(m) = &model
    {
        session.model = Some(m.clone());
    }
    let base = Message {
        parent_id: str_field(entry, "parentUuid"),
        role: role.clone(),
        ts: str_field(entry, "timestamp"),
        model: model.clone(),
        ..Default::default()
    };
    let uuid = str_field(entry, "uuid").unwrap_or_default();
    let flag = |k: &str| entry.get(k).and_then(Value::as_bool).unwrap_or(false);
    let plain_kind = if flag("isCompactSummary") {
        "summary"
    } else if flag("isMeta") {
        "meta"
    } else {
        "text"
    };

    match message.get("content") {
        Some(Value::String(text)) => out.push(Message {
            native_id: Some(uuid),
            kind: plain_kind.into(),
            text: text.clone(),
            ..base
        }),
        Some(Value::Array(blocks)) => {
            for (i, block) in blocks.iter().enumerate() {
                let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
                let mut m = Message {
                    native_id: Some(format!("{uuid}#{i}")),
                    ..base.clone()
                };
                match block_type {
                    "text" => {
                        m.kind = plain_kind.into();
                        m.text = str_field(block, "text").unwrap_or_default();
                    }
                    "thinking" | "redacted_thinking" => {
                        m.kind = "thinking".into();
                        // Claude Code often stores only the signature, not the thinking text.
                        m.text = str_field(block, "thinking").unwrap_or_default();
                    }
                    "tool_use" | "server_tool_use" => {
                        m.kind = "tool_call".into();
                        m.tool_name = str_field(block, "name");
                        m.tool_call_id = str_field(block, "id");
                        m.text = block.get("input").map(Value::to_string).unwrap_or_default();
                    }
                    "tool_result" => {
                        m.kind = "tool_result".into();
                        m.tool_call_id = str_field(block, "tool_use_id");
                        m.text = collect_text(block.get("content").unwrap_or(&Value::Null));
                    }
                    "image" | "document" => {
                        m.kind = "image".into();
                        m.text = format!("[{block_type}]");
                    }
                    other => {
                        m.kind = other.to_string();
                        m.text = collect_text(block);
                    }
                }
                out.push(m);
            }
        }
        _ => {}
    }
}
