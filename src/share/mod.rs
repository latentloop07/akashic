//! Share a session and open it anywhere: same or different machine, same or different harness.
//!
//! `share` packs one archived session (from the vault, so it works even after the agent deleted
//! its own copy) with the repository state and permission context, scrubs secrets, encrypts it,
//! and stores it behind a code. `open` decrypts it and writes a native session for the harness the
//! opener picks, with paths rewritten for their machine and the code checked out beside their repo.

pub mod bundle;
pub mod code;
pub mod convert;
pub mod crypto;
pub mod ir;
pub mod native;
pub mod redact;
pub mod transport;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::Config;
use crate::store::{SessionRow, Store};
use crate::vault::Vault;
use bundle::{Bundle, FORMAT, Manifest, Origin, Permissions};
use convert::ReasoningMode;
use native::PathMap;
use redact::Redactor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Target {
    Claude,
    Codex,
    /// Read the conversation in the terminal without starting an agent.
    View,
}

impl Target {
    pub fn as_str(self) -> &'static str {
        match self {
            Target::Claude => "claude",
            Target::Codex => "codex",
            Target::View => "view",
        }
    }
}

pub struct ShareOptions {
    pub include_code: bool,
    pub redact: bool,
    /// Extra literal values to scrub (e.g. the sharer's emails).
    pub scrub_literals: Vec<String>,
}

pub struct Built {
    pub bundle: Bundle,
    pub warnings: Vec<String>,
}

fn home_string() -> Option<String> {
    dirs::home_dir().map(|h| h.to_string_lossy().to_string())
}

/// The sharer's email addresses that should not leave the machine.
pub fn local_emails() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(o) = std::process::Command::new("git")
        .args(["config", "--global", "user.email"])
        .output()
    {
        let e = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !e.is_empty() {
            out.push(e);
        }
    }
    out
}

/// A Codex thread whose earlier prompt was edited lives in a new rollout that holds only what
/// came after the edit; its `session_meta.history_base` names the file (and the ordinal) the rest
/// comes from. Put that prefix back so the share is the whole conversation as Codex shows it.
fn codex_with_base(
    store: &Store,
    vault: &Vault,
    mut text: Vec<u8>,
    warnings: &mut Vec<String>,
) -> Result<Vec<u8>> {
    for _ in 0..32 {
        let first = text.split(|&b| b == b'\n').next().unwrap_or_default();
        let Ok(meta) = serde_json::from_slice::<Value>(first) else {
            break;
        };
        let base = &meta["payload"]["history_base"];
        let (Some(rollout), Some(end)) = (
            base["thread_id"].as_str(),
            base["end_ordinal_exclusive"].as_u64(),
        ) else {
            break;
        };
        let key = store.all_raw_files()?.into_iter().find(|f| {
            f.logical_key.starts_with("codex/rollouts/")
                && f.logical_key
                    .trim_end_matches(".jsonl")
                    .strip_suffix(rollout)
                    .is_some_and(|rest| rest.ends_with('-') || rest.ends_with('_'))
        });
        let Some(key) = key else {
            warnings.push(
                "the start of this Codex thread is no longer on this computer; \
                 the share begins at its last edited prompt"
                    .into(),
            );
            break;
        };
        let prior = vault.read_all(&key.logical_key)?;
        let mut joined = Vec::with_capacity(prior.len() + text.len());
        for line in prior.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let ordinal = serde_json::from_slice::<Value>(line)
                .ok()
                .and_then(|v| v["ordinal"].as_u64());
            if ordinal.is_some_and(|o| o < end) {
                joined.extend_from_slice(line);
                joined.push(b'\n');
            }
        }
        joined.extend_from_slice(&text);
        text = joined;
    }
    // The history is inline now; a reference to a file the opener doesn't have would break it.
    let mut out = Vec::with_capacity(text.len());
    for line in text.split_inclusive(|&b| b == b'\n') {
        match serde_json::from_slice::<Value>(line) {
            Ok(mut v)
                if v["type"] == "session_meta" && v["payload"].get("history_base").is_some() =>
            {
                if let Some(p) = v["payload"].as_object_mut() {
                    p.remove("history_base");
                }
                out.extend_from_slice(v.to_string().as_bytes());
                out.push(b'\n');
            }
            _ => out.extend_from_slice(line),
        }
    }
    Ok(out)
}

