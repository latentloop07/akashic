//! Write an IR conversation as a native session for a target harness.
//!
//! Fidelity rules:
//! - Tool calls map onto the target's own tools where one exists (shell <-> Bash, edits <->
//!   apply_patch); the rest become readable text, never dropped.
//! - Reasoning cannot be replayed natively across vendors (it is signed or encrypted by the
//!   provider), so it is carried as clearly marked text the new model can read, and shown in the
//!   target's UI where it has a place for reasoning.
//! - Tool output longer than `max_inline` is cut to head + tail in the transcript and saved whole
//!   to a file whose path is written into the transcript, so the agent can read all of it.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use super::ir::{
    Conversation, Item, PatchOp, Tool, as_shell, describe_call, make_patch, parse_patch,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum ReasoningMode {
    /// Carry reasoning as marked text the new model can read (capped per block).
    #[default]
    Text,
    /// Leave reasoning out of the new session (it stays in the bundle).
    Drop,
}

pub struct Options {
    pub session_id: String,
    pub cwd: String,
    pub model: Option<String>,
    pub git_branch: Option<String>,
    pub reasoning: ReasoningMode,
    /// Where full copies of long tool outputs are written.
    pub spill_dir: PathBuf,
    pub max_inline: usize,
    /// Shown to the model at the end of the imported history.
    pub handoff_note: String,
}

const REASONING_CAP: usize = 4000;

fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut c = max;
    while !text.is_char_boundary(c) {
        c -= 1;
    }
    &text[..c]
}

fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut c = text.len() - max;
    while !text.is_char_boundary(c) {
        c += 1;
    }
    &text[c..]
}

/// Keep long output readable: head and tail inline, the whole thing in a file.
fn spill(opts: &Options, call_id: &str, text: &str) -> Result<String> {
    if text.len() <= opts.max_inline {
        return Ok(text.to_string());
    }
    std::fs::create_dir_all(&opts.spill_dir)?;
    let safe: String = call_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = opts.spill_dir.join(format!("{safe}.txt"));
    std::fs::write(&path, text)?;
    let head_len = opts.max_inline * 2 / 3;
    let tail_len = opts.max_inline / 3;
    Ok(format!(
        "[Output was {} KB. Full output saved to {} — read that file for everything.]\n{}\n\n… [{} KB omitted here; see the file above] …\n\n{}",
        text.len() / 1024,
        path.display(),
        cut(text, head_len),
        (text.len() - head_len - tail_len) / 1024,
        tail(text, tail_len),
    ))
}

fn reasoning_text(text: &str) -> String {
    let body = cut(text, REASONING_CAP);
    let more = if body.len() < text.len() { " …" } else { "" };
    format!("[my earlier reasoning, carried over]\n{body}{more}")
}

fn now_ts() -> String {
    crate::util::utc_now_millis()
}

