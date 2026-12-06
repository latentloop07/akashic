//! `akashic share` / `open` / `unshare`.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use akashic::config::Config;
use akashic::share::bundle::Bundle;
use akashic::share::convert::ReasoningMode;
use akashic::share::crypto::{self, ShareKey};
use akashic::share::transport::{self, ShareCode};
use akashic::share::{self, OpenOptions, ShareOptions, Target};
use akashic::sources::SourceFilter;
use akashic::store::{SessionRow, Store};
use akashic::sync;

use crate::ui;

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

fn ask(prompt: &str) -> Result<String> {
    eprint!("  {} {prompt}", ui::accent("›"));
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

/// Running `!akashic share` inside Codex is itself the request; there is no terminal to ask in.
fn inside_agent_shell() -> bool {
    std::env::var_os("CODEX_THREAD_ID").is_some() && !std::io::stdin().is_terminal()
}

fn confirm(prompt: &str, default_yes: bool, yes: bool) -> Result<bool> {
    if yes || inside_agent_shell() {
        return Ok(true);
    }
    if !interactive() {
        bail!("{prompt} — run in a terminal to confirm, or pass --yes");
    }
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    let a = ask(&format!("{prompt} {hint} "))?.to_ascii_lowercase();
    Ok(if a.is_empty() {
        default_yes
    } else {
        a == "y" || a == "yes"
    })
}

fn human(bytes: usize) -> String {
    ui::bytes(bytes)
}

/// The session to share: an explicit id, else the newest one started in this directory.
fn pick_session(store: &Store, id: Option<&str>) -> Result<SessionRow> {
    if let Some(id) = id {
        return store.find_session(id);
    }
    // Inside Codex (`!akashic share`), the current thread is in the environment.
    if let Some(thread) = std::env::var("CODEX_THREAD_ID")
        .ok()
        .filter(|t| !t.is_empty())
    {
        return store
            .find_session(&thread)
            .with_context(|| format!("this Codex session ({thread}) is not archived yet"));
    }
    let here = std::env::current_dir()?;
    let here = here.canonicalize().unwrap_or(here);
    let rows = store.list_sessions(None, 500)?;
    rows.iter()
        .filter(|r| r.session.parent_id.is_none())
        .find(|r| {
            r.session.cwd.as_deref().is_some_and(|c| {
                let c = Path::new(c);
                c.canonicalize().unwrap_or(c.to_path_buf()) == here
            })
        })
        .cloned()
        .with_context(|| {
            format!(
                "no session was started in {}; pass a session id (see `akashic sessions`)",
                here.display()
            )
        })
}

fn sanitized(m: &akashic::share::bundle::Manifest) -> akashic::share::bundle::Manifest {
    let mut m = m.clone();
    let c = |s: &mut String| *s = ui::plain(s);
    if let Some(t) = m.title.as_mut() {
        c(t)
    }
    if let Some(t) = m.origin.cwd.as_mut() {
        c(t)
    }
    if let Some(g) = m.git.as_mut() {
        for x in [g.remote.as_mut(), g.branch.as_mut()].into_iter().flatten() {
            c(x)
        }
        for (p, why) in g.skipped.iter_mut() {
            c(p);
            c(why);
        }
    }
    m
}

fn harness_name(source: &str) -> &'static str {
    if source == "claude" {
        "Claude Code"
    } else {
        "Codex"
    }
}

