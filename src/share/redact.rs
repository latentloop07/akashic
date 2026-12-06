//! Secret scrubbing before a session leaves the machine.
//!
//! Two layers:
//! 1. Known token shapes (cloud keys, API tokens, private keys, JWTs, credentials in URLs,
//!    `password=...` style assignments).
//! 2. Literal values the sharer's machine knows are secret: values of environment variables
//!    whose names look secret, plus the sharer's own email addresses.
//!
//! This is a safety rail, not a guarantee; `akashic share` shows the counts before uploading.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

struct Rule {
    kind: &'static str,
    re: Regex,
    /// Capture group holding the secret (0 = the whole match).
    group: usize,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let r = |kind, pat: &str, group| Rule {
        kind,
        re: Regex::new(pat).expect("valid redaction regex"),
        group,
    };
    vec![
        r(
            "private_key",
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            0,
        ),
        r("anthropic_key", r"sk-ant-[A-Za-z0-9_\-]{20,}", 0),
        r(
            "openai_key",
            r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_\-]{32,}",
            0,
        ),
        r(
            "github_token",
            r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{50,})",
            0,
        ),
        r("aws_access_key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", 0),
        r("google_api_key", r"\bAIza[0-9A-Za-z_\-]{35}\b", 0),
        r("slack_token", r"\bxox[abposr]-[A-Za-z0-9\-]{10,}", 0),
        r("stripe_key", r"\b(?:sk|rk)_live_[0-9A-Za-z]{20,}", 0),
        r("npm_token", r"\bnpm_[A-Za-z0-9]{36}\b", 0),
        r(
            "jwt",
            r"\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
            0,
        ),
        // The password may itself contain `@`: take everything up to the last `@` of the authority.
        r(
            "url_password",
            r"[a-zA-Z][a-zA-Z0-9+.\-]*://[^/\s:@]+:([^/\s]{3,})@[^/\s@]+",
            1,
        ),
        r(
            "bearer_token",
            r"(?i)\bbearer\s+([A-Za-z0-9._~+/=\-]{16,})",
            1,
        ),
        r(
            "aws_secret_key",
            r#"(?i)aws_?secret_?access_?key["']?\s*[:=]\s*["']?([A-Za-z0-9/+=]{40})"#,
            1,
        ),
        r(
            "assigned_secret",
            r#"(?i)(?:\b|[a-z0-9]_)(?:password|passwd|pwd|secret|client_secret|api[_\-]?key|access[_\-]?key|auth[_\-]?token|secret[_\-]?key|private[_\-]?key|token)\b["']?\s*[:=]\s*["']?([^\s"'`\\,;]{8,})"#,
            1,
        ),
    ]
});

/// Words that look like assignment values but are not secrets.
fn benign(value: &str) -> bool {
    let v = value.to_ascii_lowercase();
    v.starts_with("${")
        || v.starts_with("$(")
        || v.starts_with("process.env")
        || v.starts_with("os.environ")
        || v.starts_with("env.")
        || v.starts_with("<")
        || v.contains("redacted")
        || v.chars().all(|c| c == '*' || c == 'x' || c == '.')
        || matches!(
            v.as_str(),
            "required" | "optional" | "undefined" | "password" | "string" | "none" | "null"
        )
}

