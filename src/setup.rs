//! `akashic setup`: wire akashic into the tools people already use.
//!
//! - `akashic://` links open in a terminal (`akashic open <link>`), which then asks which
//!   harness to resume in. Nothing is written or run before the opener confirms there.
//! - Claude Code gets a `/share` command; Codex gets one where it supports it.

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};

fn exe() -> Result<PathBuf> {
    let p = std::env::current_exe().context("cannot locate the akashic binary")?;
    Ok(p.canonicalize().unwrap_or(p))
}

fn run(cmd: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(cmd)
        .args(args)
        .output()
        .with_context(|| format!("running {cmd}"))?;
    if !out.status.success() {
        bail!(
            "{cmd} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

// ---------------------------------------------------------------- akashic:// links

#[cfg(target_os = "macos")]
pub fn link_handler_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("no home directory")?
        .join("Applications/Akashic Links.app"))
}

#[cfg(target_os = "macos")]
pub fn install_link_handler(dry_run: bool) -> Result<String> {
    let app = link_handler_path()?;
    let bin = exe()?;
    let bin_s = bin
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    // The link is passed with `quoted form of`, so it can never inject shell syntax; `open`
    // parses it strictly and asks before doing anything.
    let script = format!(
        r#"on open location theURL
	tell application "Terminal"
		activate
		do script (quoted form of "{bin_s}") & " open " & (quoted form of theURL)
	end tell
end open location

on run
	display dialog "Akashic Links opens akashic:// share links in Terminal." buttons {{"OK"}} default button "OK"
end run
"#
    );
    if dry_run {
        return Ok(format!(
            "would register {} for akashic:// links",
            app.display()
        ));
    }
    if let Some(parent) = app.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if app.exists() {
        std::fs::remove_dir_all(&app)?;
    }
    let tmp =
        std::env::temp_dir().join(format!("akashic-links-{}.applescript", std::process::id()));
    std::fs::write(&tmp, &script)?;
    let res = run(
        "osacompile",
        &["-o", &app.to_string_lossy(), &tmp.to_string_lossy()],
    );
    let _ = std::fs::remove_file(&tmp);
    res?;
    let plist = app.join("Contents/Info.plist");
    let plist_s = plist.to_string_lossy().to_string();
    let pb = |cmd: &str| run("/usr/libexec/PlistBuddy", &["-c", cmd, &plist_s]);
    if pb("Set :CFBundleIdentifier dev.akashic.links").is_err() {
        pb("Add :CFBundleIdentifier string dev.akashic.links")?;
    }
    let _ = pb("Delete :CFBundleURLTypes");
    pb("Add :CFBundleURLTypes array")?;
    pb("Add :CFBundleURLTypes:0 dict")?;
    pb("Add :CFBundleURLTypes:0:CFBundleURLName string akashic share link")?;
    pb("Add :CFBundleURLTypes:0:CFBundleURLSchemes array")?;
    pb("Add :CFBundleURLTypes:0:CFBundleURLSchemes:0 string akashic")?;
    let _ = pb("Add :LSUIElement bool true");
    // Editing Info.plist invalidates the ad-hoc signature osacompile made.
    let _ = run(
        "codesign",
        &["--force", "--deep", "--sign", "-", &app.to_string_lossy()],
    );
    run(
        "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
        &["-f", &app.to_string_lossy()],
    )?;
    Ok(format!(
        "akashic:// links now open in Terminal (handler: {}). The first click asks macOS for permission to control Terminal.",
        app.display()
    ))
}

#[cfg(target_os = "macos")]
pub fn uninstall_link_handler() -> Result<String> {
    let app = link_handler_path()?;
    if !app.exists() {
        return Ok("no link handler installed".into());
    }
    let _ = run(
        "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
        &["-u", &app.to_string_lossy()],
    );
    std::fs::remove_dir_all(&app)?;
    Ok(format!("removed {}", app.display()))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn desktop_file() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
        .context("no data directory")?;
    Ok(base.join("applications/akashic-links.desktop"))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn install_link_handler(dry_run: bool) -> Result<String> {
    let path = desktop_file()?;
    let bin = exe()?;
    let wrapper = dirs::home_dir()
        .context("no home directory")?
        .join(".akashic/integrations/open-link.sh");
    // The link arrives as "$1" and is passed as one argument; it is never interpreted by a shell.
    let script = format!(
        "#!/bin/sh\nAK={}\nfor t in x-terminal-emulator gnome-terminal konsole xfce4-terminal kitty alacritty xterm; do\n  if command -v \"$t\" >/dev/null 2>&1; then\n    case \"$t\" in\n      gnome-terminal) exec \"$t\" -- \"$AK\" open \"$1\" ;;\n      *) exec \"$t\" -e \"$AK\" open \"$1\" ;;\n    esac\n  fi\ndone\nexec \"$AK\" open \"$1\"\n",
        shell_quote(&bin.to_string_lossy())
    );
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Akashic Links\nNoDisplay=true\nExec=\"{}\" %u\nMimeType=x-scheme-handler/akashic;\n",
        wrapper
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    );
    if dry_run {
        return Ok(format!(
            "would write {} and {}",
            wrapper.display(),
            path.display()
        ));
    }
    std::fs::create_dir_all(wrapper.parent().unwrap_or(std::path::Path::new(".")))?;
    std::fs::write(&wrapper, script)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")))?;
    std::fs::write(&path, entry)?;
    let _ = run(
        "xdg-mime",
        &[
            "default",
            "akashic-links.desktop",
            "x-scheme-handler/akashic",
        ],
    );
    let _ = run(
        "update-desktop-database",
        &[&path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_string_lossy()],
    );
    Ok(format!(
        "akashic:// links now open in a terminal ({})",
        path.display()
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn uninstall_link_handler() -> Result<String> {
    let path = desktop_file()?;
    if path.exists() {
        std::fs::remove_file(&path)?;
        return Ok(format!("removed {}", path.display()));
    }
    Ok("no link handler installed".into())
}

#[cfg(not(unix))]
pub fn install_link_handler(_dry_run: bool) -> Result<String> {
    Ok("link handler not supported on this platform yet; use `akashic open <link>`".into())
}

#[cfg(not(unix))]
pub fn uninstall_link_handler() -> Result<String> {
    Ok("nothing to remove".into())
}

pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-@+=:,".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

// ---------------------------------------------------------------- Claude Code plugin

/// Where the generated local marketplace lives.
pub fn claude_marketplace_dir(akashic_home: &std::path::Path) -> PathBuf {
    akashic_home.join("integrations/claude")
}

/// Write the plugin: a `/akashic:share` command plus a prompt hook that handles it without a
/// model turn. (Bare `/share` is Claude Code's own bug-report command, so the plugin is namespaced.)
pub fn write_claude_plugin(akashic_home: &std::path::Path) -> Result<PathBuf> {
    let root = claude_marketplace_dir(akashic_home);
    let plugin = root.join("plugins/akashic");
    let bin = exe()?;
    let bin_json = serde_json::to_string(&format!(
        "{} hook claude-prompt",
        shell_quote(&bin.to_string_lossy())
    ))?;
    let files: Vec<(PathBuf, String)> = vec![
        (
            root.join(".claude-plugin/marketplace.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "akashic",
                "owner": { "name": "akashic" },
                "plugins": [{
                    "name": "akashic",
                    "source": "./plugins/akashic",
                    "description": "Share this conversation as a link anyone can resume in Claude Code or Codex"
                }]
            }))?,
        ),
        (
            plugin.join(".claude-plugin/plugin.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "akashic",
                "version": env!("CARGO_PKG_VERSION"),
                "description": "Share this conversation as a link anyone can resume in Claude Code or Codex"
            }))?,
        ),
        (
            plugin.join("hooks/hooks.json"),
            format!(
                "{{\n  \"hooks\": {{\n    \"UserPromptSubmit\": [\n      {{ \"hooks\": [ {{ \"type\": \"command\", \"command\": {bin_json}, \"timeout\": 120 }} ] }}\n    ]\n  }}\n}}\n"
            ),
        ),
        (
            plugin.join("commands/share.md"),
            format!(
                "---\ndescription: Share this conversation as a link anyone can resume in Claude Code or Codex\nargument-hint: \"[no-code]\"\ndisable-model-invocation: true\n---\n\
                 <!-- Normally the akashic prompt hook answers /akashic:share directly, with no model turn.\n     This body only runs if that hook is disabled. -->\n\
                 !`{} share ${{CLAUDE_SESSION_ID}} --yes --link-only 2>&1 | tail -n 5`\n\n\
                 Reply with only the akashic:// link from the output above (or the error, if there is no link). Do not run any tools.\n",
                shell_quote(&bin.to_string_lossy())
            ),
        ),
    ];
    for (path, text) in files {
        std::fs::create_dir_all(path.parent().unwrap_or(&root))?;
        std::fs::write(&path, text)?;
    }
    Ok(root)
}

