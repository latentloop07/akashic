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
            "would create {} handling akashic:// links:\n{script}",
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
    let q = shell_quote(&bin.to_string_lossy());
    // %u is passed as a separate argument to sh, never interpolated into the script.
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Akashic Links\nNoDisplay=true\n\
         Exec=sh -c 'exec x-terminal-emulator -e {q} open \"$1\"' akashic %u\n\
         MimeType=x-scheme-handler/akashic;\n"
    );
    if dry_run {
        return Ok(format!("would write {}:\n{entry}", path.display()));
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

// ---------------------------------------------------------------- shell: paste a link, press Enter

const RC_MARKER: &str = "# akashic: open pasted akashic:// links";

/// zsh line-editor hook: when the line is just an akashic link, run `akashic open '<link>'`.
pub fn zsh_snippet(bin: &str) -> String {
    format!(
        r#"{RC_MARKER}
_akashic_accept_line() {{
  local line="$BUFFER"
  line="${{line#"${{line%%[![:space:]]*}}"}}"
  line="${{line%"${{line##*[![:space:]]}}"}}"
  line="${{line#[\'\"<]}}"; line="${{line%[\'\">]}}"
  if [[ "$line" == akashic://* || "$line" == ak1.g.* ]] && [[ "$line" != *[[:space:]]* ]]; then
    BUFFER="{bin} open ${{(q)line}}"
  fi
  zle .accept-line
}}
zle -N accept-line _akashic_accept_line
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
    std::fs::write(&snippet_path, zsh_snippet(&bin))?;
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
        "zsh: paste an akashic:// link and press Enter to open it (new terminals; or run: source {})",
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