#[derive(Debug, Default, Clone)]
pub struct Redactor {
    literals: Vec<(String, &'static str)>,
    pub counts: BTreeMap<String, usize>,
    pub enabled: bool,
}

impl Redactor {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Default::default()
        }
    }

    /// Learn secrets from this machine: secret-looking env vars and the given emails.
    pub fn with_local_secrets(mut self, emails: &[String]) -> Self {
        for (name, value) in std::env::vars() {
            let upper = name.to_ascii_uppercase();
            let secretish = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
                .iter()
                .any(|w| upper.contains(w));
            if secretish && value.len() >= 12 && !value.contains(char::is_whitespace) {
                self.literals.push((value, "env_secret"));
            }
        }
        for email in emails {
            if email.contains('@') && email.len() >= 6 {
                self.literals.push((email.clone(), "email"));
            }
        }
        // Longest first so a longer secret is not partially replaced by a shorter one.
        self.literals
            .sort_by_key(|(v, _)| std::cmp::Reverse(v.len()));
        self.literals.dedup_by(|a, b| a.0 == b.0);
        self
    }

    pub fn add_literal(&mut self, value: &str, kind: &'static str) {
        if value.len() >= 6 {
            self.literals.push((value.to_string(), kind));
            self.literals
                .sort_by_key(|(v, _)| std::cmp::Reverse(v.len()));
        }
    }

    /// Scrub one string; returns the new text if anything changed.
    pub fn scrub(&mut self, text: &str) -> Option<String> {
        self.scrub_with(text, true)
    }

    /// Scrub source code: only precisely shaped secrets, so real code is not mangled by the
    /// broad `name = value` rule.
    pub fn scrub_code(&mut self, text: &str) -> Option<String> {
        self.scrub_with(text, false)
    }

    fn scrub_with(&mut self, text: &str, generic: bool) -> Option<String> {
        if !self.enabled || text.len() < 6 {
            return None;
        }
        let mut out: Option<String> = None;
        for (value, kind) in &self.literals {
            let cur = out.as_deref().unwrap_or(text);
            if cur.contains(value.as_str()) {
                let n = cur.matches(value.as_str()).count();
                *self.counts.entry((*kind).to_string()).or_default() += n;
                out = Some(cur.replace(value.as_str(), &format!("[REDACTED:{kind}]")));
            }
        }
        for rule in RULES.iter() {
            if !generic && rule.group != 0 && rule.kind == "assigned_secret" {
                continue;
            }
            let cur = out.as_deref().unwrap_or(text);
            if !rule.re.is_match(cur) {
                continue;
            }
            let mut changed = false;
            let mut result = String::with_capacity(cur.len());
            let mut last = 0;
            for caps in rule.re.captures_iter(cur) {
                let Some(m) = caps.get(rule.group) else {
                    continue;
                };
                if rule.group != 0 && benign(m.as_str()) {
                    continue;
                }
                result.push_str(&cur[last..m.start()]);
                result.push_str(&format!("[REDACTED:{}]", rule.kind));
                last = m.end();
                changed = true;
                *self.counts.entry(rule.kind.to_string()).or_default() += 1;
            }
            if changed {
                result.push_str(&cur[last..]);
                out = Some(result);
            }
        }
        out
    }

    /// Scrub every string inside a JSON value (keys are left alone).
    pub fn scrub_json(&mut self, value: &mut Value) {
        if !self.enabled {
            return;
        }
        walk_strings(value, &mut |s| {
            if let Some(new) = self.scrub(s) {
                *s = new;
            }
        });
    }

    /// Scrub only the added lines of a unified diff, so the patch still applies.
    pub fn scrub_patch(&mut self, patch: &str) -> String {
        if !self.enabled {
            return patch.to_string();
        }
        // Config files get the full rules (`password: ...` there is a real secret); source code
        // only the precise token shapes, so ordinary assignments are not mangled.
        let mut config = false;
        patch
            .split_inclusive('\n')
            .map(|line| {
                if let Some(path) = line.strip_prefix("+++ ") {
                    config = is_config_file(path.trim());
                    return line.to_string();
                }
                if line.starts_with('+') {
                    let cleaned = if config {
                        self.scrub(line)
                    } else {
                        self.scrub_code(line)
                    };
                    cleaned.unwrap_or_else(|| line.to_string())
                } else {
                    line.to_string()
                }
            })
            .collect()
    }

    pub fn total(&self) -> usize {
        self.counts.values().sum()
    }
}

/// Files where `key: value` lines are configuration (and so may hold real secrets).
pub fn is_config_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    matches!(
        ext,
        "yml" | "yaml" | "json" | "toml" | "ini" | "cfg" | "conf" | "properties" | "env" | "tfvars"
    ) || name.starts_with(".env")
        || name.contains("secret")
}