/// Pack an archived session into a bundle.
pub fn build(cfg: &Config, store: &Store, row: &SessionRow, opts: &ShareOptions) -> Result<Built> {
    let vault = Vault::open(cfg.vault_dir())?;
    let mut redactor = Redactor::new(opts.redact);
    if opts.redact {
        redactor = redactor.with_local_secrets(&opts.scrub_literals);
    }
    let s = &row.session;
    if s.parent_id.is_some() {
        bail!(
            "{} is a subagent transcript; share its parent session instead",
            s.id
        );
    }
    let mut files = BTreeMap::new();
    let mut warnings = Vec::new();
    let mut perms = Permissions::default();

    let mut main = vault
        .read_all(&row.raw_key)
        .with_context(|| format!("reading {} from the vault", row.raw_key))?;
    if s.source == "codex" {
        main = codex_with_base(store, &vault, main, &mut warnings)?;
    }
    match s.source.as_str() {
        "claude" => {
            let cleaned = native::clean_claude(&main, &mut redactor);
            perms.claude_mode = cleaned.permission_mode.clone();
            files.insert(
                "session/transcript.jsonl".to_string(),
                cleaned.jsonl.into_bytes(),
            );
            // Subagent transcripts and persisted tool outputs live beside the transcript.
            let dir_prefix = format!("{}/", row.raw_key.trim_end_matches(".jsonl"));
            for raw in store.all_raw_files()? {
                let Some(rel) = raw.logical_key.strip_prefix(&dir_prefix) else {
                    continue;
                };
                bundle::check_path(rel)?;
                let data = vault.read_all(&raw.logical_key)?;
                let data = if rel.ends_with(".jsonl") {
                    native::clean_claude(&data, &mut redactor)
                        .jsonl
                        .into_bytes()
                } else {
                    match std::str::from_utf8(&data) {
                        Ok(t) => redactor.scrub(t).map(String::into_bytes).unwrap_or(data),
                        Err(_) => data,
                    }
                };
                files.insert(format!("session/{rel}"), data);
            }
        }
        "codex" => {
            let (clean, approval, sandbox) = native::clean_codex(&main, &mut redactor);
            perms.codex_approval = approval;
            perms.codex_sandbox = sandbox;
            files.insert("session/rollout.jsonl".to_string(), clean.into_bytes());
        }
        other => bail!("sharing {other} sessions is not supported yet"),
    }

    // Project permission rules the session ran under.
    if let Some(cwd) = s.cwd.as_deref() {
        let local = Path::new(cwd).join(".claude/settings.local.json");
        if let Ok(text) = std::fs::read_to_string(&local)
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            let list = |k: &str| -> Vec<String> {
                v.pointer(&format!("/permissions/{k}"))
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            perms.allow = list("allow");
            perms.deny = list("deny");
        }
    }

    let mut git = None;
    if opts.include_code
        && let Some(cwd) = s.cwd.as_deref()
    {
        match code::capture(Path::new(cwd), &mut redactor) {
            Ok(Some(c)) => {
                warnings.extend(c.warnings);
                files.extend(c.files);
                git = Some(c.state);
            }
            Ok(None) => warnings.push(format!("{cwd} is not a git repository; no code included")),
            Err(e) => warnings.push(format!("could not capture the code: {e}")),
        }
    }

    // Untitled sessions are named after their first request.
    let title = s.title.clone().or_else(|| {
        let main = files
            .get("session/transcript.jsonl")
            .or_else(|| files.get("session/rollout.jsonl"))?;
        let text = String::from_utf8_lossy(main);
        let conv = if s.source == "claude" {
            ir::from_claude(&text)
        } else {
            ir::from_codex(&text)
        };
        conv.items.iter().find_map(|i| match i {
            ir::Item::User { text, .. } => {
                let first = text.lines().find(|l| !l.trim().is_empty())?.trim();
                let mut t: String = first.chars().take(72).collect();
                if first.chars().count() > 72 {
                    t.push('…');
                }
                Some(t)
            }
            _ => None,
        })
    });
    // Saved permission rules can hold exact commands, tokens included.
    for rule in perms.allow.iter_mut().chain(perms.deny.iter_mut()) {
        if let Some(clean) = redactor.scrub(rule) {
            *rule = clean;
        }
    }
    let title = title.map(|t| redactor.scrub(&t).unwrap_or(t));
    let manifest = Manifest {
        format: FORMAT,
        created_at: crate::util::utc_now(),
        akashic_version: env!("CARGO_PKG_VERSION").to_string(),
        source: s.source.clone(),
        native_id: s.native_id.clone(),
        title,
        model: s.model.clone(),
        tool_version: s.tool_version.clone(),
        started_at: s.started_at.clone(),
        updated_at: s.updated_at.clone(),
        message_count: row.message_count,
        origin: Origin {
            cwd: s.cwd.clone(),
            home: home_string(),
            claude_home: Some(cfg.claude_home.to_string_lossy().to_string()),
            codex_home: Some(cfg.codex_home.to_string_lossy().to_string()),
            project_name: s
                .cwd
                .as_deref()
                .and_then(|c| Path::new(c).file_name())
                .map(|n| n.to_string_lossy().to_string()),
        },
        git,
        permissions: perms,
        redactions: redactor.counts.clone(),
    };
    Ok(Built {
        bundle: Bundle { manifest, files },
        warnings,
    })
}

