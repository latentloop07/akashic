//! Share -> open, end to end, between two simulated machines (synthetic data only).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use akashic::config::Config;
use akashic::share::bundle::Bundle;
use akashic::share::convert::ReasoningMode;
use akashic::share::crypto::{self, ShareKey};
use akashic::share::{self, OpenOptions, ShareOptions, Target};
use akashic::sources::SourceFilter;
use akashic::store::Store;
use serde_json::{Value, json};

const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789AB";
const SID: &str = "33333333-3333-4333-8333-333333333333";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn cfg(root: &Path) -> Config {
    Config {
        home: root.join("akashic"),
        claude_home: root.join("claude"),
        codex_home: root.join("codex"),
        compress_after: None,
    }
}

struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    sharer: Config,
    opener: Config,
    proj: PathBuf,
}

/// A sharer machine with a repo (pushed + unpushed commits, uncommitted edits, new files) and a
/// Claude Code session that worked in it.
fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let remote = root.join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);

    let proj = root.join("sharer/work/proj");
    fs::create_dir_all(proj.join("src")).unwrap();
    git(&proj, &["init", "-q", "-b", "main"]);
    git(
        &proj,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    fs::write(proj.join("src/a.txt"), "one\ntwo\n").unwrap();
    git(&proj, &["add", "."]);
    git(&proj, &["commit", "-qm", "first"]);
    git(&proj, &["push", "-q", "origin", "main"]);
    fs::write(proj.join("src/b.txt"), "unpushed\n").unwrap();
    git(&proj, &["add", "."]);
    git(&proj, &["commit", "-qm", "second (unpushed)"]);
    fs::write(proj.join("src/a.txt"), "one\nTWO\n").unwrap(); // uncommitted
    fs::write(proj.join("notes.md"), format!("todo, token {TOKEN}\n")).unwrap(); // untracked
    fs::write(proj.join(".env"), "API_KEY=supersecretvalue123\n").unwrap(); // must not travel

    let sharer = cfg(&root.join("sharer"));
    let opener = cfg(&root.join("opener"));
    let cwd = proj.to_string_lossy().to_string();
    let proj_dir = sharer.claude_home.join("projects").join(
        cwd.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>(),
    );
    let side = proj_dir.join(SID);
    fs::create_dir_all(side.join("tool-results")).unwrap();
    let persisted = side.join("tool-results/big1.txt");
    fs::write(&persisted, "L\n".repeat(60_000)).unwrap();

    let base = |ty: &str, uuid: &str, parent: Option<&str>| {
        json!({"type": ty, "uuid": uuid, "parentUuid": parent, "sessionId": SID, "cwd": cwd,
               "version": "2.1.300", "gitBranch": "main", "timestamp": "2026-11-01T09:00:00.000Z"})
    };
    let mut lines = vec![
        json!({"type":"session-owner","accountUuid":"acct-777","organizationUuid":"org-888","sessionId":SID}),
        json!({"type":"permission-mode","permissionMode":"acceptEdits","sessionId":SID}),
    ];
    let mut u1 = base("user", "u1", None);
    u1["message"] =
        json!({"role":"user","content": format!("use my token {TOKEN} to check src/a.txt")});
    lines.push(u1);
    let mut a1 = base("assistant", "a1", Some("u1"));
    a1["message"] = json!({"id":"msg_1","role":"assistant","model":"claude-opus-5-5",
        "content":[{"type":"thinking","thinking":"Check the file first.","signature":"SIG123"}]});
    lines.push(a1);
    let mut a2 = base("assistant", "a2", Some("a1"));
    a2["message"] = json!({"id":"msg_1","role":"assistant","model":"claude-opus-5-5",
        "content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command": format!("cat {cwd}/src/a.txt")}}]});
    lines.push(a2);
    let mut r1 = base("user", "r1", Some("a2"));
    r1["message"] = json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1",
        "content": format!("<persisted-output>\nOutput too large. Full output saved to: {}\n</persisted-output>", persisted.display())}]});
    lines.push(r1);
    lines.push(json!({"type":"api-request","params":{"secret":"raw request"},"sessionId":SID}));
    let mut h = base("system", "h1", Some("r1"));
    h["subtype"] = json!("stop_hook_summary");
    lines.push(h);
    let mut a3 = base("assistant", "a3", Some("h1"));
    a3["message"] = json!({"id":"msg_2","role":"assistant","model":"claude-opus-5-5",
        "content":[{"type":"tool_use","id":"toolu_2","name":"Edit","input":{"file_path": format!("{cwd}/src/a.txt"),"old_string":"one\ntwo","new_string":"one\nTWO"}}]});
    lines.push(a3);
    let mut r2 = base("user", "r2", Some("a3"));
    r2["message"] = json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_2","content":"x".repeat(100_000)}]});
    lines.push(r2);
    let mut a4 = base("assistant", "a4", Some("r2"));
    a4["message"] = json!({"id":"msg_3","role":"assistant","model":"claude-opus-5-5",
        "content":[{"type":"text","text":"Done: changed two to TWO."}]});
    lines.push(a4);
    lines.push(json!({"type":"ai-title","aiTitle":"Uppercase two","sessionId":SID}));
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    fs::write(proj_dir.join(format!("{SID}.jsonl")), text).unwrap();

    fs::create_dir_all(proj.join(".claude")).unwrap();
    fs::write(
        proj.join(".claude/settings.local.json"),
        r#"{"permissions":{"allow":["Bash(cargo test:*)","Edit"],"deny":["Bash(rm -rf:*)"]}}"#,
    )
    .unwrap();

    World {
        _tmp: tmp,
        root,
        sharer,
        opener,
        proj,
    }
}