/// Pair every call with an output and drop outputs with no call, as both APIs require.
fn normalize(items: &[Item]) -> Vec<Item> {
    use std::collections::{HashMap, HashSet};
    let calls: HashSet<&str> = items
        .iter()
        .filter_map(|i| match i {
            Item::Call { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let mut answered: HashMap<&str, bool> = HashMap::new();
    for i in items {
        if let Item::Output { id, .. } = i {
            answered.insert(id.as_str(), true);
        }
    }
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        match item {
            Item::Output { id, .. } if !calls.contains(id.as_str()) => continue,
            Item::Call { id, ts, .. } => {
                out.push(item.clone());
                if !answered.contains_key(id.as_str()) {
                    // Find whether the next non-call item is already its output; otherwise add one.
                    let _ = idx;
                    out.push(Item::Output {
                        id: id.clone(),
                        text: "[no output was recorded for this call]".into(),
                        is_error: true,
                        ts: ts.clone(),
                    });
                }
            }
            _ => out.push(item.clone()),
        }
    }
    out
}

// ---------------------------------------------------------------- IR -> Claude Code

fn claude_id(prefix: &str, raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if clean.is_empty() {
        format!("{prefix}{}", uuid::Uuid::new_v4().simple())
    } else if clean.starts_with(prefix) {
        clean
    } else {
        format!("{prefix}{clean}")
    }
}

/// Map an IR tool onto a Claude Code tool call: (name, input).
fn to_claude_tool(tool: &Tool) -> Option<(String, Value)> {
    Some(match tool {
        Tool::Shell { command, workdir } => {
            let command = match workdir {
                Some(w) => format!("cd '{}' && {command}", w.replace('\'', r"'\''")),
                None => command.clone(),
            };
            ("Bash".into(), json!({ "command": command }))
        }
        Tool::ReadFile {
            path,
            offset,
            limit,
        } => {
            let mut v = json!({ "file_path": path });
            if let Some(o) = offset {
                v["offset"] = json!(o);
            }
            if let Some(l) = limit {
                v["limit"] = json!(l);
            }
            ("Read".into(), v)
        }
        Tool::WriteFile { path, content } => (
            "Write".into(),
            json!({ "file_path": path, "content": content }),
        ),
        Tool::Edit { path, old, new } => (
            "Edit".into(),
            json!({ "file_path": path, "old_string": old, "new_string": new }),
        ),
        Tool::Grep {
            pattern,
            path,
            glob,
        } => {
            let mut v = json!({ "pattern": pattern });
            if let Some(p) = path {
                v["path"] = json!(p);
            }
            if let Some(g) = glob {
                v["glob"] = json!(g);
            }
            ("Grep".into(), v)
        }
        Tool::Glob { pattern, path } => {
            let mut v = json!({ "pattern": pattern });
            if let Some(p) = path {
                v["path"] = json!(p);
            }
            ("Glob".into(), v)
        }
        Tool::Patch { patch } => match parse_patch(patch).as_deref() {
            Some([PatchOp::Add { path, content }]) => (
                "Write".into(),
                json!({ "file_path": path, "content": content }),
            ),
            Some(
                [
                    PatchOp::Update {
                        path,
                        move_to: None,
                        hunks,
                    },
                ],
            ) if hunks.len() == 1 => (
                "Edit".into(),
                json!({
                    "file_path": path,
                    "old_string": hunks[0].0.trim_end_matches('\n'),
                    "new_string": hunks[0].1.trim_end_matches('\n'),
                }),
            ),
            _ => (
                "Bash".into(),
                json!({ "command": format!("apply_patch <<'PATCH'\n{patch}\nPATCH") }),
            ),
        },
        Tool::Other { .. } => return None,
    })
}

struct ClaudeWriter<'a> {
    opts: &'a Options,
    lines: Vec<String>,
    parent: Option<String>,
    msg_id: Option<String>,
    version: String,
}

impl ClaudeWriter<'_> {
    fn push(&mut self, ty: &str, ts: Option<&str>, extra: Value) {
        let uuid = uuid::Uuid::new_v4().to_string();
        let mut entry = json!({
            "parentUuid": self.parent,
            "isSidechain": false,
            "userType": "external",
            "cwd": self.opts.cwd,
            "sessionId": self.opts.session_id,
            "version": self.version,
            "type": ty,
            "uuid": uuid,
            "timestamp": ts.map(str::to_string).unwrap_or_else(now_ts),
        });
        if let Some(b) = &self.opts.git_branch {
            entry["gitBranch"] = json!(b);
        }
        if let (Value::Object(e), Value::Object(x)) = (&mut entry, extra) {
            e.extend(x);
        }
        self.lines.push(entry.to_string());
        self.parent = Some(uuid);
    }

    fn user(&mut self, ts: Option<&str>, content: Value, meta: bool) {
        self.msg_id = None;
        let mut extra = json!({ "message": { "role": "user", "content": content } });
        if meta {
            extra["isMeta"] = json!(true);
        }
        self.push("user", ts, extra);
    }

    fn assistant_block(&mut self, ts: Option<&str>, block: Value) {
        let id = self
            .msg_id
            .get_or_insert_with(|| format!("msg_akashic_{}", uuid::Uuid::new_v4().simple()))
            .clone();
        let model = self.opts.model.clone().unwrap_or_else(|| "imported".into());
        self.push(
            "assistant",
            ts,
            json!({ "message": {
                "id": id, "type": "message", "role": "assistant", "model": model,
                "content": [block], "stop_reason": Value::Null, "stop_sequence": Value::Null,
                "usage": { "input_tokens": 0, "output_tokens": 0 }
            }}),
        );
    }
}