pub struct OpenOptions {
    pub target: Target,
    /// Where to put the code / run the session. Default: the current directory's matching repo,
    /// else a new clone under the current directory.
    pub dir: Option<PathBuf>,
    pub restore_code: bool,
    pub reasoning: ReasoningMode,
    pub apply_permissions: bool,
    /// Largest tool output kept inline in the new transcript.
    pub max_inline: usize,
}

#[derive(Debug)]
pub struct Opened {
    pub target: Target,
    pub session_id: String,
    pub cwd: PathBuf,
    pub file: PathBuf,
    /// Command that resumes the session.
    pub launch: Vec<String>,
    pub notes: Vec<String>,
}

fn short_tag() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..6].to_string()
}

/// Decide where the session will run, restoring code if the share carries it.
fn place(
    bundle: &Bundle,
    opts: &OpenOptions,
    tag: &str,
    notes: &mut Vec<String>,
) -> Result<(PathBuf, PathMap)> {
    let m = &bundle.manifest;
    let mut map = PathMap::default();
    let origin_cwd = m.origin.cwd.clone();
    let here = std::env::current_dir()?;
    let cwd = match (&m.git, opts.restore_code) {
        (Some(git), true) => {
            let origin_root = origin_cwd.as_deref().map(|c| {
                let c = c.trim_end_matches('/');
                if git.subdir.is_empty() {
                    c.to_string()
                } else {
                    c.strip_suffix(&format!("/{}", git.subdir))
                        .unwrap_or(c)
                        .to_string()
                }
            });
            let default_dir = here.join(safe_dir_name(m.origin.project_name.as_deref()));
            // A matching clone in --dir, the current directory, or ./<project> (opened before).
            let mut candidates = vec![opts.dir.clone().unwrap_or_else(|| here.clone())];
            if opts.dir.is_none() {
                candidates.push(default_dir.clone());
            }
            let local = git.remote.as_deref().and_then(|r| {
                candidates
                    .iter()
                    .filter(|c| c.is_dir())
                    .find_map(|c| code::find_local_repo(c, r))
            });
            let target_dir = opts.dir.clone().unwrap_or_else(|| default_dir.clone());
            let placement = match (local, &git.remote) {
                (Some(repo), _) => code::Placement::Repo(repo),
                (None, Some(_)) => code::Placement::CloneInto(target_dir),
                (None, None) if git.has_commits_bundle => code::Placement::Plain(target_dir),
                (None, None) => bail!(
                    "the shared repository has no remote and its history was not included; \
                     open with --no-code to read the conversation only"
                ),
            };
            let restored = code::restore(git, &bundle.files, &placement, tag)?;
            notes.extend(restored.notes);
            if let Some(root) = origin_root {
                let new_root = if git.subdir.is_empty() {
                    restored.cwd.clone()
                } else {
                    restored
                        .cwd
                        .ancestors()
                        .nth(Path::new(&git.subdir).components().count())
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| restored.cwd.clone())
                };
                map.add(&root, &new_root.to_string_lossy());
            }
            restored.cwd
        }
        _ => {
            let cwd = match (&opts.dir, &origin_cwd) {
                (Some(d), _) => d.clone(),
                (None, Some(o)) if Path::new(o).is_dir() => PathBuf::from(o),
                _ => here.clone(),
            };
            std::fs::create_dir_all(&cwd)?;
            if m.git.is_some() && !opts.restore_code {
                notes.push("code was not restored (--no-code); running in this directory".into());
            }
            cwd
        }
    };
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    if let Some(o) = &origin_cwd {
        map.add(o, &cwd.to_string_lossy());
    }
    Ok((cwd, map))
}

