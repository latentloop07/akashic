//! Native transcripts: cleaning them for sharing, and placing them for the same harness.
//!
//! A Claude Code transcript carries much more than the conversation: account and organization
//! ids, raw API requests, cost data, credential routing, file-history backups. Sharing keeps
//! only conversation entries and a small set of known keys, re-linking the `parentUuid` chain
//! around anything removed so Claude Code still sees one unbroken conversation.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::redact::{Redactor, walk_strings};

const CLAUDE_TYPES: &[&str] = &[
    "user",
    "assistant",
    "system",
    "attachment",
    "summary",
    "ai-title",
    "custom-title",
];

const CLAUDE_KEYS: &[&str] = &[
    "type",
    "subtype",
    "uuid",
    "parentUuid",
    "logicalParentUuid",
    "isSidechain",
    "userType",
    "cwd",
    "sessionId",
    "version",
    "gitBranch",
    "timestamp",
    "message",
    "toolUseResult",
    "isMeta",
    "isCompactSummary",
    "isVisibleInTranscriptOnly",
    "content",
    "level",
    "compactMetadata",
    "sourceToolUseID",
    "sourceToolAssistantUUID",
    "attachment",
    "aiTitle",
    "customTitle",
    "summary",
    "leafUuid",
    "agentId",
];

const MESSAGE_KEYS: &[&str] = &[
    "id",
    "type",
    "role",
    "model",
    "content",
    "stop_reason",
    "stop_sequence",
    "usage",
];

/// System entries that matter for reconstructing context.
const SYSTEM_SUBTYPES: &[&str] = &["compact_boundary"];

/// Attachments that carry conversation context (files the user referenced, edits, compaction).
const ATTACHMENT_TYPES: &[&str] = &[
    "file",
    "edited_text_file",
    "compact_file_reference",
    "queued_command",
    "plan_mode_exit",
];

pub struct Cleaned {
    pub jsonl: String,
    pub dropped: usize,
    /// Last permission mode recorded in the transcript.
    pub permission_mode: Option<String>,
}

/// Keep only conversation content, with the parent chain re-linked around removed entries.
pub fn clean_claude(jsonl: &[u8], redactor: &mut Redactor) -> Cleaned {
    let text = String::from_utf8_lossy(jsonl);
    let mut skip_to: HashMap<String, Option<String>> = HashMap::new();
    let mut out = String::with_capacity(text.len() / 2);
    let mut dropped = 0;
    let mut permission_mode = None;
    let resolve = |id: Option<String>, map: &HashMap<String, Option<String>>| {
        let mut cur = id;
        let mut hops = 0;
        while let Some(c) = cur.as_ref() {
            match map.get(c) {
                Some(next) if hops < 10_000 => {
                    cur = next.clone();
                    hops += 1;
                }
                _ => break,
            }
        }
        cur
    };
    for line in text.lines() {
        let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let ty = entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if ty == "permission-mode"
            && let Some(m) = entry.get("permissionMode").and_then(Value::as_str)
        {
            permission_mode = Some(m.to_string());
        }
        let keep = CLAUDE_TYPES.contains(&ty.as_str())
            && match ty.as_str() {
                "system" => entry
                    .get("subtype")
                    .and_then(Value::as_str)
                    .is_some_and(|s| SYSTEM_SUBTYPES.contains(&s)),
                "attachment" => entry
                    .get("attachment")
                    .and_then(|a| a.get("type"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| ATTACHMENT_TYPES.contains(&s)),
                "assistant" => !entry
                    .get("isApiErrorMessage")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                _ => true,
            };
        let uuid = entry
            .get("uuid")
            .and_then(Value::as_str)
            .map(str::to_string);
        let parent = entry
            .get("parentUuid")
            .and_then(Value::as_str)
            .map(str::to_string);
        if !keep {
            dropped += 1;
            if let Some(u) = uuid {
                let p = resolve(parent, &skip_to);
                skip_to.insert(u, p);
            }
            continue;
        }
        let mut clean = Map::new();
        for key in CLAUDE_KEYS {
            if let Some(v) = entry.get(*key) {
                clean.insert((*key).to_string(), v.clone());
            }
        }
        if let Some(Value::Object(msg)) = clean.get_mut("message") {
            msg.retain(|k, _| MESSAGE_KEYS.contains(&k.as_str()));
        }
        if clean.contains_key("parentUuid") {
            clean.insert("parentUuid".into(), json!(resolve(parent, &skip_to)));
        }
        if let Some(lp) = clean
            .get("logicalParentUuid")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            clean.insert(
                "logicalParentUuid".into(),
                json!(resolve(Some(lp), &skip_to)),
            );
        }
        let mut v = Value::Object(clean);
        redactor.scrub_json(&mut v);
        out.push_str(&v.to_string());
        out.push('\n');
    }
    Cleaned {
        jsonl: out,
        dropped,
        permission_mode,
    }
}

