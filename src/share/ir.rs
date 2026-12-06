//! A harness-neutral conversation, used when a session is opened in a different harness.
//!
//! Readers turn a native transcript (Claude Code JSONL, Codex rollout) into `Item`s, keeping tool
//! calls structured so writers can map them onto the target harness's own tools instead of
//! flattening them to text.

use serde_json::{Value, json};

use crate::sources::collect_text;

#[derive(Debug, Clone, PartialEq)]
pub enum Tool {
    Shell {
        command: String,
        workdir: Option<String>,
    },
    ReadFile {
        path: String,
        offset: Option<u64>,
        limit: Option<u64>,
    },
    WriteFile {
        path: String,
        content: String,
    },
    Edit {
        path: String,
        old: String,
        new: String,
    },
    /// A Codex `apply_patch` envelope (`*** Begin Patch` ... `*** End Patch`).
    Patch {
        patch: String,
    },
    Grep {
        pattern: String,
        path: Option<String>,
        glob: Option<String>,
    },
    Glob {
        pattern: String,
        path: Option<String>,
    },
    /// Anything without an equivalent; rendered as text in the target.
    Other {
        name: String,
        input: Value,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User {
        text: String,
        ts: Option<String>,
    },
    Assistant {
        text: String,
        ts: Option<String>,
    },
    Reasoning {
        text: String,
        ts: Option<String>,
    },
    Call {
        id: String,
        tool: Tool,
        ts: Option<String>,
    },
    Output {
        id: String,
        text: String,
        is_error: bool,
        ts: Option<String>,
    },
    /// Carried-over context the model should see as a user-side note.
    Note {
        text: String,
        ts: Option<String>,
    },
    /// The agent compacted its context: the model continues from this summary, while the
    /// earlier items stay visible in the transcript.
    Compaction {
        text: String,
        ts: Option<String>,
    },
}

impl Item {
    pub fn ts(&self) -> Option<&str> {
        match self {
            Item::User { ts, .. }
            | Item::Assistant { ts, .. }
            | Item::Reasoning { ts, .. }
            | Item::Call { ts, .. }
            | Item::Output { ts, .. }
            | Item::Note { ts, .. }
            | Item::Compaction { ts, .. } => ts.as_deref(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Conversation {
    pub items: Vec<Item>,
    pub model: Option<String>,
    pub title: Option<String>,
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn u(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

/// Remove harness-injected `<system-reminder>` blocks from user text.
fn strip_reminders(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<system-reminder>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</system-reminder>") {
            Some(end) => rest = &rest[start + end + "</system-reminder>".len()..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

// ---------------------------------------------------------------- Claude Code -> IR

pub fn claude_tool(name: &str, input: &Value) -> Tool {
    match name {
        "Bash" => Tool::Shell {
            command: s(input, "command").unwrap_or_default(),
            workdir: None,
        },
        "Read" => Tool::ReadFile {
            path: s(input, "file_path").unwrap_or_default(),
            offset: u(input, "offset"),
            limit: u(input, "limit"),
        },
        "Write" => Tool::WriteFile {
            path: s(input, "file_path").unwrap_or_default(),
            content: s(input, "content").unwrap_or_default(),
        },
        "Edit"
            if !input
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false) =>
        {
            Tool::Edit {
                path: s(input, "file_path").unwrap_or_default(),
                old: s(input, "old_string").unwrap_or_default(),
                new: s(input, "new_string").unwrap_or_default(),
            }
        }
        "Grep" => Tool::Grep {
            pattern: s(input, "pattern").unwrap_or_default(),
            path: s(input, "path"),
            glob: s(input, "glob"),
        },
        "Glob" => Tool::Glob {
            pattern: s(input, "pattern").unwrap_or_default(),
            path: s(input, "path"),
        },
        _ => Tool::Other {
            name: name.to_string(),
            input: input.clone(),
        },
    }
}

/// Read a Claude Code transcript (already sanitized) into IR, following the active branch.
pub fn from_claude(jsonl: &str) -> Conversation {
    let entries: Vec<Value> = jsonl
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    let mut conv = Conversation::default();
    for e in &entries {
        if s(e, "type").as_deref() == Some("ai-title")
            && let Some(t) = s(e, "aiTitle")
        {
            conv.title = Some(t);
        }
    }
    let chain = active_chain(&entries);
    for e in chain {
        let ts = s(e, "timestamp");
        let ty = s(e, "type").unwrap_or_default();
        if ty == "attachment" {
            let a = &e["attachment"];
            match a.get("type").and_then(Value::as_str) {
                Some("queued_command") => {
                    if let Some(p) = s(a, "prompt").filter(|p| !p.trim().is_empty()) {
                        conv.items.push(Item::User { text: p, ts });
                    }
                }
                Some("file") => {
                    let name = s(a, "displayPath")
                        .or_else(|| s(a, "filename"))
                        .unwrap_or_default();
                    let body = a
                        .pointer("/content/file/content")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    conv.items.push(Item::Note {
                        text: clip(&format!("[The user attached {name}]\n{body}"), NOTE_CAP),
                        ts,
                    });
                }
                _ => {}
            }
            continue;
        }
        let Some(msg) = e.get("message") else {
            continue;
        };
        if ty == "assistant"
            && let Some(m) = s(msg, "model")
            && !m.starts_with('<')
        {
            conv.model = Some(m);
        }
        let content = msg.get("content").cloned().unwrap_or(Value::Null);
        match ty.as_str() {
            "user" => {
                if e.get("isMeta").and_then(Value::as_bool).unwrap_or(false) {
                    // Harness-injected text the model did read (expanded slash commands, skill
                    // bodies, hook feedback): keep it as context, minus UI-only caveats.
                    let text = strip_reminders(&collect_text(&content));
                    if !text.is_empty()
                        && !text.starts_with("Caveat:")
                        && !text.starts_with("<local-command-caveat>")
                    {
                        conv.items.push(Item::Note {
                            text: clip(&text, NOTE_CAP),
                            ts,
                        });
                    }
                    continue;
                }
                let compact = e
                    .get("isCompactSummary")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                match &content {
                    Value::String(t) => push_user(&mut conv, t, compact, ts),
                    Value::Array(blocks) => {
                        let mut text = String::new();
                        for b in blocks {
                            match s(b, "type").as_deref() {
                                Some("tool_result") => conv.items.push(Item::Output {
                                    id: s(b, "tool_use_id").unwrap_or_default(),
                                    text: collect_text(b.get("content").unwrap_or(&Value::Null)),
                                    is_error: b
                                        .get("is_error")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                    ts: ts.clone(),
                                }),
                                Some("text") => {
                                    if !text.is_empty() {
                                        text.push('\n');
                                    }
                                    text.push_str(&s(b, "text").unwrap_or_default());
                                }
                                Some("image") => text.push_str("\n[image]"),
                                _ => {}
                            }
                        }
                        push_user(&mut conv, &text, compact, ts);
                    }
                    _ => {}
                }
            }
            "assistant" => {
                let Value::Array(blocks) = &content else {
                    continue;
                };
                for b in blocks {
                    match s(b, "type").as_deref() {
                        Some("text") => {
                            let t = s(b, "text").unwrap_or_default();
                            if !t.trim().is_empty() {
                                conv.items.push(Item::Assistant {
                                    text: t,
                                    ts: ts.clone(),
                                });
                            }
                        }
                        Some("thinking") => {
                            let t = s(b, "thinking").unwrap_or_default();
                            if !t.trim().is_empty() {
                                conv.items.push(Item::Reasoning {
                                    text: t,
                                    ts: ts.clone(),
                                });
                            }
                        }
                        Some("tool_use") => conv.items.push(Item::Call {
                            id: s(b, "id").unwrap_or_default(),
                            tool: claude_tool(
                                &s(b, "name").unwrap_or_default(),
                                b.get("input").unwrap_or(&Value::Null),
                            ),
                            ts: ts.clone(),
                        }),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    conv
}

const NOTE_CAP: usize = 16 * 1024;

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut c = max;
    while !text.is_char_boundary(c) {
        c -= 1;
    }
    format!("{} … [{} more bytes]", &text[..c], text.len() - c)
}

fn push_user(conv: &mut Conversation, text: &str, compact: bool, ts: Option<String>) {
    let text = strip_reminders(text);
    if text.is_empty() {
        return;
    }
    // A slash command the user typed: keep it as the request it was ("/review PR 42").
    if text.starts_with("<command-name>") || text.starts_with("<command-message>") {
        let tag = |t: &str| {
            text.split(&format!("<{t}>"))
                .nth(1)
                .and_then(|r| r.split(&format!("</{t}>")).next())
                .map(str::trim)
                .unwrap_or("")
                .to_string()
        };
        let cmd = tag("command-name");
        let args = tag("command-args");
        let line = format!("{cmd} {args}").trim().to_string();
        if !line.is_empty() {
            conv.items.push(Item::User { text: line, ts });
        }
        return;
    }
    // Local command output and its caveat are UI noise, not prompts.
    if text.starts_with("<local-command-stdout>")
        || text.starts_with("<local-command-caveat>")
        || text.starts_with("Caveat: The messages below were generated")
    {
        return;
    }
    if compact {
        conv.items.push(Item::Compaction { text, ts });
    } else {
        conv.items.push(Item::User { text, ts });
    }
}

/// The entries on the path from the root to the newest leaf, in order. Claude Code transcripts
/// can branch (edits, retries); only the active branch is the conversation the model saw.
pub fn active_chain(entries: &[Value]) -> Vec<&Value> {
    use std::collections::HashMap;
    let by_uuid: HashMap<&str, &Value> = entries
        .iter()
        .filter_map(|e| e.get("uuid").and_then(Value::as_str).map(|u| (u, e)))
        .collect();
    let Some(leaf) = entries.iter().rev().find(|e| {
        matches!(
            e.get("type").and_then(Value::as_str),
            Some("user") | Some("assistant")
        ) && !e
            .get("isSidechain")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }) else {
        return Vec::new();
    };
    let mut chain = vec![leaf];
    let mut cur = leaf;
    let mut guard = 0;
    // A compact boundary has no parent but names the entry before it, so the walk continues
    // into the pre-compaction history.
    while let Some(p) = cur
        .get("parentUuid")
        .and_then(Value::as_str)
        .or_else(|| cur.get("logicalParentUuid").and_then(Value::as_str))
    {
        let Some(parent) = by_uuid.get(p) else { break };
        chain.push(parent);
        cur = parent;
        guard += 1;
        if guard > entries.len() {
            break;
        }
    }
    // Parallel tool calls are stored as a chain of assistant entries (call A -> call B), and each
    // result points at its own call, so only the last result lies on the walked path. Bring the
    // others back: user entries holding results for calls on the path.
    let on_path: std::collections::HashSet<&str> = chain
        .iter()
        .filter_map(|e| e.get("uuid").and_then(Value::as_str))
        .collect();
    let calls: std::collections::HashSet<&str> = chain
        .iter()
        .filter_map(|e| e.pointer("/message/content").and_then(Value::as_array))
        .flatten()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|b| b.get("id").and_then(Value::as_str))
        .collect();
    entries
        .iter()
        .filter(|e| {
            let uuid = e.get("uuid").and_then(Value::as_str);
            if uuid.is_some_and(|u| on_path.contains(u)) {
                return true;
            }
            let sidechain = e
                .get("isSidechain")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let parent_on_path = e
                .get("parentUuid")
                .and_then(Value::as_str)
                .is_some_and(|p| on_path.contains(p));
            let results: Vec<&str> = e
                .pointer("/message/content")
                .and_then(Value::as_array)
                .map(|bs| {
                    bs.iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                        .filter_map(|b| b.get("tool_use_id").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_default();
            !sidechain
                && parent_on_path
                && !results.is_empty()
                && results.iter().all(|id| calls.contains(id))
        })
        .collect()
}

// ---------------------------------------------------------------- Codex -> IR

/// Codex injects environment and instruction blocks as user messages.
fn codex_injected(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<environment_context>")
        || t.starts_with("<user_instructions>")
        || t.starts_with("# AGENTS.md instructions")
        || t.starts_with("<permissions instructions>")
        || t.starts_with("<user_shell_command>")
        || t.starts_with("<turn_aborted>")
        || t.starts_with("<collaboration_mode>")
        || t.starts_with("<skills_instructions>")
        || t.starts_with("<INSTRUCTIONS>")
}

fn codex_args(item: &Value) -> Value {
    match item.get("arguments") {
        Some(Value::String(a)) => serde_json::from_str(a).unwrap_or(Value::String(a.clone())),
        Some(v) => v.clone(),
        None => Value::Null,
    }
}

pub fn codex_tool(name: &str, args: &Value) -> Tool {
    let workdir = s(args, "workdir");
    match name {
        "exec_command" | "shell_command" | "shell" | "container.exec" | "local_shell" => {
            let command = match args.get("cmd").or_else(|| args.get("command")) {
                Some(Value::String(c)) => c.clone(),
                Some(Value::Array(parts)) => {
                    let parts: Vec<String> = parts
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    // ["bash", "-lc", "<script>"] is just the script.
                    if parts.len() == 3
                        && matches!(
                            parts[0].as_str(),
                            "bash" | "sh" | "zsh" | "/bin/bash" | "/bin/sh"
                        )
                        && matches!(parts[1].as_str(), "-lc" | "-c")
                    {
                        parts[2].clone()
                    } else {
                        shell_join(&parts)
                    }
                }
                _ => String::new(),
            };
            Tool::Shell { command, workdir }
        }
        "apply_patch" => Tool::Patch {
            patch: match args {
                Value::String(p) => p.clone(),
                other => s(other, "input")
                    .or_else(|| s(other, "patch"))
                    .unwrap_or_default(),
            },
        },
        _ => Tool::Other {
            name: name.to_string(),
            input: args.clone(),
        },
    }
}

fn shell_join(parts: &[String]) -> String {
    parts
        .iter()
        .map(|p| {
            if !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c))
            {
                p.clone()
            } else {
                format!("'{}'", p.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn codex_output(item: &Value) -> String {
    match item.get("output") {
        Some(Value::String(o)) => {
            // Older rollouts wrap output as JSON text {"output": "...", "metadata": {...}}.
            if let Ok(v) = serde_json::from_str::<Value>(o)
                && let Some(inner) = v.get("output").and_then(Value::as_str)
            {
                return inner.to_string();
            }
            o.clone()
        }
        Some(Value::Object(m)) => m
            .get("content")
            .map(collect_text)
            .unwrap_or_else(|| Value::Object(m.clone()).to_string()),
        Some(v) => collect_text(v),
        None => String::new(),
    }
}

/// Read a Codex rollout into IR.
pub fn from_codex(jsonl: &str) -> Conversation {
    let mut conv = Conversation::default();
    for line in jsonl.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let ts = s(&row, "timestamp");
        let p = row.get("payload").cloned().unwrap_or(Value::Null);
        match s(&row, "type").as_deref() {
            Some("turn_context") => {
                if let Some(m) = s(&p, "model") {
                    conv.model = Some(m);
                }
            }
            Some("compacted") => {
                let text = s(&p, "message")
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| {
                        // Remote compaction keeps a replacement history instead of a summary.
                        let kept: Vec<String> = p
                            .get("replacement_history")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter(|i| {
                                        i.get("type").and_then(Value::as_str) == Some("message")
                                    })
                                    .map(|i| collect_text(i.get("content").unwrap_or(&Value::Null)))
                                    .filter(|t| !t.trim().is_empty() && !codex_injected(t))
                                    .collect()
                            })
                            .unwrap_or_default();
                        if kept.is_empty() {
                            "[Earlier context was compacted by Codex.]".to_string()
                        } else {
                            clip(&kept.join("\n\n"), 32 * 1024)
                        }
                    });
                conv.items.push(Item::Compaction { text, ts });
            }
            Some("response_item") => codex_item(&mut conv, &p, ts),
            _ => {}
        }
    }
    conv
}

fn codex_item(conv: &mut Conversation, p: &Value, ts: Option<String>) {
    match s(p, "type").as_deref() {
        Some("message") => {
            let role = s(p, "role").unwrap_or_default();
            let text = collect_text(p.get("content").unwrap_or(&Value::Null));
            if text.trim().is_empty() {
                return;
            }
            match role.as_str() {
                "user" if !codex_injected(&text) => {
                    if conv.title.is_none() {
                        conv.title =
                            Some(text.lines().next().unwrap_or("").chars().take(80).collect());
                    }
                    conv.items.push(Item::User { text, ts })
                }
                "assistant" => conv.items.push(Item::Assistant { text, ts }),
                _ => {}
            }
        }
        Some("reasoning") => {
            let mut parts = Vec::new();
            for key in ["summary", "content"] {
                if let Some(Value::Array(xs)) = p.get(key) {
                    for x in xs {
                        if let Some(t) = s(x, "text").filter(|t| !t.trim().is_empty()) {
                            parts.push(t);
                        }
                    }
                }
            }
            if !parts.is_empty() {
                conv.items.push(Item::Reasoning {
                    text: parts.join("\n\n"),
                    ts,
                });
            }
        }
        Some("function_call") => conv.items.push(Item::Call {
            id: s(p, "call_id").unwrap_or_default(),
            tool: codex_tool(&s(p, "name").unwrap_or_default(), &codex_args(p)),
            ts,
        }),
        Some("custom_tool_call") => conv.items.push(Item::Call {
            id: s(p, "call_id").unwrap_or_default(),
            tool: codex_tool(
                &s(p, "name").unwrap_or_default(),
                &Value::String(s(p, "input").unwrap_or_default()),
            ),
            ts,
        }),
        Some("local_shell_call") => {
            let action = p.get("action").cloned().unwrap_or(Value::Null);
            let mut args =
                json!({"command": action.get("command").cloned().unwrap_or(Value::Null)});
            if let Some(w) = action.get("working_directory") {
                args["workdir"] = w.clone();
            }
            conv.items.push(Item::Call {
                id: s(p, "call_id").or_else(|| s(p, "id")).unwrap_or_default(),
                tool: codex_tool("local_shell", &args),
                ts,
            });
        }
        Some("function_call_output") | Some("custom_tool_call_output") => {
            conv.items.push(Item::Output {
                id: s(p, "call_id").unwrap_or_default(),
                text: codex_output(p),
                is_error: false,
                ts,
            })
        }
        Some("web_search_call") => {
            let q = p
                .pointer("/action/query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            conv.items.push(Item::Assistant {
                text: format!("[searched the web: {q}]"),
                ts,
            });
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- apply_patch helpers

#[derive(Debug, Clone, PartialEq)]
pub enum PatchOp {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<(String, String)>,
    },
}

/// Parse a Codex patch envelope. Each hunk becomes (old text, new text).
pub fn parse_patch(patch: &str) -> Option<Vec<PatchOp>> {
    let mut ops = Vec::new();
    let mut lines = patch.lines().peekable();
    while let Some(l) = lines.peek() {
        if l.trim() == "*** Begin Patch" {
            lines.next();
            break;
        }
        lines.next();
    }
    while let Some(line) = lines.next() {
        if line.trim() == "*** End Patch" {
            return Some(ops);
        }
        if let Some(path) = line.strip_prefix("*** Add File: ") {
            let mut content = String::new();
            while let Some(l) = lines.peek() {
                if l.starts_with("*** ") {
                    break;
                }
                content.push_str(l.strip_prefix('+').unwrap_or(l));
                content.push('\n');
                lines.next();
            }
            ops.push(PatchOp::Add {
                path: path.trim().into(),
                content,
            });
        } else if let Some(path) = line.strip_prefix("*** Delete File: ") {
            ops.push(PatchOp::Delete {
                path: path.trim().into(),
            });
        } else if let Some(path) = line.strip_prefix("*** Update File: ") {
            let mut move_to = None;
            let mut hunks = Vec::new();
            let (mut old, mut new) = (String::new(), String::new());
            while let Some(l) = lines.peek() {
                if l.trim() == "*** End of File" {
                    lines.next();
                    continue;
                }
                if let Some(dest) = l.strip_prefix("*** Move to: ") {
                    move_to = Some(dest.trim().to_string());
                    lines.next();
                    continue;
                }
                if l.starts_with("*** ") {
                    break;
                }
                let l = lines.next().unwrap_or_default();
                if l.trim() == "*** End of File" {
                    continue;
                }
                if l.starts_with("@@") {
                    if !old.is_empty() || !new.is_empty() {
                        hunks.push((std::mem::take(&mut old), std::mem::take(&mut new)));
                    }
                    continue;
                }
                match l.chars().next() {
                    Some('-') => {
                        old.push_str(&l[1..]);
                        old.push('\n');
                    }
                    Some('+') => {
                        new.push_str(&l[1..]);
                        new.push('\n');
                    }
                    Some(' ') => {
                        old.push_str(&l[1..]);
                        old.push('\n');
                        new.push_str(&l[1..]);
                        new.push('\n');
                    }
                    None => {
                        old.push('\n');
                        new.push('\n');
                    }
                    _ => {}
                }
            }
            if !old.is_empty() || !new.is_empty() {
                hunks.push((old, new));
            }
            ops.push(PatchOp::Update {
                path: path.trim().into(),
                move_to,
                hunks,
            });
        } else if !line.trim().is_empty() {
            return None;
        }
    }
    None
}

/// Build a Codex patch envelope for an edit or a new file.
pub fn make_patch(tool: &Tool) -> Option<String> {
    let mut p = String::from("*** Begin Patch\n");
    match tool {
        Tool::WriteFile { path, content } => {
            p.push_str(&format!("*** Add File: {path}\n"));
            for l in content.lines() {
                p.push('+');
                p.push_str(l);
                p.push('\n');
            }
        }
        // A patch replaces whole lines; an edit of part of a line would misdescribe the file.
        Tool::Edit { old, .. } if !old.contains('\n') => return None,
        Tool::Edit { path, old, new } => {
            p.push_str(&format!("*** Update File: {path}\n@@\n"));
            for l in old.lines() {
                p.push('-');
                p.push_str(l);
                p.push('\n');
            }
            for l in new.lines() {
                p.push('+');
                p.push_str(l);
                p.push('\n');
            }
        }
        _ => return None,
    }
    p.push_str("*** End Patch");
    Some(p)
}

/// A shell command equivalent to a read-only Claude tool, for harnesses without that tool.
pub fn as_shell(tool: &Tool) -> Option<String> {
    let q = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    Some(match tool {
        Tool::Shell { command, .. } => command.clone(),
        Tool::ReadFile {
            path,
            offset,
            limit,
        } => match (offset, limit) {
            (None, None) => format!("cat -n {}", q(path)),
            (o, l) => {
                let start = o.unwrap_or(1).max(1);
                let end = l
                    .map(|l| start + l - 1)
                    .map(|e| e.to_string())
                    .unwrap_or("$".into());
                format!("sed -n '{start},{end}p' {}", q(path))
            }
        },
        Tool::Grep {
            pattern,
            path,
            glob,
        } => {
            let mut c = format!("rg -n {}", q(pattern));
            if let Some(g) = glob {
                c.push_str(&format!(" -g {}", q(g)));
            }
            if let Some(p) = path {
                c.push(' ');
                c.push_str(&q(p));
            }
            c
        }
        Tool::Glob { pattern, path } => {
            let mut c = format!("rg --files -g {}", q(pattern));
            if let Some(p) = path {
                c.push(' ');
                c.push_str(&q(p));
            }
            c
        }
        _ => return None,
    })
}

/// Plain-text rendering of a tool call for harnesses that have no equivalent tool.
pub fn describe_call(tool: &Tool) -> String {
    match tool {
        Tool::Other { name, input } => {
            let mut args = serde_json::to_string(input).unwrap_or_default();
            if args.len() > 2000 {
                let mut cut = 2000;
                while !args.is_char_boundary(cut) {
                    cut -= 1;
                }
                args.truncate(cut);
                args.push('…');
            }
            format!("[called tool `{name}` with {args}]")
        }
        Tool::Patch { patch } => format!("[applied patch]\n{patch}"),
        Tool::WriteFile { path, content } => {
            format!("[wrote {path} ({} lines)]", content.lines().count().max(1))
        }
        Tool::Edit { path, old, new } => {
            let short = |t: &str| -> String {
                let one = t.replace('\n', "⏎");
                if one.chars().count() > 300 {
                    one.chars().take(300).collect::<String>() + "…"
                } else {
                    one
                }
            };
            format!(
                "[edited {path}: replaced `{}` with `{}`]",
                short(old),
                short(new)
            )
        }
        other => match as_shell(other) {
            Some(c) => format!("[ran `{c}`]"),
            None => format!("{other:?}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_round_trip() {
        let edit = Tool::Edit {
            path: "/r/a.txt".into(),
            old: "one\ntwo".into(),
            new: "one\nTWO".into(),
        };
        let p = make_patch(&edit).unwrap();
        let ops = parse_patch(&p).unwrap();
        assert_eq!(
            ops,
            vec![PatchOp::Update {
                path: "/r/a.txt".into(),
                move_to: None,
                hunks: vec![("one\ntwo\n".into(), "one\nTWO\n".into())]
            }]
        );
        let add = make_patch(&Tool::WriteFile {
            path: "n.txt".into(),
            content: "a\nb\n".into(),
        })
        .unwrap();
        assert_eq!(
            parse_patch(&add).unwrap(),
            vec![PatchOp::Add {
                path: "n.txt".into(),
                content: "a\nb\n".into()
            }]
        );
    }

    #[test]
    fn codex_shell_shapes() {
        assert_eq!(
            codex_tool("shell", &json!({"command": ["bash", "-lc", "ls -la"]})),
            Tool::Shell {
                command: "ls -la".into(),
                workdir: None
            }
        );
        assert_eq!(
            codex_tool(
                "exec_command",
                &json!({"cmd": "cargo test", "workdir": "/w"})
            ),
            Tool::Shell {
                command: "cargo test".into(),
                workdir: Some("/w".into())
            }
        );
        assert_eq!(
            codex_tool("shell", &json!({"command": ["git", "commit", "-m", "a b"]})),
            Tool::Shell {
                command: "git commit -m 'a b'".into(),
                workdir: None
            }
        );
    }

    fn line(v: Value) -> String {
        v.to_string() + "\n"
    }

    #[test]
    fn parallel_tool_results_all_survive() {
        // Claude stores parallel calls as a1 -> a2, and each result points at its own call.
        let t = [
            json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"go"}}),
            json!({"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"role":"assistant","content":[{"type":"tool_use","id":"tA","name":"Bash","input":{"command":"ls"}}]}}),
            json!({"type":"assistant","uuid":"a2","parentUuid":"a1","message":{"role":"assistant","content":[{"type":"tool_use","id":"tB","name":"Bash","input":{"command":"pwd"}}]}}),
            json!({"type":"user","uuid":"r1","parentUuid":"a1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tA","content":"out A"}]}}),
            json!({"type":"user","uuid":"r2","parentUuid":"a2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tB","content":"out B"}]}}),
            json!({"type":"assistant","uuid":"a3","parentUuid":"r2","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}),
        ]
        .into_iter()
        .map(line)
        .collect::<String>();
        let conv = from_claude(&t);
        let outputs: Vec<&str> = conv
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Output { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(outputs, vec!["out A", "out B"]);
    }

    #[test]
    fn keeps_what_the_model_saw() {
        let t = [
            json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"<command-name>/review</command-name>\n<command-message>review</command-message>\n<command-args>PR 42 please</command-args>"}}),
            json!({"type":"user","uuid":"u2","parentUuid":"u1","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Review the pull request carefully."}]}}),
            json!({"type":"user","uuid":"u3","parentUuid":"u2","isMeta":true,"message":{"role":"user","content":"Caveat: The messages below were generated by the user"}}),
            json!({"type":"attachment","uuid":"x1","parentUuid":"u3","attachment":{"type":"queued_command","prompt":"also check tests"}}),
            json!({"type":"attachment","uuid":"x2","parentUuid":"x1","attachment":{"type":"file","displayPath":"src/a.rs","content":{"file":{"content":"fn a() {}"}}}}),
            json!({"type":"assistant","uuid":"a1","parentUuid":"x2","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}),
        ]
        .into_iter()
        .map(line)
        .collect::<String>();
        let conv = from_claude(&t);
        assert_eq!(
            conv.items[0],
            Item::User {
                text: "/review PR 42 please".into(),
                ts: None
            }
        );
        assert!(
            matches!(&conv.items[1], Item::Note { text, .. } if text.contains("Review the pull request"))
        );
        assert!(matches!(&conv.items[2], Item::User { text, .. } if text == "also check tests"));
        assert!(
            matches!(&conv.items[3], Item::Note { text, .. } if text.contains("src/a.rs") && text.contains("fn a()"))
        );
        assert!(
            !conv
                .items
                .iter()
                .any(|i| matches!(i, Item::Note { text, .. } if text.contains("Caveat")))
        );
    }

    #[test]
    fn patch_with_end_of_file_marker() {
        let p = "*** Begin Patch\n*** Update File: a.txt\n@@ fn main\n-x\n+y\n*** End of File\n*** End Patch";
        assert_eq!(
            parse_patch(p).unwrap(),
            vec![PatchOp::Update {
                path: "a.txt".into(),
                move_to: None,
                hunks: vec![("x\n".into(), "y\n".into())]
            }]
        );
    }

    #[test]
    fn partial_line_edits_are_not_patches() {
        let frag = Tool::Edit {
            path: "a.rs".into(),
            old: "foo(1)".into(),
            new: "foo(2)".into(),
        };
        assert!(make_patch(&frag).is_none());
        assert!(describe_call(&frag).contains("replaced `foo(1)` with `foo(2)`"));
    }

    #[test]
    fn codex_remote_compaction_becomes_a_summary() {
        let t = [
            json!({"timestamp":"2026-01-01T00:00:00.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"old stuff"}]}}),
            json!({"timestamp":"2026-01-01T00:00:01.000Z","type":"compacted","payload":{"message":"","replacement_history":[{"type":"message","role":"user","content":[{"type":"input_text","text":"kept request"}]}]}}),
            json!({"timestamp":"2026-01-01T00:00:02.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"new"}]}}),
        ]
        .into_iter()
        .map(line)
        .collect::<String>();
        let conv = from_codex(&t);
        assert!(
            matches!(&conv.items[1], Item::Compaction { text, .. } if text.contains("kept request"))
        );
    }

    #[test]
    fn strips_reminders() {
        assert_eq!(
            strip_reminders("hi <system-reminder>x</system-reminder> there"),
            "hi  there"
        );
    }
}