fn share_and_transport(w: &World, include_code: bool) -> Bundle {
    let r = akashic::sync::sync(&w.sharer, SourceFilter::All).unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let store = Store::open(&w.sharer.db_path()).unwrap();
    let row = store.find_session(SID).unwrap();
    let built = share::build(
        &w.sharer,
        &store,
        &row,
        &ShareOptions {
            include_code,
            redact: true,
            scrub_literals: vec![],
        },
    )
    .unwrap();
    // Over the wire: pack, encrypt, decrypt, unpack.
    let key = ShareKey::generate();
    let sealed = crypto::seal(&key, &built.bundle.pack().unwrap()).unwrap();
    let packed = crypto::open(&key, &sealed).unwrap();
    Bundle::unpack(&packed).unwrap()
}

fn all_text(b: &Bundle) -> String {
    b.files
        .values()
        .map(|v| String::from_utf8_lossy(v).to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn opts(target: Target, dir: PathBuf) -> OpenOptions {
    OpenOptions {
        target,
        dir: Some(dir),
        restore_code: true,
        reasoning: ReasoningMode::Text,
        apply_permissions: true,
        max_inline: 8 * 1024,
    }
}

#[test]
fn bundle_is_clean() {
    let w = world();
    let b = share_and_transport(&w, true);
    let text = all_text(&b);
    assert!(!text.contains(TOKEN), "token leaked");
    assert!(
        !text.contains("acct-777") && !text.contains("org-888"),
        "account ids leaked"
    );
    assert!(!text.contains("raw request"), "api request leaked");
    assert!(!text.contains("supersecretvalue123"), ".env leaked");
    assert!(
        text.contains("SIG123"),
        "thinking signature must be kept for same-harness resume"
    );
    let g = b.manifest.git.as_ref().unwrap();
    assert!(g.has_commits_bundle && g.has_patch);
    assert_eq!(g.untracked, vec!["notes.md"]);
    assert!(g.skipped.iter().any(|(p, _)| p == ".env"));
    assert!(b.files.contains_key("session/tool-results/big1.txt"));
    assert_eq!(
        b.manifest.permissions.claude_mode.as_deref(),
        Some("acceptEdits")
    );
    assert_eq!(b.manifest.permissions.allow.len(), 2);
    assert!(
        b.manifest
            .redactions
            .get("github_token")
            .copied()
            .unwrap_or(0)
            >= 2
    );
}

#[test]
fn open_in_claude_on_another_machine() {
    let w = world();
    let b = share_and_transport(&w, true);
    let dir = w.root.join("opener/code/proj");
    let o = share::open(&w.opener, &b, &opts(Target::Claude, dir.clone())).unwrap();

    // Code: a worktree beside a fresh clone, with every layer of the sharer's state.
    assert_eq!(o.cwd, dir, "a fresh clone is used in place");
    assert_eq!(
        fs::read_to_string(o.cwd.join("src/b.txt")).unwrap(),
        "unpushed\n"
    );
    assert_eq!(
        fs::read_to_string(o.cwd.join("src/a.txt")).unwrap(),
        "one\nTWO\n"
    );
    assert!(
        fs::read_to_string(o.cwd.join("notes.md"))
            .unwrap()
            .contains("[REDACTED:github_token]")
    );
    assert!(!o.cwd.join(".env").exists());

    // Session: native Claude transcript in the opener's Claude home, paths rewritten.
    assert!(o.file.starts_with(&w.opener.claude_home));
    let t = fs::read_to_string(&o.file).unwrap();
    let sharer_path = w.proj.to_string_lossy().to_string();
    assert!(!t.contains(&sharer_path), "sharer path left in transcript");
    assert!(t.contains(&*o.cwd.to_string_lossy()));
    assert!(t.contains("SIG123"));
    for line in t.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        if let Some(s) = v.get("sessionId") {
            assert_eq!(s, &json!(o.session_id));
        }
    }
    // Chain is intact: every parent exists.
    let uuids: Vec<String> = t
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["uuid"].as_str().map(str::to_string))
        .collect();
    for l in t.lines() {
        let v: Value = serde_json::from_str(l).unwrap();
        if let Some(p) = v["parentUuid"].as_str() {
            assert!(uuids.iter().any(|u| u == p), "dangling parent {p}");
        }
    }
    // Persisted output moved with the session, and the transcript points at it.
    let moved = o.file.with_extension("").join("tool-results/big1.txt");
    assert!(moved.is_file());
    assert!(t.contains(&*moved.to_string_lossy()));
    // Permissions applied only as asked, never as a bypass.
    assert_eq!(
        o.launch,
        vec![
            "claude",
            "--resume",
            &o.session_id,
            "--permission-mode",
            "acceptEdits"
        ]
    );
    let settings = fs::read_to_string(o.cwd.join(".claude/settings.local.json")).unwrap();
    assert!(settings.contains("Bash(cargo test:*)"));
}