fn claude(args: &[&str]) -> Result<String> {
    let out = Command::new("claude")
        .args(args)
        .output()
        .context("running claude (is Claude Code installed?)")?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        bail!("claude {} failed: {}", args.join(" "), text.trim());
    }
    Ok(text)
}

pub fn install_claude_plugin(akashic_home: &std::path::Path, dry_run: bool) -> Result<String> {
    if dry_run {
        return Ok(format!(
            "would write a Claude Code plugin to {} and install it (claude plugin marketplace add / install akashic@akashic)",
            claude_marketplace_dir(akashic_home).display()
        ));
    }
    let root = write_claude_plugin(akashic_home)?;
    let root_s = root.to_string_lossy().to_string();
    claude(&["plugin", "validate", &root_s])?;
    // Re-running setup refreshes an existing install.
    if claude(&["plugin", "marketplace", "add", &root_s]).is_err() {
        claude(&["plugin", "marketplace", "update", "akashic"])?;
    }
    if claude(&["plugin", "install", "akashic@akashic"]).is_err() {
        claude(&["plugin", "update", "akashic@akashic"])?;
    }
    Ok(
        "Claude Code: type /akashic:share in any session to get a link (restart running sessions to load it)"
            .into(),
    )
}

pub fn uninstall_claude_plugin() -> Result<String> {
    let mut notes = Vec::new();
    match claude(&["plugin", "uninstall", "akashic@akashic"]) {
        Ok(_) => notes.push("removed the Claude Code plugin".to_string()),
        Err(e) => notes.push(format!("plugin: {e}")),
    }
    let _ = claude(&["plugin", "marketplace", "remove", "akashic"]);
    Ok(notes.join("; "))
}