/// Apply `f` to every string value in a JSON tree.
pub fn walk_strings(value: &mut Value, f: &mut dyn FnMut(&mut String)) {
    match value {
        Value::String(s) => f(s),
        Value::Array(items) => items.iter_mut().for_each(|v| walk_strings(v, f)),
        Value::Object(map) => map.values_mut().for_each(|v| walk_strings(v, f)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_known_shapes() {
        let mut r = Redactor::new(true);
        let text = "key sk-ant-api03-abcdefghijklmnopqrstuvwxyz012345 and ghp_abcdefghijklmnopqrstuvwxyz0123456789 \
                    AKIAABCDEFGHIJKLMNOP password=hunter2hunter2 https://bob:s3cretpw@example.com/x";
        let out = r.scrub(text).unwrap();
        assert!(!out.contains("sk-ant-api03"), "{out}");
        assert!(!out.contains("ghp_"), "{out}");
        assert!(!out.contains("AKIAABCDEFGHIJKLMNOP"), "{out}");
        assert!(!out.contains("hunter2hunter2"), "{out}");
        assert!(!out.contains("s3cretpw"), "{out}");
        assert!(
            out.contains("https://bob:[REDACTED:url_password]@example.com"),
            "{out}"
        );
        assert_eq!(r.total(), 5);
    }

    #[test]
    fn scrubs_review_findings() {
        let mut r = Redactor::new(true);
        for (input, gone) in [
            (
                "Authorization: Bearer abcdefghijklmnop.qrstuvwxyz",
                "abcdefghijklmnop",
            ),
            (
                "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                "wJalrXUtnFEMI",
            ),
            ("postgres://u:p@ss@db.example.com/x", "p@ss"),
        ] {
            let out = r.scrub(input).unwrap_or_else(|| input.to_string());
            assert!(!out.contains(gone), "{input} -> {out}");
        }
        let patch = "+++ b/config/secrets.yml\n+db_password: hunter2hunter2\n+++ b/src/a.rs\n+let password = get_pw();\n";
        let out = r.scrub_patch(patch);
        assert!(!out.contains("hunter2hunter2"), "{out}");
        assert!(out.contains("let password = get_pw();"), "{out}");
    }

    #[test]
    fn leaves_benign_text() {
        let mut r = Redactor::new(true);
        assert!(
            r.scrub("password: ${DB_PASSWORD} and token=process.env.TOKEN")
                .is_none()
        );
        assert!(r.scrub("just some ordinary prose about tokens").is_none());
    }

    #[test]
    fn literals_and_patch() {
        let mut r = Redactor::new(true).with_local_secrets(&["me@corp.example".into()]);
        assert_eq!(
            r.scrub("mail me@corp.example").unwrap(),
            "mail [REDACTED:email]"
        );
        let patch = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old=1\n+api_key=abcd1234efgh\n";
        let out = r.scrub_patch(patch);
        // Code keeps ordinary assignments; only real token shapes are scrubbed there.
        assert!(out.contains("+api_key=abcd1234efgh"));
        assert!(out.contains("-old=1"));
        let out = r.scrub_patch("+++ b/x\n+key = \"ghp_abcdefghijklmnopqrstuvwxyz0123456789\"\n");
        assert!(out.contains("[REDACTED:github_token]"), "{out}");
        assert!(r.scrub_code("token = getToken()").is_none());
    }

    #[test]
    fn json_strings_stay_valid() {
        let mut r = Redactor::new(true);
        let mut v: Value = serde_json::from_str(
            r#"{"a":"secret=\"abcdefghij\" done","b":["sk-ant-xxxxxxxxxxxxxxxxxxxxxxxx"]}"#,
        )
        .unwrap();
        r.scrub_json(&mut v);
        let s = serde_json::to_string(&v).unwrap();
        assert!(!s.contains("abcdefghij"), "{s}");
        assert!(!s.contains("sk-ant-x"), "{s}");
        serde_json::from_str::<Value>(&s).unwrap();
    }
}