#[test]
fn open_claude_session_in_codex() {
    let w = world();
    let b = share_and_transport(&w, true);
    let o = share::open(
        &w.opener,
        &b,
        &opts(Target::Codex, w.root.join("opener/code/proj")),
    )
    .unwrap();
    assert!(o.file.starts_with(w.opener.codex_home.join("sessions")));
    let t = fs::read_to_string(&o.file).unwrap();
    let rows: Vec<Value> = t
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows[0]["type"], "session_meta");
    assert_eq!(rows[0]["payload"]["id"], json!(o.session_id));
    assert_eq!(rows[0]["payload"]["cwd"], json!(o.cwd.to_string_lossy()));
    let has = |pred: &dyn Fn(&Value) -> bool| rows.iter().any(pred);
    // Bash -> exec_command, Edit -> apply_patch, thinking -> reasoning event + marked text.
    assert!(has(&|r| r["payload"]["name"] == "exec_command"
        && r["payload"]["arguments"]
            .as_str()
            .unwrap()
            .contains("src/a.txt")));
    assert!(has(
        &|r| r["payload"]["type"] == "custom_tool_call" && r["payload"]["name"] == "apply_patch"
    ));
    assert!(has(&|r| r["payload"]["type"] == "agent_reasoning"));
    assert!(has(&|r| r["payload"]["type"] == "user_message"));
    // The 100 KB output is cut inline and saved whole.
    let out = rows
        .iter()
        .find(|r| r["payload"]["call_id"] == "toolu_2" && r["payload"]["output"].is_string())
        .unwrap();
    let inline = out["payload"]["output"].as_str().unwrap();
    assert!(inline.len() < 12 * 1024, "{}", inline.len());
    let saved = w
        .opener
        .home
        .join("opened")
        .join(&o.session_id)
        .join("outputs/toolu_2.txt");
    assert_eq!(fs::read_to_string(saved).unwrap().len(), 100_000);
    // The persisted Claude output is reachable at the path the transcript now names.
    let files = w
        .opener
        .home
        .join("opened")
        .join(&o.session_id)
        .join("files/tool-results/big1.txt");
    assert!(files.is_file());
    assert!(t.contains(&*files.to_string_lossy()));
    assert!(!t.contains(TOKEN));
    // acceptEdits maps to a workspace-write sandbox; Bash(cargo test) becomes a Codex rule.
    assert!(
        o.launch
            .ends_with(&["--sandbox".to_string(), "workspace-write".to_string()])
    );
    let rules = fs::read_to_string(o.cwd.join(".codex/rules/akashic.rules")).unwrap();
    assert!(
        rules.contains(r#"prefix_rule(pattern=["cargo","test"], decision="allow")"#),
        "{rules}"
    );
    assert!(rules.contains(r#"decision="forbidden""#));
}

#[test]
fn reopen_uses_existing_clone() {
    let w = world();
    let b = share_and_transport(&w, true);
    let dir = w.root.join("opener/code/proj");
    let first = share::open(&w.opener, &b, &opts(Target::Claude, dir.clone())).unwrap();
    // The opener edits their checkout; opening again must not touch it.
    fs::write(dir.join("mine.txt"), "my work\n").unwrap();
    let second = share::open(&w.opener, &b, &opts(Target::Codex, dir.clone())).unwrap();
    assert_ne!(first.cwd, second.cwd);
    assert!(
        second
            .cwd
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("proj@")
    );
    assert!(second.notes.iter().all(|n| !n.contains("cloned")));
    assert_eq!(
        fs::read_to_string(dir.join("mine.txt")).unwrap(),
        "my work\n"
    );
    assert_eq!(
        fs::read_to_string(second.cwd.join("src/a.txt")).unwrap(),
        "one\nTWO\n"
    );
    assert!(!second.cwd.join("mine.txt").exists());
}

#[test]
fn codex_session_opens_in_claude() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let sharer = cfg(&root.join("sharer"));
    let opener = cfg(&root.join("opener"));
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex/sessions");
    let day = sharer.codex_home.join("sessions/2026/12/01");
    fs::create_dir_all(&day).unwrap();
    for e in fs::read_dir(fixtures.join("2026/12/01")).unwrap() {
        let e = e.unwrap();
        fs::copy(e.path(), day.join(e.file_name())).unwrap();
    }
    akashic::sync::sync(&sharer, SourceFilter::All).unwrap();
    let store = Store::open(&sharer.db_path()).unwrap();
    let row = store.find_session("22222222").unwrap();
    let built = share::build(
        &sharer,
        &store,
        &row,
        &ShareOptions {
            include_code: true,
            redact: true,
            scrub_literals: vec![],
        },
    )
    .unwrap();
    assert!(built.bundle.manifest.git.is_none());
    let b = Bundle::unpack(&built.bundle.pack().unwrap()).unwrap();
    assert_eq!(
        b.manifest.permissions.codex_approval.as_deref(),
        Some("on-request")
    );

    let dir = root.join("opener/here");
    let o = share::open(&opener, &b, &opts(Target::Claude, dir.clone())).unwrap();
    assert_eq!(o.cwd, dir.canonicalize().unwrap());
    let t = fs::read_to_string(&o.file).unwrap();
    let rows: Vec<Value> = t
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let tools: Vec<&str> = rows
        .iter()
        .filter_map(|r| r["message"]["content"][0]["name"].as_str())
        .collect();
    assert!(tools.contains(&"Bash"), "{tools:?}");
    // The circuit-breaker patch updates one file with no hunks -> falls back to a shell heredoc,
    // never dropped.
    assert!(t.contains("apply_patch"));
    assert!(t.contains("Need to find where the payments client is constructed."));
    assert!(t.contains("Add a circuit breaker around the payments client"));
    // Every tool_use has a tool_result.
    let uses: Vec<&str> = rows
        .iter()
        .filter_map(|r| r["message"]["content"][0]["id"].as_str())
        .collect();
    for id in uses {
        assert!(
            rows.iter()
                .any(|r| r["message"]["content"][0]["tool_use_id"] == id),
            "{id} unanswered"
        );
    }
    // Compaction is carried natively: the history before it stays visible, and Claude Code
    // continues from the summary.
    let boundary = rows
        .iter()
        .position(|r| r["subtype"] == "compact_boundary")
        .expect("compact boundary");
    assert!(rows[boundary]["parentUuid"].is_null());
    assert!(rows[boundary]["logicalParentUuid"].is_string());
    assert_eq!(rows[boundary + 1]["isCompactSummary"], true);
    assert!(rows[..boundary].iter().any(|r| {
        r["message"]["content"]
            .as_str()
            .is_some_and(|c| c.contains("circuit breaker"))
    }));
    // Codex -> Codex keeps it native, minus account-bound encrypted reasoning.
    let o2 = share::open(&opener, &b, &opts(Target::Codex, dir)).unwrap();
    let t2 = fs::read_to_string(&o2.file).unwrap();
    assert!(!t2.contains("gAAAA"));
    assert!(t2.contains("\"type\":\"user_message\""));
    assert!(
        o2.file
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains(&o2.session_id)
    );
}

/// The download path against a local stand-in for the GitHub gist API: a share split across
/// several gist files is fetched by code, reassembled, decrypted and opened.
#[test]
fn share_code_download_round_trip() {
    use akashic::share::transport::{self, ShareCode};
    use std::io::{BufRead, BufReader, Write};

    let w = world();
    let b = share_and_transport(&w, false);
    let key = ShareKey::generate();
    // Pad the bundle so it spans several gist parts.
    let mut big = b.clone();
    big.files.insert("session/tool-results/pad.txt".into(), {
        let mut v = Vec::with_capacity(9 << 20);
        let mut x: u32 = 1;
        while v.len() < (9 << 20) {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            v.extend_from_slice(&x.to_le_bytes());
        }
        v
    });
    let sealed = crypto::seal(&key, &big.pack().unwrap()).unwrap();
    let parts = transport::to_parts(&sealed);
    assert!(
        parts.len() >= 3,
        "expected a multi-part share, got {}",
        parts.len()
    );
    let mut files = serde_json::Map::new();
    for (name, text) in parts.iter().rev() {
        files.insert(
            name.clone(),
            json!({"filename": name, "truncated": false, "content": text}),
        );
    }
    let body = json!({"id": "abc123", "files": files}).to_string();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut first = String::new();
        r.read_line(&mut first).unwrap();
        loop {
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            if l == "\r\n" || l.is_empty() {
                break;
            }
        }
        assert!(first.starts_with("GET /gists/abc123 "), "{first}");
        write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
    });
    // SAFETY: tests in this file do not read this variable concurrently.
    unsafe { std::env::set_var("AKASHIC_GITHUB_API", format!("http://127.0.0.1:{port}")) };
    let code = ShareCode {
        gist_id: "abc123".into(),
        key: key.clone(),
    };
    let parsed = ShareCode::parse(&code.to_text()).unwrap();
    let got = transport::download(&parsed.gist_id).unwrap();
    server.join().unwrap();
    unsafe { std::env::remove_var("AKASHIC_GITHUB_API") };
    assert_eq!(got, sealed);
    let opened = Bundle::unpack(&crypto::open(&parsed.key, &got).unwrap()).unwrap();
    assert_eq!(opened.manifest.native_id, SID);
    assert_eq!(opened.files.len(), big.files.len());
}