/// A single, ordinary folder name from untrusted share data.
fn safe_dir_name(name: Option<&str>) -> String {
    let n = name.unwrap_or("").trim();
    let ok = !n.is_empty()
        && n.len() <= 100
        && !n.starts_with('.')
        && !n.starts_with('-')
        && n.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ' | '@' | '+'));
    if ok {
        n.to_string()
    } else {
        "shared-project".to_string()
    }
}

/// `thread/read` one thread through `codex app-server`, so Codex records it in its index.
fn index_codex_thread(codex_home: &Path, thread_id: &str) {
    use std::io::{BufRead, Write};
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new("codex")
        .arg("app-server")
        .env("CODEX_HOME", codex_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"clientInfo": {"name": "akashic", "version": env!("CARGO_PKG_VERSION")}}}),
        json!({"jsonrpc": "2.0", "method": "initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "thread/read",
               "params": {"threadId": thread_id}}),
    ];
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if serde_json::from_str::<Value>(&line).is_ok_and(|v| v["id"] == 2) {
                let _ = tx.send(());
                break;
            }
        }
    });
    let sent = requests.iter().all(|r| writeln!(stdin, "{r}").is_ok());
    if sent {
        let _ = rx.recv_timeout(std::time::Duration::from_secs(15));
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
}

/// Codex edits earlier prompts (`thread/revert`) only in paginated threads, a format with record
/// ordinals and a SQLite projection that Codex builds itself. A rollout akashic writes is in the
/// older legacy format, so ask Codex to migrate it the way it migrates its own old sessions.
/// Older Codex versions have no migration (and no revert); then nothing changes.
pub fn paginate_codex(codex_home: &Path, thread_id: &str, file: &Path) {
    let first = std::fs::File::open(file).ok().and_then(|f| {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(f), &mut line).ok()?;
        Some(line)
    });
    if first.is_some_and(|l| l.contains("\"history_mode\":\"paginated\"")) {
        return;
    }
    // Migration needs the thread in Codex's SQLite index, which Codex fills the first time it
    // reads a thread. Reading it once through the app server does that.
    index_codex_thread(codex_home, thread_id);
    let _ = std::process::Command::new("codex")
        .args(["migrate-rollouts", "--apply", "--thread", thread_id])
        .env("CODEX_HOME", codex_home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

fn installed_version(cmd: &str) -> Option<String> {
    let out = std::process::Command::new(cmd)
        .arg("--version")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace()
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(str::to_string)
}

fn handoff_note(
    m: &Manifest,
    target: Target,
    cwd: &Path,
    spill: &Path,
    notes: &[String],
) -> String {
    let src = if m.source == "claude" {
        "Claude Code"
    } else {
        "Codex"
    };
    let mut s = format!(
        "[akashic] This conversation was opened from a shared {src} session{}{}. You are continuing it.",
        m.title
            .as_deref()
            .map(|t| format!(" (\"{t}\")"))
            .unwrap_or_default(),
        m.updated_at
            .as_deref()
            .map(|t| format!(", last active {t}"))
            .unwrap_or_default(),
    );
    s.push_str(&format!(
        "\nThe working directory is now {}.",
        cwd.display()
    ));
    if m.source != target.as_str() {
        s.push_str(&format!(
            "\nEarlier turns were made in {src} and translated to your tools; reasoning from that \
             agent appears as marked text. Long tool outputs were saved under {} — read those files \
             when you need the full output.",
            spill.display()
        ));
    }
    if let Some(g) = &m.git {
        s.push_str(&format!(
            "\nThe code is checked out at commit {}{}.",
            &g.head[..12.min(g.head.len())],
            if g.has_patch || !g.untracked.is_empty() {
                " with the sharer's uncommitted changes applied"
            } else {
                ""
            }
        ));
    }
    if notes.iter().any(|n| n.contains("could not apply")) {
        s.push_str("\nNote: some uncommitted changes could not be applied; verify the code before editing.");
    }
    s.push_str("\nFile state may differ from what the conversation shows; re-read files before editing them.");
    s
}

/// Write the session for the chosen harness.
pub fn open(cfg: &Config, bundle: &Bundle, opts: &OpenOptions) -> Result<Opened> {
    let m = &bundle.manifest;
    if opts.target == Target::View {
        bail!("view is handled by render()");
    }
    let tag = short_tag();
    let mut notes = Vec::new();
    let (cwd, mut map) = place(bundle, opts, &tag, &mut notes)?;
    let cwd_s = cwd.to_string_lossy().to_string();

    let session_id = match opts.target {
        Target::Claude => uuid::Uuid::new_v4().to_string(),
        _ => uuid::Uuid::now_v7().to_string(),
    };
    let spill = cfg.home.join("opened").join(&session_id).join("outputs");

    // Claude's per-session directory (subagents, persisted outputs) moves with the session.
    let claude_proj = cfg
        .claude_home
        .join("projects")
        .join(native::claude_project_dir(&cwd_s));
    if m.source == "claude"
        && let (Some(ch), Some(ocwd)) = (&m.origin.claude_home, &m.origin.cwd)
    {
        let old = format!(
            "{}/projects/{}/{}",
            ch.trim_end_matches('/'),
            native::claude_project_dir(ocwd),
            m.native_id
        );
        let new = if opts.target == Target::Claude {
            claude_proj.join(&session_id)
        } else {
            cfg.home.join("opened").join(&session_id).join("files")
        };
        map.add(&old, &new.to_string_lossy());
    }
    if let (Some(oh), Some(nh)) = (&m.origin.home, home_string()) {
        map.add(oh, &nh);
    }

    let main_name = if m.source == "claude" {
        "transcript.jsonl"
    } else {
        "rollout.jsonl"
    };
    let main = bundle
        .file(&format!("session/{main_name}"))
        .context("the share has no transcript")?;
    let main = String::from_utf8_lossy(main).to_string();
    let git_branch = m.git.as_ref().and_then(|_| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(["symbolic-ref", "--short", "-q", "HEAD"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|b| !b.is_empty())
    });
    let note = handoff_note(m, opts.target, &cwd, &spill, &notes);

    let file = match (m.source.as_str(), opts.target) {
        ("claude", Target::Claude) => {
            std::fs::create_dir_all(&claude_proj)?;
            let fix = |v: &mut Value| {
                if v.get("sessionId").is_some() {
                    v["sessionId"] = json!(session_id);
                }
                if v.get("cwd").is_some() {
                    v["cwd"] = json!(cwd_s);
                }
                if let Some(b) = &git_branch
                    && v.get("gitBranch").is_some()
                {
                    v["gitBranch"] = json!(b);
                }
            };
            let mut text = map.apply_jsonl(&main, fix);
            // Tell the model where it is now.
            // Attach the note to the active branch's leaf, not just the last line in the file.
            let entries: Vec<Value> = text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .collect();
            let last = ir::active_chain(&entries)
                .last()
                .and_then(|v| v["uuid"].as_str().map(str::to_string));
            text.push_str(
                &json!({
                    "parentUuid": last, "isSidechain": false, "userType": "external",
                    "cwd": cwd_s, "sessionId": session_id,
                    "version": m.tool_version.clone().unwrap_or_default(),
                    "type": "user", "isMeta": true, "uuid": uuid::Uuid::new_v4().to_string(),
                    "timestamp": crate::util::utc_now_millis(),
                    "message": { "role": "user", "content": note },
                })
                .to_string(),
            );
            text.push('\n');
            let path = claude_proj.join(format!("{session_id}.jsonl"));
            write_new(&path, text.as_bytes())?;
            // Subagents and persisted tool outputs.
            let side = claude_proj.join(&session_id);
            for (rel, data) in bundle.session_files() {
                if rel == "transcript.jsonl" {
                    continue;
                }
                bundle::check_path(rel)?;
                let dest = side.join(rel);
                std::fs::create_dir_all(dest.parent().unwrap_or(&side))?;
                let data = if rel.ends_with(".jsonl") {
                    map.apply_jsonl(&String::from_utf8_lossy(data), |v| {
                        if v.get("sessionId").is_some() {
                            v["sessionId"] = json!(session_id);
                        }
                    })
                    .into_bytes()
                } else {
                    data.clone()
                };
                write_new(&dest, &data)?;
            }
            path
        }
        ("codex", Target::Codex) => {
            let (text, start) =
                native::codex_import(&main, &m.native_id, &session_id, &cwd_s, &map, &note);
            let stamp = start
                .as_deref()
                .and_then(crate::util::stamp19)
                .unwrap_or_else(|| crate::util::utc_now()[..19].to_string())
                .replace(':', "-");
            let name = format!("rollout-{stamp}-{session_id}.jsonl");
            let path = convert::codex_day_dir(&cfg.codex_home, &name).join(name);
            write_new(&path, text.as_bytes())?;
            path
        }
        (source, target) => {
            // Cross-harness: translate through the IR.
            let rewritten = map.apply_jsonl(&main, |_| {});
            let conv = if source == "claude" {
                ir::from_claude(&rewritten)
            } else {
                ir::from_codex(&rewritten)
            };
            if source == "claude" {
                // Persisted outputs referenced by path must exist where the paths now point.
                let files_dir = cfg.home.join("opened").join(&session_id).join("files");
                for (rel, data) in bundle.session_files() {
                    bundle::check_path(rel)?;
                    if rel.starts_with("tool-results/") || rel.starts_with("subagents/") {
                        let dest = files_dir.join(rel);
                        std::fs::create_dir_all(dest.parent().unwrap_or(&files_dir))?;
                        std::fs::write(&dest, data)?;
                    }
                }
            }
            let copts = convert::Options {
                session_id: session_id.clone(),
                cwd: cwd_s.clone(),
                model: conv.model.clone().or(m.model.clone()),
                git_branch: git_branch.clone(),
                reasoning: opts.reasoning,
                spill_dir: spill.clone(),
                max_inline: opts.max_inline,
                handoff_note: note.clone(),
            };
            match target {
                Target::Claude => {
                    let version = installed_version("claude")
                        .or(m.tool_version.clone())
                        .unwrap_or_else(|| "2.1.0".into());
                    let text = convert::to_claude(&conv, &copts, &version)?;
                    std::fs::create_dir_all(&claude_proj)?;
                    let path = claude_proj.join(format!("{session_id}.jsonl"));
                    write_new(&path, text.as_bytes())?;
                    path
                }
                Target::Codex => {
                    let (name, text) = convert::to_codex(&conv, &copts)?;
                    let path = convert::codex_day_dir(&cfg.codex_home, &name).join(name);
                    write_new(&path, text.as_bytes())?;
                    path
                }
                Target::View => unreachable!(),
            }
        }
    };

    let mut launch = match opts.target {
        Target::Claude => vec!["claude".to_string(), "--resume".into(), session_id.clone()],
        _ => vec!["codex".to_string(), "resume".into(), session_id.clone()],
    };
    if opts.apply_permissions {
        notes.extend(apply_permissions(
            &m.permissions,
            opts.target,
            &cwd,
            &mut launch,
        )?);
    }
    // Not applying the sharer's rules is the default; the share card already says so.
    Ok(Opened {
        target: opts.target,
        session_id,
        cwd,
        file,
        launch,
        notes,
    })
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    if path.exists() {
        bail!("refusing to overwrite {}", path.display());
    }
    std::fs::write(path, data).with_context(|| format!("writing {}", path.display()))
}

/// Claude `Bash(npm test:*)` / `Bash(git status)` -> command prefix tokens.
pub fn bash_rule_prefix(rule: &str) -> Option<Vec<String>> {
    let inner = rule.strip_prefix("Bash(")?.strip_suffix(')')?;
    let inner = inner
        .trim_end_matches(":*")
        .trim_end_matches(" *")
        .trim_end_matches('*');
    let tokens: Vec<String> = inner.split_whitespace().map(str::to_string).collect();
    (!tokens.is_empty() && tokens.iter().all(|t| !t.contains(['*', '"', '\\']))).then_some(tokens)
}

/// Mode names that are safe to carry over. Bypass modes are never applied automatically.
fn safe_claude_mode(m: &str) -> bool {
    matches!(m, "default" | "acceptEdits" | "plan")
}

fn apply_permissions(
    p: &Permissions,
    target: Target,
    cwd: &Path,
    launch: &mut Vec<String>,
) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    match target {
        Target::Claude => {
            if !p.allow.is_empty() || !p.deny.is_empty() {
                let path = cwd.join(".claude/settings.local.json");
                let mut v: Value = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_else(|| json!({}));
                for (key, rules) in [("allow", &p.allow), ("deny", &p.deny)] {
                    let list = v
                        .as_object_mut()
                        .context("settings.local.json is not an object")?
                        .entry("permissions")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                        .context("permissions is not an object")?
                        .entry(key)
                        .or_insert_with(|| json!([]));
                    if let Value::Array(items) = list {
                        for r in rules {
                            if !items.iter().any(|i| i == r) {
                                items.push(json!(r));
                            }
                        }
                    }
                }
                std::fs::create_dir_all(path.parent().unwrap_or(cwd))?;
                std::fs::write(&path, serde_json::to_string_pretty(&v)? + "\n")?;
                notes.push(format!(
                    "added {} allow / {} deny rule(s) to {}",
                    p.allow.len(),
                    p.deny.len(),
                    path.display()
                ));
            }
            let mode = p
                .claude_mode
                .clone()
                .or_else(|| match p.codex_sandbox.as_deref() {
                    Some("workspace-write") => Some("acceptEdits".into()),
                    Some("read-only") => Some("plan".into()),
                    _ => None,
                });
            match mode {
                Some(m) if safe_claude_mode(&m) && m != "default" => {
                    launch.extend(["--permission-mode".into(), m.clone()]);
                    notes.push(format!("will start in permission mode {m}"));
                }
                Some(m) if !safe_claude_mode(&m) => notes.push(format!(
                    "the sharer ran in mode `{m}`; not carried over (choose it yourself if you want it)"
                )),
                _ => {}
            }
        }
        Target::Codex => {
            let mut rules = String::new();
            for (list, decision) in [(&p.allow, "allow"), (&p.deny, "forbidden")] {
                for r in list {
                    if let Some(tokens) = bash_rule_prefix(r) {
                        rules.push_str(&format!(
                            "prefix_rule(pattern={}, decision=\"{decision}\")\n",
                            serde_json::to_string(&tokens)?
                        ));
                    }
                }
            }
            if !rules.is_empty() {
                let path = cwd.join(".codex/rules/akashic.rules");
                std::fs::create_dir_all(path.parent().unwrap_or(cwd))?;
                let mut existing = std::fs::read_to_string(&path).unwrap_or_default();
                existing.push_str(&rules);
                std::fs::write(&path, existing)?;
                notes.push(format!(
                    "wrote {} command rule(s) to {} (Codex reads project rules once the project is trusted)",
                    rules.lines().count(),
                    path.display()
                ));
            }
            let sandbox = p
                .codex_sandbox
                .clone()
                .or_else(|| match p.claude_mode.as_deref() {
                    Some("acceptEdits") => Some("workspace-write".into()),
                    Some("plan") => Some("read-only".into()),
                    _ => None,
                });
            match sandbox.as_deref() {
                Some(s @ ("workspace-write" | "read-only")) => {
                    launch.extend(["--sandbox".into(), s.into()]);
                    notes.push(format!("will start with sandbox {s}"));
                }
                Some(other) => notes.push(format!(
                    "the sharer used sandbox `{other}`; not carried over (choose it yourself if you want it)"
                )),
                None => {}
            }
            if let Some(a) = p
                .codex_approval
                .as_deref()
                .filter(|a| matches!(*a, "untrusted" | "on-request" | "on-failure"))
            {
                launch.extend(["--ask-for-approval".into(), a.into()]);
            }
        }
        Target::View => {}
    }
    Ok(notes)
}