/// What a share contains, as a short card. Every field comes from the share, so control
/// characters are removed before anything reaches the terminal.
fn card(b: &Bundle) {
    let m = &sanitized(&b.manifest);
    eprintln!(
        "    {}",
        ui::bold(m.title.as_deref().unwrap_or("Untitled conversation"))
    );
    let mut meta = vec![
        harness_name(&m.source).to_string(),
        format!("{} messages", ui::num(m.message_count)),
    ];
    if let Some(t) = &m.updated_at {
        meta.push(format!("active {}", ui::ago(t)));
    }
    eprintln!("    {}", ui::dim(&meta.join(" · ")));
    if let Some(cwd) = &m.origin.cwd {
        eprintln!("    {}", ui::dim(&format!("from {}", ui::tilde(cwd))));
    }
    eprintln!();
    match &m.git {
        Some(g) => {
            let repo = g
                .remote
                .as_deref()
                .map(akashic::share::code::normalize_remote)
                .unwrap_or_else(|| "local repository".into());
            let mut line = format!(
                "code   {repo} · {}{}",
                g.branch
                    .as_deref()
                    .map(|b| format!("{b} @ "))
                    .unwrap_or_default(),
                ui::short_sha(&g.head)
            );
            let mut extra = Vec::new();
            if g.has_commits_bundle {
                extra.push("unpushed commits");
            }
            if g.has_patch || !g.untracked.is_empty() {
                extra.push("uncommitted changes");
            }
            if !extra.is_empty() {
                line.push_str(&format!(" + {}", extra.join(" + ")));
            }
            eprintln!("    {line}");
            for (path, why) in g.skipped.iter().take(3) {
                eprintln!(
                    "    {}",
                    ui::dim(&format!("       left out {path} ({why})"))
                );
            }
        }
        None => eprintln!("    {}", ui::dim("code   not included")),
    }
    let hidden: usize = m.redactions.values().sum();
    if hidden > 0 {
        eprintln!(
            "    secrets {} hidden before sharing",
            ui::num(hidden as i64)
        );
    }
    if !m.permissions.allow.is_empty() || !m.permissions.deny.is_empty() {
        eprintln!(
            "    {}",
            ui::dim(&format!(
                "rules  {} permission rule(s), applied only with --apply-permissions",
                m.permissions.allow.len() + m.permissions.deny.len()
            ))
        );
    }
}

pub struct ShareArgs {
    pub id: Option<String>,
    pub file: Option<PathBuf>,
    pub no_code: bool,
    pub no_redact: bool,
    pub yes: bool,
    /// Print only the link (for the in-session /share command).
    pub link_only: bool,
}

/// A share ready to store: the encrypted envelope and what it contains.
struct Prepared {
    row: SessionRow,
    built: share::Built,
    key: ShareKey,
    sealed: Vec<u8>,
}

fn prepare(cfg: &Config, id: Option<&str>, no_code: bool, no_redact: bool) -> Result<Prepared> {
    // Capture the latest turns first. If a background sync holds the lock for long (a first
    // sync of a big history), share what is archived rather than stall the agent's hook.
    match sync::sync_within(cfg, SourceFilter::All, std::time::Duration::from_secs(45))? {
        Some(report) if !report.errors.is_empty() => {
            ui::warn(&format!(
                "sync reported {} error(s); sharing what is archived",
                report.errors.len()
            ));
        }
        Some(_) => {}
        None => ui::warn("another sync is still running; sharing what is archived so far"),
    }
    let store = Store::open(&cfg.db_path())?;
    let row = pick_session(&store, id)?;
    let built = share::build(
        cfg,
        &store,
        &row,
        &ShareOptions {
            include_code: !no_code,
            redact: !no_redact,
            scrub_literals: share::local_emails(),
        },
    )?;
    let key = ShareKey::generate();
    let sealed = crypto::seal(&key, &built.bundle.pack()?)?;
    Ok(Prepared {
        row,
        built,
        key,
        sealed,
    })
}

/// Store the share as a secret gist and remember it locally (for `unshare`).
fn publish(cfg: &Config, p: &Prepared) -> Result<ShareCode> {
    let gist_id = transport::upload(&p.sealed, "akashic share (end-to-end encrypted)")?;
    let entry = serde_json::json!({
        "gist": gist_id, "session": p.row.session.id, "title": p.row.session.title,
        "created_at": akashic::util::utc_now(),
    });
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(cfg.home.join("shares.jsonl"))
    {
        let _ = writeln!(f, "{entry}");
    }
    Ok(ShareCode {
        gist_id,
        key: p.key.clone(),
    })
}