/// Render the conversation as a Claude Code transcript (one JSON object per line).
pub fn to_claude(conv: &Conversation, opts: &Options, claude_version: &str) -> Result<String> {
    let mut w = ClaudeWriter {
        opts,
        lines: Vec::new(),
        parent: None,
        msg_id: None,
        version: claude_version.to_string(),
    };
    let items = normalize(&conv.items);
    // Calls with no Claude equivalent are rendered as text together with their output.
    let mut text_calls: std::collections::HashMap<String, String> = Default::default();
    let mut started = false;
    // One stable Claude id per source id (also for empty or invalid ids), shared by call and result.
    let mut ids: std::collections::HashMap<String, String> = Default::default();
    let mut tool_id = |raw: &str| -> String {
        ids.entry(raw.to_string())
            .or_insert_with(|| {
                let id = claude_id("toolu_", raw);
                if raw.is_empty() || id.len() > 64 {
                    format!("toolu_{}", uuid::Uuid::new_v4().simple())
                } else {
                    id
                }
            })
            .clone()
    };
    for item in &items {
        let ts = item.ts();
        if !started
            && !matches!(
                item,
                Item::User { .. } | Item::Note { .. } | Item::Compaction { .. }
            )
        {
            w.user(
                ts,
                json!("[Conversation imported by akashic; it begins mid-way.]"),
                true,
            );
        }
        started = true;
        match item {
            Item::User { text, .. } => w.user(ts, json!(text), false),
            Item::Note { text, .. } => w.user(ts, json!(text), false),
            Item::Compaction { text, .. } => {
                let prev = w.parent.take();
                w.msg_id = None;
                w.push(
                    "system",
                    ts,
                    json!({ "subtype": "compact_boundary", "content": "Conversation compacted",
                            "isMeta": false, "level": "info", "logicalParentUuid": prev,
                            "compactMetadata": { "trigger": "auto", "preTokens": 0 } }),
                );
                w.push(
                    "user",
                    ts,
                    json!({ "isCompactSummary": true, "isVisibleInTranscriptOnly": true,
                            "message": { "role": "user", "content": text } }),
                );
            }
            Item::Assistant { text, .. } => {
                w.assistant_block(ts, json!({ "type": "text", "text": text }))
            }
            Item::Reasoning { text, .. } => {
                if opts.reasoning == ReasoningMode::Text {
                    w.assistant_block(ts, json!({ "type": "text", "text": reasoning_text(text) }))
                }
            }
            Item::Call { id, tool, .. } => match to_claude_tool(tool) {
                Some((name, input)) => w.assistant_block(
                    ts,
                    json!({ "type": "tool_use", "id": tool_id(id), "name": name, "input": input }),
                ),
                None => {
                    text_calls.insert(id.clone(), describe_call(tool));
                }
            },
            Item::Output {
                id, text, is_error, ..
            } => {
                let body = spill(opts, id, text)?;
                if let Some(desc) = text_calls.remove(id) {
                    w.assistant_block(
                        ts,
                        json!({ "type": "text", "text": format!("{desc}\nResult:\n{body}") }),
                    );
                } else {
                    w.user(
                        ts,
                        json!([{ "type": "tool_result", "tool_use_id": tool_id(id),
                                 "content": body, "is_error": is_error }]),
                        false,
                    );
                }
            }
        }
    }
    w.user(None, json!(opts.handoff_note), true);
    Ok(w.lines.join("\n") + "\n")
}

