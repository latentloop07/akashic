//! Codex CLI adapter.
//!
//! Layout (under $CODEX_HOME or ~/.codex), from the openai/codex source (`codex-rs/rollout`):
//! - `sessions/YYYY/MM/DD/rollout-<YYYY-MM-DDTHH-MM-SS>-<thread-id>.jsonl`  one file per thread
//! - `...-<thread-id>_<rollout-id>.jsonl`   a reverted thread gets a new file, the old one stays
//! - `*.jsonl.zst`                          rollouts untouched for 7 days are zstd-compressed
//! - `archived_sessions/`                   archived rollouts are moved here
//! - `history.jsonl`, `session_index.jsonl` prompt history and thread index
//!
//! Each line is `{"timestamp", "ordinal"?, "type", "payload"}` where `type` is one of
//! `session_meta`, `response_item`, `event_msg`, `turn_context`, `compacted`, ...
//! `response_item` payloads are OpenAI Responses API items (message, reasoning, function_call...).
//! `event_msg` mostly duplicates response items for the UI, so it is not indexed.

use std::path::Path;

use serde_json::Value;
use walkdir::WalkDir;

use super::{Discovered, FileKind, LineParser, collect_text, str_field};
use crate::model::{Message, Session};

pub fn discover(codex_home: &Path) -> Vec<Discovered> {
    let mut found = Vec::new();
    for dir in ["sessions", "archived_sessions"] {
        for entry in WalkDir::new(codex_home.join(dir))
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("rollout-") {
                continue;
            }
            let compressed = name.ends_with(".jsonl.zst");
            if !compressed && !name.ends_with(".jsonl") {
                continue;
            }
            // Keyed by file name, so archiving (a move) and compression (.zst) map to the
            // same vault entry instead of creating duplicates.
            let plain = name.trim_end_matches(".zst");
            found.push(Discovered {
                source: "codex",
                kind: FileKind::CodexRollout,
                src_path: entry.path().to_path_buf(),
                logical_key: format!("codex/rollouts/{plain}"),
                compressed,
            });
        }
    }
    for name in ["history.jsonl", "session_index.jsonl"] {
        let path = codex_home.join(name);
        if path.is_file() {
            found.push(Discovered {
                source: "codex",
                kind: FileKind::RawOnly,
                src_path: path,
                logical_key: format!("codex/{name}"),
                compressed: false,
            });
        }
    }
    found
}

/// `rollout-2026-12-01T10-00-00-<ids>.jsonl` -> `<ids>` (thread id, or `thread_rollout`).
fn ids_from_key(logical_key: &str) -> String {
    let name = logical_key.rsplit('/').next().unwrap_or(logical_key);
    let core = name
        .trim_end_matches(".jsonl")
        .trim_start_matches("rollout-");
    // The timestamp prefix is 19 characters, followed by '-'.
    match core.get(20..) {
        Some(ids) if core.as_bytes().get(19) == Some(&b'-') && !ids.is_empty() => ids.to_string(),
        _ => core.to_string(),
    }
}

/// The session a vault key describes, before any line is read.
pub fn base_session(key: &str) -> Session {
    let ids = ids_from_key(key);
    Session {
        id: format!("codex:{ids}"),
        source: "codex".into(),
        native_id: ids,
        ..Default::default()
    }
}

pub struct Parser {
    session: Session,
    thread_id: String,
    current_model: Option<String>,
    meta_seen: bool,
}

impl Parser {
    pub fn new(key: &str, resume: Option<(Session, Value)>) -> Self {
        let (session, extra) = resume.unwrap_or_else(|| (base_session(key), Value::Null));
        let thread_id = session
            .native_id
            .split('_')
            .next()
            .unwrap_or("")
            .to_string();
        Self {
            thread_id,
            current_model: str_field(&extra, "current_model"),
            meta_seen: extra
                .get("meta_seen")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            session,
        }
    }
}

impl LineParser for Parser {
    fn session(&mut self) -> &mut Session {
        &mut self.session
    }

    fn extra(&self) -> Value {
        serde_json::json!({ "current_model": self.current_model, "meta_seen": self.meta_seen })
    }

    fn line(&mut self, _line_no: i64, row: &Value, out: &mut Vec<Message>) {
        let ts = str_field(row, "timestamp");
        let payload = row.get("payload").unwrap_or(&Value::Null);
        match row.get("type").and_then(Value::as_str).unwrap_or("") {
            "session_meta" => {
                // A forked rollout can carry its parent's meta first; prefer this thread's own.
                let is_own = str_field(payload, "id").as_deref() == Some(self.thread_id.as_str());
                if !self.meta_seen || is_own {
                    apply_meta(&mut self.session, payload);
                    self.meta_seen = true;
                }
            }
            "turn_context" => {
                if let Some(model) = str_field(payload, "model") {
                    self.session.model = Some(model.clone());
                    self.current_model = Some(model);
                }
            }
            // Newer Codex compactions keep the summary encrypted and the message empty.
            "compacted" => {
                if let Some(text) = str_field(payload, "message").filter(|t| !t.is_empty()) {
                    out.push(Message {
                        role: "system".into(),
                        kind: "summary".into(),
                        ts,
                        text,
                        ..Default::default()
                    })
                }
            }
            // Messages between a parent agent and its sub-agents (multi-agent threads).
            "inter_agent_communication" => {
                if let Some(m) = agent_message(payload, ts, payload.get("content")) {
                    out.push(m);
                }
            }
            "response_item" => {
                if let Some(m) = response_item(payload, ts, self.current_model.clone()) {
                    // Codex has no title of its own: use the first real prompt, like its UI does.
                    if self.session.title.is_none() && m.role == "user" && m.kind == "text" {
                        self.session.title = title_from(&m.text);
                    }
                    out.push(m);
                }
            }
            _ => {}
        }
    }
}