pub fn share(cfg: &Config, a: ShareArgs) -> Result<()> {
    if !a.link_only {
        ui::header("share a conversation");
    }
    let p = prepare(cfg, a.id.as_deref(), a.no_code, a.no_redact)?;
    if !a.link_only {
        card(&p.built.bundle);
        eprintln!(
            "    {}",
            ui::dim(&format!("size   {} encrypted", human(p.sealed.len())))
        );
        for w in &p.built.warnings {
            ui::note(w);
        }
        if a.no_redact {
            ui::warn("secret scrubbing is off");
        }
        eprintln!();
    }

    if let Some(path) = &a.file {
        if path.exists()
            && !confirm(
                &format!("{} exists. Overwrite?", path.display()),
                false,
                a.yes,
            )?
        {
            bail!("cancelled");
        }
        std::fs::write(path, &p.sealed)?;
        ui::ok(&format!("Saved {}", ui::tilde(&path.to_string_lossy())));
        eprintln!();
        eprintln!("    Send the file, and send this command separately (it holds the key):");
        eprintln!();
        println!(
            "    akashic open {} --key={}",
            path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            p.key.to_text()
        );
        eprintln!();
        return Ok(());
    }

    if !confirm(
        "Upload it, end-to-end encrypted, as a secret GitHub gist?",
        false,
        a.yes,
    )? {
        bail!("cancelled; nothing was uploaded");
    }
    let code = publish(cfg, &p)?;
    if a.link_only {
        println!("{}", code.to_share_link());
        return Ok(());
    }
    let command = code.open_command();
    ui::ok(if copy_to_clipboard(&command) {
        "Shared, and copied to your clipboard. Send it; they paste it into a terminal:"
    } else {
        "Shared. Send this; they paste it into a terminal and continue from here:"
    });
    eprintln!();
    println!("    {}", ui::bold(&command));
    eprintln!();
    ui::note(
        "Any Mac or Linux terminal: installs akashic if needed, then asks Claude Code or Codex.",
    );
    eprintln!(
        "    {} {}",
        ui::dim("Or as a link:"),
        ui::link(&code.to_share_link())
    );
    ui::note(&format!("Revoke anytime: akashic unshare {}", code.gist_id));
    eprintln!();
    Ok(())
}

/// The prompt that triggers an in-session share in Claude Code.
pub const CLAUDE_COMMAND: &str = "/akashic:share";

/// Claude Code `UserPromptSubmit` hook. Every prompt passes through here, so anything that is
/// not `/akashic:share` returns immediately with no output (the prompt proceeds untouched).
/// For `/akashic:share` the session is shared up to this point and the prompt is blocked, so the
/// link appears without a model turn.
pub fn claude_prompt_hook(cfg: &Config) -> Result<()> {
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
    let Ok(event) = serde_json::from_str::<serde_json::Value>(&input) else {
        return Ok(());
    };
    let prompt = event["prompt"].as_str().unwrap_or("").trim();
    let Some(rest) = prompt.strip_prefix(CLAUDE_COMMAND) else {
        return Ok(());
    };
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return Ok(());
    }
    let flags: Vec<&str> = rest.split_whitespace().collect();
    let no_code = flags.iter().any(|f| matches!(*f, "no-code" | "--no-code"));
    let session = event["session_id"].as_str().map(str::to_string);
    let reason = match share_from_hook(cfg, session.as_deref(), no_code) {
        Ok(text) => text,
        Err(e) => format!("akashic: could not share this session: {e:#}"),
    };
    let out = serde_json::json!({
        "decision": "block",
        "reason": reason,
        "hookSpecificOutput": { "hookEventName": "UserPromptSubmit", "suppressOriginalPrompt": true },
    });
    println!("{out}");
    Ok(())
}