// ---------------------------------------------------------------- IR -> Codex

struct CodexWriter {
    lines: Vec<String>,
    turn: Option<String>,
    last_agent: Option<String>,
}

impl CodexWriter {
    fn line(&mut self, ts: Option<&str>, ty: &str, payload: Value) {
        let ts = ts.map(codex_ts).unwrap_or_else(now_ts);
        self.lines
            .push(json!({ "timestamp": ts, "type": ty, "payload": payload }).to_string());
    }
    fn item(&mut self, ts: Option<&str>, payload: Value) {
        self.line(ts, "response_item", payload);
    }
    fn event(&mut self, ts: Option<&str>, payload: Value) {
        self.line(ts, "event_msg", payload);
    }
    fn start_turn(&mut self, ts: Option<&str>) {
        self.end_turn(ts);
        let id = uuid::Uuid::now_v7().to_string();
        self.event(
            ts,
            json!({ "type": "task_started", "turn_id": id, "model_context_window": Value::Null }),
        );
        self.turn = Some(id);
    }
    fn end_turn(&mut self, ts: Option<&str>) {
        if let Some(id) = self.turn.take() {
            let last = self.last_agent.take();
            self.event(
                ts,
                json!({ "type": "task_complete", "turn_id": id, "last_agent_message": last }),
            );
        }
    }
    fn assistant(&mut self, ts: Option<&str>, text: &str) {
        self.item(
            ts,
            json!({ "type": "message", "role": "assistant",
            "content": [{ "type": "output_text", "text": text }] }),
        );
        self.event(ts, json!({ "type": "agent_message", "message": text }));
        self.last_agent = Some(text.to_string());
    }
    fn user(&mut self, ts: Option<&str>, text: &str, show: bool) {
        self.item(
            ts,
            json!({ "type": "message", "role": "user",
            "content": [{ "type": "input_text", "text": text }] }),
        );
        if show {
            self.event(
                ts,
                json!({ "type": "user_message", "message": text, "local_images": [] }),
            );
        }
    }
}

/// Codex wants `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn codex_ts(ts: &str) -> String {
    if crate::util::stamp19(ts).is_none() {
        return now_ts();
    }
    let base = ts.trim_end_matches('Z');
    let (secs, frac) = base.split_once('.').unwrap_or((base, "0"));
    let frac: String = frac
        .chars()
        .filter(char::is_ascii_digit)
        .chain("000".chars())
        .take(3)
        .collect();
    if secs.len() == 19 {
        format!("{secs}.{frac}Z")
    } else {
        now_ts()
    }
}