/// Print the conversation for reading.
pub fn render(bundle: &Bundle, full: bool) -> Result<String> {
    let m = &bundle.manifest;
    let name = if m.source == "claude" {
        "transcript.jsonl"
    } else {
        "rollout.jsonl"
    };
    let main = String::from_utf8_lossy(
        bundle
            .file(&format!("session/{name}"))
            .context("the share has no transcript")?,
    )
    .to_string();
    let conv = if m.source == "claude" {
        ir::from_claude(&main)
    } else {
        ir::from_codex(&main)
    };
    let clip = |t: &str, n: usize| -> String {
        if full || t.len() <= n {
            t.to_string()
        } else {
            let mut c = n;
            while !t.is_char_boundary(c) {
                c -= 1;
            }
            format!("{} … [{} more bytes]", &t[..c], t.len() - c)
        }
    };
    let mut out = String::new();
    for item in &conv.items {
        match item {
            ir::Item::User { text, .. } => {
                out.push_str(&format!("\n── you ──\n{}\n", clip(text, 4000)))
            }
            ir::Item::Note { text, .. } => {
                out.push_str(&format!("\n── note ──\n{}\n", clip(text, 2000)))
            }
            ir::Item::Compaction { text, .. } => out.push_str(&format!(
                "\n── context compacted; summary ──\n{}\n",
                clip(text, 2000)
            )),
            ir::Item::Assistant { text, .. } => {
                out.push_str(&format!("\n── agent ──\n{}\n", clip(text, 4000)))
            }
            ir::Item::Reasoning { text, .. } => {
                out.push_str(&format!("  (thinking) {}\n", clip(text, 300)))
            }
            ir::Item::Call { tool, .. } => {
                out.push_str(&format!("  ▸ {}\n", clip(&ir::describe_call(tool), 300)))
            }
            ir::Item::Output { text, is_error, .. } => out.push_str(&format!(
                "  {} {}\n",
                if *is_error { "✗" } else { "◂" },
                clip(text.trim(), 300).replace('\n', "\n    ")
            )),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bash_rules() {
        assert_eq!(
            bash_rule_prefix("Bash(npm test:*)").unwrap(),
            vec!["npm", "test"]
        );
        assert_eq!(
            bash_rule_prefix("Bash(git status)").unwrap(),
            vec!["git", "status"]
        );
        assert!(bash_rule_prefix("Edit").is_none());
        assert!(bash_rule_prefix("Bash(*)").is_none());
    }
}