fn share_from_hook(cfg: &Config, session: Option<&str>, no_code: bool) -> Result<String> {
    let session = session.context("Claude Code did not say which session this is")?;
    let p = prepare(cfg, Some(session), no_code, false)?;
    let m = &p.built.bundle.manifest;
    let mut details = Vec::new();
    if let Some(g) = &m.git {
        let mut c = format!("code @ {}", ui::short_sha(&g.head));
        if g.has_patch || !g.untracked.is_empty() || g.has_commits_bundle {
            c.push_str(" + your changes");
        }
        details.push(c);
    }
    let hidden: usize = m.redactions.values().sum();
    if hidden > 0 {
        details.push(format!("{} secrets hidden", ui::num(hidden as i64)));
    }
    details.push(format!("{} encrypted", human(p.sealed.len())));
    let title = m.title.as_deref().unwrap_or("this conversation");
    // Test hook: write a file instead of uploading.
    if let Some(dir) = std::env::var_os("AKASHIC_SHARE_TO_DIR") {
        let path = PathBuf::from(dir).join(format!(
            "{}-{}.akashic",
            m.native_id,
            &uuid::Uuid::new_v4().simple().to_string()[..6]
        ));
        std::fs::write(&path, &p.sealed)?;
        return Ok(format!(
            "✓ Shared “{title}” up to this message (as a file)\n\n  akashic open {} --key={}\n\n{}",
            path.display(),
            p.key.to_text(),
            details.join(" · ")
        ));
    }
    let code = publish(cfg, &p)?;
    let command = code.open_command();
    let copied = if copy_to_clipboard(&command) {
        " Copied to your clipboard."
    } else {
        ""
    };
    Ok(format!(
        "✓ Shared “{title}” up to this message.{copied} Send this:\n\n  {}\n\nThey paste it into any terminal (Mac or Linux). It installs akashic if needed, asks Claude Code or Codex, and continues from here.\nOr as a link: {}\n\n{} · revoke: akashic unshare {}",
        command,
        code.to_share_link(),
        details.join(" · "),
        code.gist_id
    ))
}

pub struct OpenArgs {
    pub what: String,
    pub target: Option<Target>,
    pub key: Option<String>,
    pub dir: Option<PathBuf>,
    pub no_code: bool,
    pub reasoning: ReasoningMode,
    pub apply_permissions: bool,
    pub no_launch: bool,
    pub full: bool,
    pub yes: bool,
    pub max_inline: usize,
}