fn apply_meta(session: &mut Session, meta: &Value) {
    session.cwd = str_field(meta, "cwd").or(session.cwd.take());
    session.tool_version = str_field(meta, "cli_version").or(session.tool_version.take());
    session.started_at = str_field(meta, "timestamp").or(session.started_at.take());
    let parent = str_field(meta, "forked_from_id").or_else(|| str_field(meta, "parent_thread_id"));
    if let Some(parent) = parent {
        session.parent_id = Some(format!("codex:{parent}"));
    }
    if let Some(name) = str_field(meta, "agent_nickname") {
        session.title.get_or_insert(name);
    }
    if let Some(git) = meta.get("git") {
        session.git_commit = str_field(git, "commit_hash");
        session.git_branch = str_field(git, "branch");
        session.git_repo = str_field(git, "repository_url");
    }
}

/// The first line of a prompt, at most 80 characters.
fn title_from(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut title: String = line.chars().take(80).collect();
    if line.chars().nth(80).is_some() {
        title.push('…');
    }
    Some(title)
}

/// Injected context Codex sends as user messages (environment, AGENTS.md, permissions).
fn is_injected(text: &str) -> bool {
    let t = text.trim_start();
    [
        "<environment_context>",
        "<user_instructions>",
        "<permissions",
        "# AGENTS.md instructions",
        "<turn_aborted>",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}

/// An agent-to-agent message, indexed as `[author -> recipient] text` so the routing is searchable.
fn agent_message(item: &Value, ts: Option<String>, content: Option<&Value>) -> Option<Message> {
    let text = collect_text(content.unwrap_or(&Value::Null));
    if text.is_empty() {
        return None; // encrypted-only
    }
    let author = str_field(item, "author").unwrap_or_default();
    let recipient = str_field(item, "recipient").unwrap_or_default();
    Some(Message {
        ts,
        native_id: str_field(item, "id"),
        role: "agent".into(),
        kind: "text".into(),
        text: format!("[{author} -> {recipient}] {text}"),
        ..Default::default()
    })
}

/// A JSON field that may be a string or a structured value, as text.
fn text_or_json(item: &Value, key: &str) -> Option<String> {
    match item.get(key)? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn response_item(item: &Value, ts: Option<String>, model: Option<String>) -> Option<Message> {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    let mut m = Message {
        ts,
        native_id: str_field(item, "id"),
        ..Default::default()
    };
    match kind {
        "message" => {
            let role = str_field(item, "role").unwrap_or_default();
            m.text = collect_text(item.get("content").unwrap_or(&Value::Null));
            m.kind = match role.as_str() {
                "developer" | "system" => "system",
                "user" if is_injected(&m.text) => "meta",
                _ => "text",
            }
            .into();
            if role == "assistant" {
                m.model = model;
            }
            m.role = role;
        }
        "reasoning" => {
            m.role = "assistant".into();
            m.kind = "thinking".into();
            let summary = collect_text(item.get("summary").unwrap_or(&Value::Null));
            let content = collect_text(item.get("content").unwrap_or(&Value::Null));
            m.text = [summary, content]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            // Fully encrypted reasoning has no readable text; skip the empty row.
            if m.text.is_empty() {
                return None;
            }
            m.model = model;
        }
        "function_call"
        | "custom_tool_call"
        | "local_shell_call"
        | "web_search_call"
        | "tool_search_call"
        | "image_generation_call" => {
            m.role = "assistant".into();
            m.kind = "tool_call".into();
            m.tool_call_id = str_field(item, "call_id");
            m.tool_name =
                str_field(item, "name").or_else(|| Some(kind.trim_end_matches("_call").into()));
            m.text = text_or_json(item, "arguments")
                .or_else(|| text_or_json(item, "input"))
                .or_else(|| text_or_json(item, "action"))
                .or_else(|| str_field(item, "revised_prompt"))
                .unwrap_or_default();
        }
        "function_call_output" | "custom_tool_call_output" => {
            m.role = "tool".into();
            m.kind = "tool_result".into();
            m.tool_call_id = str_field(item, "call_id");
            m.tool_name = str_field(item, "name");
            m.text = collect_text(item.get("output").unwrap_or(&Value::Null));
        }
        "tool_search_output" => {
            m.role = "tool".into();
            m.kind = "tool_result".into();
            m.tool_call_id = str_field(item, "call_id");
            m.tool_name = Some("tool_search".into());
            let tools = item.get("tools").and_then(Value::as_array);
            m.text = tools
                .into_iter()
                .flatten()
                .filter_map(|t| str_field(t, "name"))
                .collect::<Vec<_>>()
                .join(", ");
        }
        "agent_message" => {
            let mut a = agent_message(item, m.ts.take(), item.get("content"))?;
            a.model = model;
            return Some(a);
        }
        "compaction" | "compaction_summary" | "context_compaction" => {
            m.role = "system".into();
            m.kind = "summary".into();
            m.text = collect_text(item.get("content").unwrap_or(&Value::Null));
            if m.text.is_empty() {
                return None; // encrypted-only compaction
            }
        }
        _ => return None,
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::ids_from_key;

    #[test]
    fn ids_from_rollout_names() {
        assert_eq!(
            ids_from_key("codex/rollouts/rollout-2026-12-01T10-00-00-aaaa-bbbb.jsonl"),
            "aaaa-bbbb"
        );
        assert_eq!(
            ids_from_key("codex/rollouts/rollout-2026-12-01T10-00-00-thread_rollout.jsonl"),
            "thread_rollout"
        );
    }
}