/// Render the conversation as a Codex rollout. Returns (file name, contents).
pub fn to_codex(conv: &Conversation, opts: &Options) -> Result<(String, String)> {
    let mut w = CodexWriter {
        lines: Vec::new(),
        turn: None,
        last_agent: None,
    };
    let start = conv
        .items
        .first()
        .and_then(|i| i.ts())
        .map(codex_ts)
        .unwrap_or_else(now_ts);
    let mut meta = json!({
        "id": opts.session_id, "timestamp": start, "cwd": opts.cwd,
        "originator": "akashic", "cli_version": env!("CARGO_PKG_VERSION"),
        "source": "cli", "model_provider": "openai",
    });
    if let Some(b) = &opts.git_branch {
        meta["git"] = json!({ "branch": b });
    }
    w.line(Some(&start), "session_meta", meta);

    let items = normalize(&conv.items);
    let mut text_calls: std::collections::HashMap<String, String> = Default::default();
    for item in &items {
        let ts = item.ts();
        match item {
            Item::User { text, .. } => {
                w.start_turn(ts);
                w.user(ts, text, true);
            }
            Item::Note { text, .. } => {
                w.start_turn(ts);
                w.user(ts, text, true);
            }
            Item::Compaction { text, .. } => {
                w.end_turn(ts);
                w.line(ts, "compacted", json!({ "message": text }));
            }
            Item::Assistant { text, .. } => {
                if w.turn.is_none() {
                    w.start_turn(ts);
                }
                w.assistant(ts, text);
            }
            Item::Reasoning { text, .. } => {
                if w.turn.is_none() {
                    w.start_turn(ts);
                }
                // Shown in the Codex UI as reasoning; the model sees it only in text mode.
                w.event(ts, json!({ "type": "agent_reasoning", "text": text }));
                if opts.reasoning == ReasoningMode::Text {
                    w.item(
                        ts,
                        json!({ "type": "message", "role": "assistant",
                        "content": [{ "type": "output_text", "text": reasoning_text(text) }] }),
                    );
                }
            }
            Item::Call { id, tool, .. } => {
                if w.turn.is_none() {
                    w.start_turn(ts);
                }
                let patch = match tool {
                    Tool::Patch { patch } => Some(patch.clone()),
                    Tool::WriteFile { .. } | Tool::Edit { .. } => make_patch(tool),
                    _ => None,
                };
                if let Some(patch) = patch {
                    w.item(
                        ts,
                        json!({ "type": "custom_tool_call", "status": "completed",
                        "call_id": id, "name": "apply_patch", "input": patch }),
                    );
                } else if let Some(cmd) = as_shell(tool) {
                    let mut args = json!({ "cmd": cmd });
                    if let Tool::Shell {
                        workdir: Some(wd), ..
                    } = tool
                    {
                        args["workdir"] = json!(wd);
                    }
                    w.item(
                        ts,
                        json!({ "type": "function_call", "name": "exec_command",
                        "arguments": args.to_string(), "call_id": id }),
                    );
                } else {
                    text_calls.insert(id.clone(), describe_call(tool));
                }
            }
            Item::Output { id, text, .. } => {
                let body = spill(opts, id, text)?;
                if let Some(desc) = text_calls.remove(id) {
                    w.assistant(ts, &format!("{desc}\nResult:\n{body}"));
                    continue;
                }
                let is_patch = items.iter().any(|i| matches!(i, Item::Call { id: cid, tool, .. }
                    if cid == id && matches!(tool, Tool::Patch { .. } | Tool::WriteFile { .. } | Tool::Edit { .. })));
                let ty = if is_patch {
                    "custom_tool_call_output"
                } else {
                    "function_call_output"
                };
                w.item(ts, json!({ "type": ty, "call_id": id, "output": body }));
            }
        }
    }
    if w.turn.is_none() {
        w.start_turn(None);
    }
    w.user(None, &opts.handoff_note, false);
    w.end_turn(None);

    let stamp = crate::util::stamp19(&start)
        .unwrap_or_else(|| crate::util::utc_now()[..19].to_string())
        .replace(':', "-");
    let name = format!("rollout-{stamp}-{}.jsonl", opts.session_id);
    Ok((name, w.lines.join("\n") + "\n"))
}