fn on_path(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

/// Puts `text` on the system clipboard (pbcopy, wl-copy, xclip or xsel). False when none
/// worked, or when AKASHIC_NO_CLIPBOARD is set.
fn copy_to_clipboard(text: &str) -> bool {
    use std::process::Stdio;
    if std::env::var_os("AKASHIC_NO_CLIPBOARD").is_some() {
        return false;
    }
    let tools: [(&str, &[&str]); 4] = [
        ("pbcopy", &[]),
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    tools
        .iter()
        .filter(|(cmd, _)| on_path(cmd))
        .any(|(cmd, args)| {
            let Ok(mut child) = std::process::Command::new(cmd)
                .args(*args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return false;
            };
            let wrote = child
                .stdin
                .take()
                .is_some_and(|mut w| w.write_all(text.as_bytes()).is_ok());
            wrote && child.wait().is_ok_and(|s| s.success())
        })
}

const CLAUDE_INSTALL: &str = "curl -fsSL https://claude.ai/install.sh | bash";
const CODEX_INSTALL: &str = "npm install -g @openai/codex";

fn choose_target(source: &str) -> Result<Target> {
    if !interactive() {
        bail!("choose where to open it with --in claude, --in codex, or --in view");
    }
    let tag = |harness: &str| -> String {
        if !on_path(harness) {
            ui::yellow("not installed")
        } else if source == harness {
            ui::dim("native")
        } else {
            ui::dim("converted")
        }
    };
    eprintln!();
    eprintln!("  Continue in");
    eprintln!(
        "    {}  {:<15}{}",
        ui::accent("1"),
        "Claude Code",
        tag("claude")
    );
    eprintln!("    {}  {:<15}{}", ui::accent("2"), "Codex", tag("codex"));
    eprintln!(
        "    {}  {:<15}{}",
        ui::accent("3"),
        "Read it",
        ui::dim("in this terminal, nothing written")
    );
    // Default to the original harness when it is here, else the other one, else reading.
    let (has_claude, has_codex) = (on_path("claude"), on_path("codex"));
    let default = match (source, has_claude, has_codex) {
        ("codex", _, true) | (_, false, true) => "2",
        (_, true, _) => "1",
        _ => "3",
    };
    if !has_claude && !has_codex {
        eprintln!();
        ui::note(
            "Neither is installed here yet. Read it now, or install one and open the link again:",
        );
        ui::note(&format!("  Claude Code  {CLAUDE_INSTALL}"));
        ui::note(&format!("  Codex        {CODEX_INSTALL}"));
    }
    eprintln!();
    loop {
        let a = ask(&format!("Choose {}: ", ui::dim(&format!("[{default}]"))))?;
        match if a.is_empty() { default } else { a.as_str() } {
            "1" | "claude" => return Ok(Target::Claude),
            "2" | "codex" => return Ok(Target::Codex),
            "3" | "view" | "read" => return Ok(Target::View),
            "q" | "quit" => bail!("cancelled"),
            _ => eprintln!("    {}", ui::dim("type 1, 2 or 3 (q to quit)")),
        }
    }
}

fn load(cfg: &Config, a: &OpenArgs) -> Result<(Bundle, bool)> {
    if let Some(code) = ShareCode::parse(&a.what) {
        let progress = interactive();
        if progress {
            eprint!("  {} Fetching and decrypting…", ui::dim("◦"));
            let _ = std::io::stderr().flush();
        }
        let result = transport::download(&code.gist_id)
            .and_then(|sealed| crypto::open(&code.key, &sealed))
            .and_then(|packed| Bundle::unpack(&packed));
        if progress {
            eprint!("\r\x1b[2K");
        }
        return Ok((result?, true));
    }
    if ShareCode::looks_like(&a.what) {
        bail!(
            "this share code is incomplete or mistyped; it was probably cut off when copied. Copy the whole line again"
        );
    }
    let path = Path::new(&a.what);
    if path.is_file() {
        let bytes = std::fs::read(path)?;
        let packed = if crypto::is_envelope(&bytes) {
            let key = match &a.key {
                Some(k) => k.clone(),
                None if interactive() => ask("Key for this share: ")?,
                None => bail!("this share file is encrypted; pass --key"),
            };
            crypto::open(&ShareKey::from_text(&key)?, &bytes)?
        } else {
            bytes
        };
        return Ok((Bundle::unpack(&packed)?, true));
    }
    // One of this machine's own sessions, opened in another harness.
    let _ = sync::sync(cfg, SourceFilter::All);
    let store = Store::open(&cfg.db_path())?;
    let row = store.find_session(&a.what).with_context(|| {
        format!(
            "'{}' is not a share code, a share file, or a session id",
            a.what
        )
    })?;
    let built = share::build(
        cfg,
        &store,
        &row,
        &ShareOptions {
            include_code: false,
            redact: false,
            scrub_literals: Vec::new(),
        },
    )?;
    Ok((built.bundle, false))
}

pub fn open(cfg: &Config, a: OpenArgs) -> Result<()> {
    ui::header("shared conversation");
    let (bundle, from_share) = load(cfg, &a)?;
    card(&bundle);
    let target = match a.target {
        Some(t) => t,
        None => choose_target(&bundle.manifest.source)?,
    };
    if target == Target::View {
        eprintln!();
        print!("{}", ui::plain_keep_lines(&share::render(&bundle, a.full)?));
        return Ok(());
    }

    let p = &bundle.manifest.permissions;
    if a.apply_permissions && !p.is_empty() {
        // (mode/approval/sandbox are listed too: they change how freely the agent runs)
        eprintln!();
        eprintln!("  The sharer's permission rules (they let commands run without asking):");
        for r in &p.allow {
            eprintln!("    allow  {}", ui::plain(r));
        }
        for r in &p.deny {
            eprintln!("    deny   {}", ui::plain(r));
        }
        for (k, v) in [
            ("mode", &p.claude_mode),
            ("approval", &p.codex_approval),
            ("sandbox", &p.codex_sandbox),
        ] {
            if let Some(v) = v {
                eprintln!("    {k:<6} {}", ui::plain(v));
            }
        }
        if !confirm("Apply these rules for this project?", false, a.yes)? {
            bail!("cancelled; open without --apply-permissions to skip them");
        }
    }
    let restore_code = !a.no_code && from_share;

    eprintln!();
    let opened = share::open(
        cfg,
        &bundle,
        &OpenOptions {
            target,
            dir: a.dir.clone(),
            restore_code,
            reasoning: a.reasoning,
            apply_permissions: a.apply_permissions,
            max_inline: a.max_inline.max(2048),
        },
    )?;
    let cwd = ui::tilde(&opened.cwd.to_string_lossy());
    if restore_code && bundle.manifest.git.is_some() {
        let branch = opened
            .notes
            .iter()
            .find_map(|n| n.split("new branch ").nth(1))
            .and_then(|r| r.split_whitespace().next())
            .unwrap_or("a new branch");
        ui::ok(&format!(
            "Code ready in {cwd} {}",
            ui::dim(&format!("on {branch}"))
        ));
    }
    ui::ok(&format!(
        "Conversation ready in {}{}",
        harness_name(target.as_str()),
        if bundle.manifest.source == target.as_str() {
            String::new()
        } else {
            ui::dim(" (converted)")
        }
    ));
    for n in &opened.notes {
        if n.contains("could not") {
            ui::warn(n);
        } else if !n.contains("new branch") && !n.contains("cloned") {
            ui::note(n);
        }
    }
    let cmd_line = format!(
        "cd {} && {}",
        shell_quote(&opened.cwd.to_string_lossy()),
        opened
            .launch
            .iter()
            .map(|a| shell_quote(a))
            .collect::<Vec<_>>()
            .join(" ")
    );
    eprintln!();
    if a.no_launch || !interactive() || !on_path(&opened.launch[0]) {
        if !on_path(&opened.launch[0]) {
            let install = if target.as_str() == "codex" {
                CODEX_INSTALL
            } else {
                CLAUDE_INSTALL
            };
            ui::warn(&format!(
                "{} is not installed here. Install it with:",
                harness_name(target.as_str())
            ));
            eprintln!();
            eprintln!("    {install}");
            eprintln!();
            eprintln!("  then continue with:");
        } else {
            eprintln!("  Resume it with:");
        }
        eprintln!();
        println!("    {cmd_line}");
        eprintln!();
        return Ok(());
    }
    eprintln!(
        "  {} {}",
        ui::accent("→"),
        ui::bold(&format!("Resuming in {}…", harness_name(target.as_str())))
    );
    eprintln!();
    launch(&opened.launch, &opened.cwd)
}

fn shell_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-@".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

#[cfg(unix)]
fn launch(cmd: &[String], cwd: &Path) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(&cmd[0])
        .args(&cmd[1..])
        .current_dir(cwd)
        .exec();
    Err(err).with_context(|| format!("starting {}", cmd[0]))
}

#[cfg(not(unix))]
fn launch(cmd: &[String], cwd: &Path) -> Result<()> {
    let status = std::process::Command::new(&cmd[0])
        .args(&cmd[1..])
        .current_dir(cwd)
        .status()?;
    std::process::exit(status.code().unwrap_or(1));
}

pub fn unshare(code_or_id: &str) -> Result<()> {
    let id = ShareCode::parse(code_or_id)
        .map(|c| c.gist_id)
        .unwrap_or_else(|| code_or_id.trim().to_string());
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("pass the share code or the id printed by `akashic share`");
    }
    transport::revoke(&id)?;
    ui::ok(&format!("Revoked. The link for {id} no longer works."));
    Ok(())
}