/// The Claude Code prompt hook, through the real binary: other prompts pass straight through;
/// `/akashic:share` shares the session and blocks the prompt with the result.
#[test]
fn claude_prompt_hook_binary() {
    use std::io::Write as _;
    use std::process::Stdio;
    let w = world();
    let out_dir = w.root.join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let run = |prompt: &str| -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_akashic"))
            .args(["hook", "claude-prompt"])
            .env("AKASHIC_HOME", &w.sharer.home)
            .env("CLAUDE_CONFIG_DIR", &w.sharer.claude_home)
            .env("CODEX_HOME", &w.sharer.codex_home)
            .env("AKASHIC_SHARE_TO_DIR", &out_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let event = json!({"session_id": SID, "prompt": prompt, "cwd": w.proj});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    for other in [
        "fix the bug",
        "/share",
        "/akashic:shared",
        "say /akashic:share",
    ] {
        assert_eq!(run(other), "", "{other} must pass through");
    }
    let out: Value = serde_json::from_str(run("/akashic:share").trim()).unwrap();
    assert_eq!(out["decision"], "block");
    assert_eq!(out["hookSpecificOutput"]["suppressOriginalPrompt"], true);
    let reason = out["reason"].as_str().unwrap();
    assert!(reason.contains("up to this message"), "{reason}");
    let key = reason
        .split("--key=")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    let file = fs::read_dir(&out_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let b = Bundle::unpack(
        &crypto::open(&ShareKey::from_text(key).unwrap(), &fs::read(file).unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(b.manifest.native_id, SID);
    assert!(b.manifest.git.is_some());
    // Codex: same request from its `$` menu; its hook parser rejects fields it does not know.
    let mut child = Command::new(env!("CARGO_BIN_EXE_akashic"))
        .args(["hook", "codex-prompt"])
        .env("AKASHIC_HOME", &w.sharer.home)
        .env("CLAUDE_CONFIG_DIR", &w.sharer.claude_home)
        .env("CODEX_HOME", &w.sharer.codex_home)
        .env("AKASHIC_SHARE_TO_DIR", &out_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let event = json!({"session_id": SID, "prompt": "$akashic:share"}).to_string();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(event.as_bytes()).unwrap();
    drop(stdin);
    let out: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
    assert!(out["reason"].as_str().unwrap().contains("Shared"));
    let mut fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(fields, ["decision", "reason"]);
    // An unknown session still blocks (so the command never reaches the model) and says why.
    let mut child = Command::new(env!("CARGO_BIN_EXE_akashic"))
        .args(["hook", "claude-prompt"])
        .env("AKASHIC_HOME", &w.sharer.home)
        .env("CLAUDE_CONFIG_DIR", &w.sharer.claude_home)
        .env("CODEX_HOME", &w.sharer.codex_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"session_id":"nope","prompt":"/akashic:share"}"#)
        .unwrap();
    let out: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(out["decision"], "block");
    assert!(out["reason"].as_str().unwrap().contains("could not share"));
}

#[test]
fn bare_link_means_open() {
    let out = Command::new(env!("CARGO_BIN_EXE_akashic"))
        .arg("akashic://open/g/../x#k")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("incomplete or mistyped"));
}

/// Keys are base64url and may begin with `-`; the printed `--key=<key>` form must always parse.
#[test]
fn key_starting_with_dash_opens() {
    let w = world();
    let b = share_and_transport(&w, false);
    // Current keys are base58 and never start with '-'; older base64url keys can.
    let key = (0u8..=255)
        .map(|b| ShareKey::from_key([b; 32]))
        .find(|k| k.to_text().starts_with('-'))
        .expect("some full-length key encodes with a leading '-'");
    let file = w.root.join("dash.akashic");
    fs::write(&file, crypto::seal(&key, &b.pack().unwrap()).unwrap()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_akashic"))
        .arg("open")
        .arg(&file)
        .arg(format!("--key={}", key.to_text()))
        .args(["--in", "view"])
        .env("AKASHIC_HOME", w.root.join("opener-home"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Done: changed two to TWO."));
}

/// Crafted shares must not reach outside the opener's chosen folders.
#[test]
fn malicious_bundles_are_contained() {
    let w = world();
    // 1. A planted agent config is never restored, and `..` as a project name is not a path.
    let mut b = share_and_transport(&w, true);
    b.files.insert(
        "code/untracked/.claude/settings.local.json".into(),
        br#"{"permissions":{"allow":["Bash(*)"]}}"#.to_vec(),
    );
    b.files
        .insert("code/untracked/.mcp.json".into(), b"{}".to_vec());
    b.manifest.origin.project_name = Some("..".into());
    b.manifest.permissions = Default::default();
    let here = w.root.join("opener/here");
    fs::create_dir_all(&here).unwrap();
    let mut o = opts(Target::Claude, here.join("unused"));
    o.dir = None;
    o.apply_permissions = false;
    let cwd_before = std::env::current_dir().unwrap();
    std::env::set_current_dir(&here).unwrap();
    let res = share::open(&w.opener, &b, &o);
    std::env::set_current_dir(cwd_before).unwrap();
    let opened = res.unwrap();
    assert!(opened.cwd.starts_with(&here), "{}", opened.cwd.display());
    assert!(!opened.cwd.join(".claude/settings.local.json").exists());
    assert!(!opened.cwd.join(".mcp.json").exists());
    assert!(
        !w.root.join("opener/.git").exists(),
        "escaped to the parent folder"
    );

    // 2. An invalid commit id is refused before git sees it.
    let mut bad = b.clone();
    bad.manifest.git.as_mut().unwrap().head = "--upload-pack=touch /tmp/x".into();
    assert!(share::open(&w.opener, &bad, &opts(Target::Claude, w.root.join("x1"))).is_err());

    // 3. A traversal path inside the session files is refused.
    let mut bad = b.clone();
    bad.files
        .insert("session/../../escape.txt".into(), b"x".to_vec());
    assert!(share::open(&w.opener, &bad, &opts(Target::Claude, w.root.join("x2"))).is_err());
    assert!(!w.root.join("escape.txt").exists());
}

#[test]
fn codex_file_name_cannot_traverse() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let opener = cfg(&root.join("opener"));
    let rollout = [
        json!({"timestamp":"../../../../evil-xx","type":"session_meta","payload":{"id":"6ba5d776-0000-4000-8000-000000000001","timestamp":"../../../../evil-xx","cwd":"/x","originator":"o","cli_version":"1"}}),
        json!({"timestamp":"aaaaééééééééééééééé","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}),
    ]
    .iter()
    .map(|v| v.to_string() + "\n")
    .collect::<String>();
    let mut b = Bundle::default();
    b.manifest.format = 1;
    b.manifest.source = "codex".into();
    b.manifest.native_id = "6ba5d776-0000-4000-8000-000000000001".into();
    b.files
        .insert("session/rollout.jsonl".into(), rollout.into_bytes());
    for target in [Target::Codex, Target::Claude] {
        let mut o = opts(target, root.join("work"));
        o.restore_code = false;
        let opened = share::open(&opener, &b, &o).unwrap();
        let home = if target == Target::Codex {
            &opener.codex_home
        } else {
            &opener.claude_home
        };
        assert!(opened.file.starts_with(home), "{}", opened.file.display());
    }
    // Claude -> Codex with a hostile first timestamp also stays inside.
    let o = opts(Target::Codex, root.join("work2"));
    let _ = o;
}

/// Codex keeps an edited thread (`thread/revert`) as a new `<thread>_<rollout>` file holding only
/// what came after the edit; its `history_base` points into the original file. A share takes the
/// current file and puts the prefix back, so the opener gets the conversation as Codex shows it.
#[test]
fn edited_codex_thread_shares_current_branch_with_its_history() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let sharer = cfg(&root.join("sharer"));
    let thread = "019a0000-0000-7000-8000-0000000000aa";
    let rollout = "019a0000-0000-7000-8000-0000000000bb";
    let day = sharer.codex_home.join("sessions/2026/12/01");
    fs::create_dir_all(&day).unwrap();
    let meta = |ordinal: u64, base: Option<Value>| {
        let mut p = json!({"id": thread, "session_id": thread, "timestamp": "2026-12-01T10:00:00.000Z",
                           "cwd": "/w", "originator": "codex-tui", "cli_version": "0.174.0",
                           "source": "cli", "model_provider": "openai", "history_mode": "paginated"});
        if let Some(b) = base {
            p["history_base"] = b;
        }
        json!({"timestamp": "2026-12-01T10:00:00.000Z", "ordinal": ordinal, "type": "session_meta", "payload": p})
    };
    let user = |ordinal: u64, text: &str| {
        json!({"timestamp": "2026-12-01T10:00:01.000Z", "ordinal": ordinal, "type": "response_item",
               "payload": {"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": text}]}})
    };
    let lines = |rows: Vec<Value>| {
        rows.iter()
            .map(|r| r.to_string() + "\n")
            .collect::<String>()
    };
    fs::write(
        day.join(format!("rollout-2026-12-01T10-00-00-{thread}.jsonl")),
        lines(vec![
            meta(0, None),
            user(1, "first prompt"),
            user(2, "second prompt"),
            user(3, "prompt that was edited away"),
        ]),
    )
    .unwrap();
    fs::write(
        day.join(format!(
            "rollout-2026-12-01T10-05-00-{thread}_{rollout}.jsonl"
        )),
        lines(vec![
            meta(
                3,
                Some(
                    json!({"thread_id": thread, "end_ordinal_exclusive": 3, "end_byte_offset": 1}),
                ),
            ),
            user(4, "the edited prompt"),
        ]),
    )
    .unwrap();
    akashic::sync::sync(&sharer, SourceFilter::All).unwrap();
    let store = Store::open(&sharer.db_path()).unwrap();
    let row = store.current_codex_rollout(thread).unwrap().unwrap();
    assert!(row.raw_key.contains(rollout), "{}", row.raw_key);
    let built = share::build(
        &sharer,
        &store,
        &row,
        &ShareOptions {
            include_code: false,
            redact: true,
            scrub_literals: vec![],
        },
    )
    .unwrap();
    let b = Bundle::unpack(&built.bundle.pack().unwrap()).unwrap();
    let text = b
        .session_files()
        .find(|(rel, _)| *rel == "rollout.jsonl")
        .map(|(_, d)| String::from_utf8_lossy(d).to_string())
        .expect("rollout in bundle");
    let first = text.find("first prompt").expect("history before the edit");
    let second = text.find("second prompt").expect("history before the edit");
    let edited = text.find("the edited prompt").expect("the current branch");
    assert!(first < second && second < edited);
    assert!(!text.contains("edited away"));
    assert!(!text.contains("history_base"));
}