/// Codex rollouts are already conversation-focused; scrub secrets and keep everything.
pub fn clean_codex(
    jsonl: &[u8],
    redactor: &mut Redactor,
) -> (String, Option<String>, Option<String>) {
    let text = String::from_utf8_lossy(jsonl);
    let mut out = String::with_capacity(text.len());
    let (mut approval, mut sandbox) = (None, None);
    for line in text.lines() {
        let Ok(mut v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) == Some("turn_context") {
            let p = &v["payload"];
            if let Some(a) = p.get("approval_policy").and_then(Value::as_str) {
                approval = Some(a.to_string());
            }
            let s = p
                .pointer("/sandbox_policy/type")
                .or_else(|| p.pointer("/sandbox_policy/mode"))
                .or_else(|| p.get("sandbox_mode"))
                .and_then(Value::as_str);
            if let Some(s) = s {
                sandbox = Some(s.to_string());
            }
        }
        redactor.scrub_json(&mut v);
        out.push_str(&v.to_string());
        out.push('\n');
    }
    (out, approval, sandbox)
}

/// Replace path prefixes everywhere in a JSON line, longest `from` first.
#[derive(Debug, Clone, Default)]
pub struct PathMap(Vec<(String, String)>);

impl PathMap {
    pub fn add(&mut self, from: &str, to: &str) {
        let from = from.trim_end_matches('/');
        let to = to.trim_end_matches('/');
        if from.len() < 2 || from == to || self.0.iter().any(|(f, _)| f == from) {
            return;
        }
        self.0.push((from.to_string(), to.to_string()));
        self.0.sort_by_key(|(f, _)| std::cmp::Reverse(f.len()));
    }

    pub fn apply_str(&self, s: &str) -> Option<String> {
        if !self.0.iter().any(|(f, _)| s.contains(f.as_str())) {
            return None;
        }
        // One left-to-right pass, longest match at each position, so replacements never cascade.
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        let bytes = s.as_bytes();
        'outer: while i < s.len() {
            for (from, to) in &self.0 {
                if bytes[i..].starts_with(from.as_bytes()) {
                    let end = i + from.len();
                    // Only whole path components: next char must end the component.
                    let next = s[end..].chars().next();
                    if next
                        .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '.'))
                    {
                        out.push_str(to);
                        i = end;
                        continue 'outer;
                    }
                }
            }
            let ch = s[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8().max(1);
        }
        Some(out)
    }

    pub fn apply_json(&self, v: &mut Value) {
        walk_strings(v, &mut |s| {
            if let Some(n) = self.apply_str(s) {
                *s = n;
            }
        });
    }

    pub fn apply_jsonl(&self, jsonl: &str, mut each: impl FnMut(&mut Value)) -> String {
        let mut out = String::with_capacity(jsonl.len());
        for line in jsonl.lines() {
            let Ok(mut v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            self.apply_json(&mut v);
            each(&mut v);
            out.push_str(&v.to_string());
            out.push('\n');
        }
        out
    }
}

/// Claude Code's project directory name for a working directory.
pub fn claude_project_dir(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_and_relinks() {
        let input = [
            json!({"type":"session-owner","accountUuid":"acct","organizationUuid":"org","sessionId":"s"}),
            json!({"type":"user","uuid":"u1","parentUuid":null,"sessionId":"s","cwd":"/a","message":{"role":"user","content":"hi"},"serverClassifierContext":{"x":1}}),
            json!({"type":"system","subtype":"stop_hook_summary","uuid":"x1","parentUuid":"u1"}),
            json!({"type":"attachment","uuid":"x2","parentUuid":"x1","attachment":{"type":"credential_org","org":"secret-org"}}),
            json!({"type":"assistant","uuid":"a1","parentUuid":"x2","message":{"id":"m","role":"assistant","content":[{"type":"text","text":"yo"}],"container":{"c":1}},"requestRef":"r"}),
            json!({"type":"api-request","params":{"messages":[]}}),
            json!({"type":"permission-mode","permissionMode":"acceptEdits"}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let c = clean_claude(input.as_bytes(), &mut Redactor::new(true));
        assert!(!c.jsonl.contains("acct"));
        assert!(!c.jsonl.contains("secret-org"));
        assert!(!c.jsonl.contains("serverClassifierContext"));
        assert!(!c.jsonl.contains("container"));
        assert!(!c.jsonl.contains("requestRef"));
        let lines: Vec<Value> = c
            .jsonl
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["parentUuid"], "u1");
        assert_eq!(c.permission_mode.as_deref(), Some("acceptEdits"));
    }

    #[test]
    fn path_map_whole_components() {
        let mut m = PathMap::default();
        m.add("/Users/alice/proj", "/home/bob/proj@x1");
        m.add("/Users/alice", "/home/bob");
        assert_eq!(
            m.apply_str(
                "cd /Users/alice/proj/src && cat /Users/alice/.zshrc /Users/alice/project2"
            )
            .unwrap(),
            "cd /home/bob/proj@x1/src && cat /home/bob/.zshrc /home/bob/project2"
        );
        assert_eq!(
            m.apply_str("/Users/alicex/y").as_deref(),
            Some("/Users/alicex/y")
        );
        assert!(m.apply_str("nothing here").is_none());
    }

    #[test]
    fn project_dir_names() {
        assert_eq!(claude_project_dir("/Users/a.b/work2"), "-Users-a-b-work2");
    }
}