// ---------------------------------------------------------------- Codex plugin

pub fn codex_marketplace_dir(akashic_home: &std::path::Path) -> PathBuf {
    akashic_home.join("integrations/codex")
}

/// Write the Codex plugin: a `share` skill, picked from the `$` menu, plus a prompt hook that
/// answers it without a model turn. Codex runs a hook only after the user approves it, and asks
/// again when any file of the plugin changes, so nothing here may vary between akashic releases
/// without a reason (the version included).
pub fn write_codex_plugin(akashic_home: &std::path::Path) -> Result<PathBuf> {
    const ABOUT: &str =
        "Share this conversation as a link anyone can resume in Claude Code or Codex";
    let root = codex_marketplace_dir(akashic_home);
    let plugin = root.join("plugins/akashic");
    let bin = shell_quote(&exe()?.to_string_lossy());
    let files: Vec<(PathBuf, String)> = vec![
        (
            root.join(".agents/plugins/marketplace.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "akashic",
                "interface": { "displayName": "akashic" },
                "plugins": [{
                    "name": "akashic",
                    "source": { "source": "local", "path": "./plugins/akashic" },
                    "policy": { "installation": "AVAILABLE", "authentication": "ON_INSTALL" },
                    "category": "Productivity"
                }]
            }))?,
        ),
        (
            plugin.join(".codex-plugin/plugin.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "akashic",
                "version": "1.0.0",
                "description": ABOUT,
                "skills": "./skills/",
                "hooks": "./hooks/hooks.json",
                "interface": {
                    "displayName": "akashic",
                    "shortDescription": ABOUT,
                    "developerName": "LunaPrompts",
                    "websiteURL": "https://github.com/luna-prompts/akashic"
                }
            }))?,
        ),
        (
            plugin.join("hooks/hooks.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "hooks": { "UserPromptSubmit": [{ "hooks": [{
                    "type": "command",
                    "command": format!("{bin} hook codex-prompt"),
                    "timeout": 120
                }] }] }
            }))?,
        ),
        (
            plugin.join("skills/share/SKILL.md"),
            format!(
                "---\nname: share\ndescription: {ABOUT}\n---\n\n\
                 Use this only when the user explicitly invoked it. Normally akashic's prompt hook answers\n\
                 it before you see it; you are reading this because that hook is not approved (`/hooks`).\n\n\
                 Run `{bin} share --yes` once. It uploads an encrypted copy of this conversation, so it\n\
                 needs network access outside the sandbox. If the user wrote `no-code`, add `--no-code`.\n\
                 Reply with only the command it printed, unchanged, in a code block. Run nothing else.\n"
            ),
        ),
        (
            // Uploading a conversation must be the user's decision, never the model's.
            plugin.join("skills/share/agents/openai.yaml"),
            format!(
                "interface:\n  display_name: \"share\"\n  short_description: \"{ABOUT}\"\npolicy:\n  allow_implicit_invocation: false\n"
            ),
        ),
    ];
    for (path, text) in files {
        std::fs::create_dir_all(path.parent().unwrap_or(&root))?;
        std::fs::write(&path, text)?;
    }
    Ok(root)
}