/// `sessions/YYYY/MM/DD` for a rollout file name.
pub fn codex_day_dir(codex_home: &Path, file_name: &str) -> PathBuf {
    let stamp = file_name.trim_start_matches("rollout-");
    let (y, m, d) = (&stamp[0..4], &stamp[5..7], &stamp[8..10]);
    codex_home.join("sessions").join(y).join(m).join(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share::ir::{from_claude, from_codex};

    fn opts(dir: &Path) -> Options {
        Options {
            session_id: "0190a0b0-0000-7000-8000-000000000001".into(),
            cwd: "/work/proj".into(),
            model: Some("m".into()),
            git_branch: Some("main".into()),
            reasoning: ReasoningMode::Text,
            spill_dir: dir.join("spill"),
            max_inline: 100,
            handoff_note: "note".into(),
        }
    }

    fn sample() -> Conversation {
        Conversation {
            items: vec![
                Item::User {
                    text: "fix the bug".into(),
                    ts: Some("2026-01-02T03:04:05.123Z".into()),
                },
                Item::Reasoning {
                    text: "look at main.rs".into(),
                    ts: None,
                },
                Item::Call {
                    id: "c1".into(),
                    tool: Tool::Shell {
                        command: "cargo test".into(),
                        workdir: None,
                    },
                    ts: None,
                },
                Item::Output {
                    id: "c1".into(),
                    text: "x".repeat(500),
                    is_error: false,
                    ts: None,
                },
                Item::Call {
                    id: "c2".into(),
                    tool: Tool::Edit {
                        path: "/work/proj/a.rs".into(),
                        old: "a\nb".into(),
                        new: "a\nc".into(),
                    },
                    ts: None,
                },
                Item::Output {
                    id: "c2".into(),
                    text: "ok".into(),
                    is_error: false,
                    ts: None,
                },
                Item::Call {
                    id: "c3".into(),
                    tool: Tool::Other {
                        name: "WebFetch".into(),
                        input: json!({"url": "u"}),
                    },
                    ts: None,
                },
                Item::Output {
                    id: "c3".into(),
                    text: "page".into(),
                    is_error: false,
                    ts: None,
                },
                Item::Call {
                    id: "c4".into(),
                    tool: Tool::Shell {
                        command: "ls".into(),
                        workdir: None,
                    },
                    ts: None,
                },
                Item::Assistant {
                    text: "done".into(),
                    ts: None,
                },
            ],
            model: None,
            title: None,
        }
    }

    #[test]
    fn claude_round_trip_keeps_tools() {
        let dir = tempfile::tempdir().unwrap();
        let o = opts(dir.path());
        let out = to_claude(&sample(), &o, "2.1.0").unwrap();
        let back = from_claude(&out);
        let calls: Vec<_> = back
            .items
            .iter()
            .filter(|i| matches!(i, Item::Call { .. }))
            .collect();
        assert_eq!(calls.len(), 3, "{out}"); // Bash, Edit, ls; WebFetch became text
        assert!(back.items.iter().any(|i| matches!(
            i,
            Item::Call {
                tool: Tool::Edit { .. },
                ..
            }
        )));
        // The long output was spilled to a file and referenced.
        let spilled = std::fs::read_to_string(dir.path().join("spill/c1.txt")).unwrap();
        assert_eq!(spilled.len(), 500);
        assert!(out.contains("Full output saved to"));
        // The unanswered call got a synthetic result.
        assert!(out.contains("no output was recorded"));
        // Reasoning is carried as text.
        assert!(out.contains("my earlier reasoning"));
        for line in out.lines() {
            serde_json::from_str::<Value>(line).unwrap();
        }
    }

    #[test]
    fn codex_round_trip_keeps_tools() {
        let dir = tempfile::tempdir().unwrap();
        let o = opts(dir.path());
        let (name, out) = to_codex(&sample(), &o).unwrap();
        assert!(name.starts_with("rollout-2026-01-02T03-04-05-"));
        assert_eq!(
            codex_day_dir(Path::new("/h"), &name),
            PathBuf::from("/h/sessions/2026/01/02")
        );
        let back = from_codex(&out);
        assert!(back.items.iter().any(|i| matches!(i, Item::Call { tool: Tool::Shell { command, .. }, .. } if command == "cargo test")));
        assert!(back.items.iter().any(|i| matches!(
            i,
            Item::Call {
                tool: Tool::Patch { .. },
                ..
            }
        )));
        assert!(out.contains("\"type\":\"user_message\""));
        assert!(out.contains("\"type\":\"agent_reasoning\""));
        assert!(out.contains("\"type\":\"task_complete\""));
        let first: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
        assert_eq!(first["type"], "session_meta");
        assert_eq!(first["payload"]["cwd"], "/work/proj");
    }
}