fn codex(codex_home: &std::path::Path, args: &[&str]) -> Result<String> {
    let out = Command::new("codex")
        .args(args)
        .env("CODEX_HOME", codex_home)
        .stdin(std::process::Stdio::null())
        .output()
        .context("running codex")?;
    if !out.status.success() {
        bail!(
            "codex {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn install_codex_plugin(
    akashic_home: &std::path::Path,
    codex_home: &std::path::Path,
    dry_run: bool,
) -> Result<String> {
    if which("codex").is_none() {
        return Ok("Codex is not installed; run `akashic setup` again if you add it".into());
    }
    if dry_run {
        return Ok(format!(
            "would write a Codex plugin to {} and install it (codex plugin marketplace add / plugin add akashic@akashic)",
            codex_marketplace_dir(akashic_home).display()
        ));
    }
    if codex(codex_home, &["plugin", "--help"]).is_err() {
        return Ok("Codex: share with !akashic share (this version has no plugins)".into());
    }
    let root = write_codex_plugin(akashic_home)?;
    codex(
        codex_home,
        &["plugin", "marketplace", "add", &root.to_string_lossy()],
    )?;
    codex(codex_home, &["plugin", "add", "akashic@akashic"])?;
    Ok("Codex: type $share in a new session to get a link (approve the akashic hook when Codex asks, once)".into())
}

pub fn uninstall_codex_plugin(codex_home: &std::path::Path) -> Result<String> {
    if which("codex").is_none() {
        return Ok("Codex is not installed".into());
    }
    let note = match codex(codex_home, &["plugin", "remove", "akashic@akashic"]) {
        Ok(_) => "removed the Codex plugin".to_string(),
        Err(e) => format!("plugin: {e}"),
    };
    let _ = codex(codex_home, &["plugin", "marketplace", "remove", "akashic"]);
    Ok(note)
}

// ---------------------------------------------------------------- shell: paste a link, press Enter

const RC_MARKER: &str = "# akashic: open pasted akashic:// links";

/// zsh line-editor hook: when the line is just an akashic link, run `akashic open '<link>'`.
/// `path_dir`: a directory to put on PATH so `akashic` is found in new terminals.
pub fn zsh_snippet(bin: &str, path_dir: Option<&str>) -> String {
    let path_line = path_dir
        .map(|d| {
            let q = shell_quote(d);
            format!(
                "# Make `akashic` available in new terminals.\n[[ \":$PATH:\" == *\":\"{q}\":\"* ]] || export PATH={q}\":$PATH\"\n"
            )
        })
        .unwrap_or_default();
    // Web links: the landing page's address, when it is plain enough to embed in a pattern.
    let web: String = crate::share::transport::link_base()
        .into_iter()
        .chain(
            crate::share::transport::LEGACY_LINK_BASES
                .iter()
                .map(|b| b.to_string()),
        )
        .filter(|b| {
            b.starts_with("https://")
                && b.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-._~/:".contains(c))
        })
        .map(|b| format!(r#" || "$line" == "{b}#"*"#))
        .collect();
    format!(
        r#"{RC_MARKER}
{path_line}_akashic_accept_line() {{
  local line="$BUFFER"
  line="${{line#"${{line%%[![:space:]]*}}"}}"
  line="${{line%"${{line##*[![:space:]]}}"}}"
  line="${{line#[\'\"<]}}"; line="${{line%[\'\">]}}"
  if [[ "$line" == akashic://* || "$line" == ak1.g.*{web} ]] && [[ "$line" != *[[:space:]]* ]]; then
    BUFFER="{bin} open ${{(q)line}}"
  fi
  zle _akashic_prev_accept_line
}}
# Keep whatever accept-line was defined before (other plugins wrap it too); load only once.
if (( ! ${{+widgets[_akashic_prev_accept_line]}} )); then
  zle -A accept-line _akashic_prev_accept_line
  zle -N accept-line _akashic_accept_line
fi
"#
    )
}

fn zsh_files() -> Result<(PathBuf, PathBuf)> {
    let home = dirs::home_dir().context("no home directory")?;
    let zdot = std::env::var_os("ZDOTDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.clone());
    Ok((
        zdot.join(".zshrc"),
        home.join(".akashic/integrations/akashic.zsh"),
    ))
}

pub fn install_shell(dry_run: bool) -> Result<String> {
    let (rc, snippet_path) = zsh_files()?;
    // Show a plain `akashic` on the rewritten line when that is what PATH resolves to.
    let me = exe()?;
    let on_path = std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| d.join("akashic").canonicalize().is_ok_and(|c| c == me))
    });
    let bin = if on_path {
        "akashic".to_string()
    } else {
        shell_quote(&me.to_string_lossy())
    };
    let me_dir = me.parent().map(|d| d.to_string_lossy().to_string());
    let path_dir = if on_path { None } else { me_dir.as_deref() };
    let line = format!(
        "{RC_MARKER}\n[ -f {p} ] && source {p}\n",
        p = shell_quote(&snippet_path.to_string_lossy())
    );
    if dry_run {
        return Ok(format!(
            "would write {} and add to {}:\n{line}",
            snippet_path.display(),
            rc.display()
        ));
    }
    std::fs::create_dir_all(snippet_path.parent().unwrap_or(std::path::Path::new(".")))?;
    std::fs::write(&snippet_path, zsh_snippet(&bin, path_dir))?;
    let current = std::fs::read_to_string(&rc).unwrap_or_default();
    if !current.contains(RC_MARKER) {
        let mut text = current;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
        text.push_str(&line);
        std::fs::write(&rc, text)?;
    }
    Ok(format!(
        "zsh: paste a share link and press Enter to open it (new terminals; or run: source {})",
        rc.display()
    ))
}

pub fn uninstall_shell() -> Result<String> {
    let (rc, snippet_path) = zsh_files()?;
    let _ = std::fs::remove_file(&snippet_path);
    let Ok(text) = std::fs::read_to_string(&rc) else {
        return Ok("no zsh integration found".into());
    };
    if !text.contains(RC_MARKER) {
        return Ok("no zsh integration found".into());
    }
    let mut out = Vec::new();
    let mut skip_next = false;
    for l in text.lines() {
        if l == RC_MARKER {
            skip_next = true;
            if out.last().is_some_and(|p: &&str| p.is_empty()) {
                out.pop();
            }
            continue;
        }
        if skip_next {
            skip_next = false;
            if l.contains("akashic.zsh") {
                continue;
            }
        }
        out.push(l);
    }
    std::fs::write(&rc, out.join("\n") + "\n")?;
    Ok(format!("removed the akashic line from {}", rc.display()))
}

// ---------------------------------------------------------------- doctor

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Ok,
    /// Works without it, but a feature is unavailable.
    Missing,
    Broken,
}

pub struct Check {
    pub health: Health,
    pub name: &'static str,
    pub detail: String,
    /// What to run to fix it.
    pub fix: Option<String>,
}

fn which(cmd: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join(cmd))
            .find(|c| c.is_file())
    })
}

fn quiet_ok(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status.success().then(|| {
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

/// Everything akashic relies on, and how to fix what is missing.
pub fn doctor(cfg: &crate::config::Config) -> Vec<Check> {
    let mut v = Vec::new();
    let mut push = |health, name, detail: String, fix: Option<&str>| {
        v.push(Check {
            health,
            name,
            detail,
            fix: fix.map(str::to_string),
        })
    };
    let me = exe().ok();
    match which("akashic") {
        Some(p) if p.canonicalize().ok() == me => push(
            Health::Ok,
            "akashic",
            format!("{} (v{})", p.display(), env!("CARGO_PKG_VERSION")),
            None,
        ),
        Some(p) => push(
            Health::Broken,
            "akashic",
            format!("PATH finds a different copy at {}", p.display()),
            Some("reinstall, or put the right copy first on PATH"),
        ),
        None => push(
            Health::Broken,
            "akashic",
            "not on PATH".into(),
            Some("add ~/.cargo/bin to PATH (e.g. in ~/.zshrc)"),
        ),
    }
    match crate::store::Store::open(&cfg.db_path()).and_then(|s| s.stats()) {
        Ok(st) => {
            let sessions: i64 = st.sessions_by_source.iter().map(|(_, n)| n).sum();
            push(
                Health::Ok,
                "archive",
                format!(
                    "{sessions} sessions, {} messages in {}",
                    st.messages,
                    cfg.home.display()
                ),
                None,
            )
        }
        Err(e) => push(
            Health::Broken,
            "archive",
            format!("{e:#}"),
            Some("akashic sync"),
        ),
    }
    if crate::service::is_installed() {
        push(
            Health::Ok,
            "background sync",
            "running every 5 minutes".into(),
            None,
        )
    } else {
        push(
            Health::Missing,
            "background sync",
            "not installed: Claude Code deletes transcripts after 30 days".into(),
            Some("akashic setup"),
        )
    }
    match which("claude") {
        None => push(Health::Missing, "Claude Code", "not installed".into(), None),
        Some(_) => {
            let listed = quiet_ok("claude", &["plugin", "list"]).unwrap_or_default();
            let enabled = listed
                .split("❯")
                .find(|b| b.contains("akashic@akashic"))
                .is_some_and(|b| b.contains("enabled"));
            if enabled {
                push(
                    Health::Ok,
                    "Claude Code",
                    "/akashic:share is available".into(),
                    None,
                )
            } else {
                push(
                    Health::Missing,
                    "Claude Code",
                    "the /akashic:share plugin is not enabled".into(),
                    Some("akashic setup"),
                )
            }
        }
    }
    match which("codex") {
        Some(_) => {
            let enabled = quiet_ok("codex", &["plugin", "list"]).is_some_and(|l| {
                l.lines()
                    .any(|l| l.starts_with("akashic@akashic") && l.contains("installed, enabled"))
            });
            if enabled {
                push(
                    Health::Ok,
                    "Codex",
                    "$share is available (if Codex asks, approve the akashic hook)".into(),
                    None,
                )
            } else {
                push(
                    Health::Missing,
                    "Codex",
                    "the $share plugin is not enabled (!akashic share works without it)".into(),
                    Some("akashic setup"),
                )
            }
        }
        None => push(
            Health::Missing,
            "Codex",
            "not installed (optional)".into(),
            None,
        ),
    }
    match (which("gh"), quiet_ok("gh", &["auth", "status"])) {
        (Some(_), Some(_)) => push(
            Health::Ok,
            "GitHub CLI",
            "signed in: sharing by link works".into(),
            None,
        ),
        (Some(_), None) => push(
            Health::Missing,
            "GitHub CLI",
            "not signed in: sharing by link needs it (opening does not)".into(),
            Some("gh auth login"),
        ),
        (None, _) => push(
            Health::Missing,
            "GitHub CLI",
            "not installed: sharing by link needs it (opening does not)".into(),
            Some("brew install gh && gh auth login"),
        ),
    }
    match which("git") {
        Some(_) => push(
            Health::Ok,
            "git",
            "code can travel with shares".into(),
            None,
        ),
        None => push(
            Health::Missing,
            "git",
            "not installed: shares open without code".into(),
            None,
        ),
    }
    #[cfg(target_os = "macos")]
    {
        let app = link_handler_path().ok();
        if app.as_ref().is_some_and(|a| a.exists()) {
            push(
                Health::Ok,
                "links",
                "akashic:// links open in Terminal".into(),
                None,
            )
        } else {
            push(
                Health::Missing,
                "links",
                "akashic:// links are not clickable".into(),
                Some("akashic setup"),
            )
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if desktop_file().is_ok_and(|p| p.exists()) {
            push(
                Health::Ok,
                "links",
                "akashic:// links open in a terminal".into(),
                None,
            )
        } else {
            push(
                Health::Missing,
                "links",
                "akashic:// links are not clickable".into(),
                Some("akashic setup"),
            )
        }
    }
    let shell = std::env::var("SHELL").unwrap_or_default();
    if shell.ends_with("zsh") {
        let installed = zsh_files()
            .ok()
            .and_then(|(rc, _)| std::fs::read_to_string(rc).ok())
            .is_some_and(|t| t.contains(RC_MARKER));
        if installed {
            push(
                Health::Ok,
                "zsh",
                "paste a link and press Enter to open it".into(),
                None,
            )
        } else {
            push(
                Health::Missing,
                "zsh",
                "pasting a bare link does nothing; use `akashic <link>`".into(),
                Some("akashic setup"),
            )
        }
    } else {
        push(
            Health::Missing,
            "shell",
            format!(
                "{} has no paste integration; use `akashic <link>`",
                if shell.is_empty() {
                    "this shell"
                } else {
                    &shell
                }
            ),
            None,
        )
    }
    v
}
