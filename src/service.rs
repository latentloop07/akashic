//! Background capture: run `akashic sync` on a timer so history is archived before any source
//! tool deletes it (Claude Code: 30 days by default).
//!
//! - macOS: a per-user launchd agent (`~/Library/LaunchAgents/dev.akashic.sync.plist`).
//! - Linux: a systemd user timer (`~/.config/systemd/user/akashic-sync.{service,timer}`).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::Config;

const LABEL: &str = "dev.akashic.sync";

/// The command the service runs: this binary with the current configuration pinned explicitly,
/// so the service does not depend on environment variables.
fn sync_args(exe: &Path, cfg: &Config) -> Vec<String> {
    let mut args = vec![
        exe.display().to_string(),
        "--home".into(),
        cfg.home.display().to_string(),
        "--claude-home".into(),
        cfg.claude_home.display().to_string(),
        "--codex-home".into(),
        cfg.codex_home.display().to_string(),
    ];
    let days = cfg.compress_after.map_or(0, |d| d.as_secs() / 86_400);
    args.extend([
        "--compress-after-days".into(),
        days.to_string(),
        "sync".into(),
        "--quiet".into(),
    ]);
    args
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn launchd_plist(exe: &Path, cfg: &Config, interval_secs: u64) -> String {
    let args: String = sync_args(exe, cfg)
        .iter()
        .map(|a| format!("        <string>{}</string>\n", xml_escape(a)))
        .collect();
    let log = xml_escape(&cfg.home.join("sync.log").display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
{args}    </array>
    <key>StartInterval</key>
    <integer>{interval_secs}</integer>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Background</string>
    <key>LowPriorityIO</key>
    <true/>
    <key>Nice</key>
    <integer>10</integer>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#
    )
}

pub fn systemd_units(exe: &Path, cfg: &Config, interval_secs: u64) -> (String, String) {
    let quote = |a: &String| {
        if a.chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\\')
        {
            format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            a.clone()
        }
    };
    let exec: Vec<String> = sync_args(exe, cfg).iter().map(quote).collect();
    let service = format!(
        "[Unit]\nDescription=akashic: archive AI coding-agent conversations\n\n\
         [Service]\nType=oneshot\nExecStart={}\nNice=10\nIOSchedulingClass=idle\n",
        exec.join(" ")
    );
    let timer = format!(
        "[Unit]\nDescription=Run akashic sync periodically\n\n\
         [Timer]\nOnBootSec=2min\nOnUnitActiveSec={interval_secs}s\nPersistent=true\n\n\
         [Install]\nWantedBy=timers.target\n"
    );
    (service, timer)
}

fn user_home() -> Result<PathBuf> {
    dirs::home_dir().context("cannot determine the user's home directory")
}

fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    if !out.status.success() {
        bail!(
            "{cmd:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Install (or reinstall) and start the service. With `dry_run`, only return what would be written.
pub fn install(cfg: &Config, interval_secs: u64, dry_run: bool) -> Result<String> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let mut notes = String::new();
    if exe.components().any(|c| c.as_os_str() == "target") {
        notes.push_str(&format!(
            "warning: {} looks like a build directory; install with `cargo install --path .` so the \
             service keeps working after a rebuild or `cargo clean`.\n",
            exe.display()
        ));
    }
    if cfg!(target_os = "macos") {
        let plist = launchd_plist(&exe, cfg, interval_secs);
        let path = user_home()?.join(format!("Library/LaunchAgents/{LABEL}.plist"));
        if dry_run {
            return Ok(format!("{notes}would write {}:\n{plist}", path.display()));
        }
        std::fs::create_dir_all(path.parent().expect("has parent"))?;
        std::fs::create_dir_all(&cfg.home)?;
        std::fs::write(&path, plist)?;
        let domain = format!("gui/{}", unsafe { libc::getuid() });
        let _ = run(Command::new("launchctl").args(["bootout", &format!("{domain}/{LABEL}")]));
        run(Command::new("launchctl").args(["bootstrap", &domain, &path.display().to_string()]))?;
        Ok(format!(
            "{notes}installed {} (every {interval_secs}s); log: {}",
            path.display(),
            cfg.home.join("sync.log").display()
        ))
    } else if cfg!(target_os = "linux") {
        let (service, timer) = systemd_units(&exe, cfg, interval_secs);
        let dir = user_home()?.join(".config/systemd/user");
        if dry_run {
            return Ok(format!(
                "{notes}would write {0}/akashic-sync.service:\n{service}\nand {0}/akashic-sync.timer:\n{timer}",
                dir.display()
            ));
        }
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("akashic-sync.service"), service)?;
        std::fs::write(dir.join("akashic-sync.timer"), timer)?;
        run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
        run(Command::new("systemctl").args(["--user", "enable", "--now", "akashic-sync.timer"]))?;
        Ok(format!(
            "{notes}installed systemd user timer akashic-sync.timer (every {interval_secs}s)"
        ))
    } else {
        bail!("background service is supported on macOS and Linux; run `akashic watch` instead")
    }
}

pub fn uninstall() -> Result<String> {
    if cfg!(target_os = "macos") {
        let path = user_home()?.join(format!("Library/LaunchAgents/{LABEL}.plist"));
        let domain = format!("gui/{}", unsafe { libc::getuid() });
        let _ = run(Command::new("launchctl").args(["bootout", &format!("{domain}/{LABEL}")]));
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(format!("removed {}", path.display()))
    } else if cfg!(target_os = "linux") {
        let _ = run(Command::new("systemctl").args([
            "--user",
            "disable",
            "--now",
            "akashic-sync.timer",
        ]));
        let dir = user_home()?.join(".config/systemd/user");
        for unit in ["akashic-sync.service", "akashic-sync.timer"] {
            let _ = std::fs::remove_file(dir.join(unit));
        }
        let _ = run(Command::new("systemctl").args(["--user", "daemon-reload"]));
        Ok("removed systemd user timer akashic-sync.timer".into())
    } else {
        bail!("background service is supported on macOS and Linux")
    }
}

pub fn status(cfg: &Config) -> Result<String> {
    let state = if cfg!(target_os = "macos") {
        let domain = format!("gui/{}/{LABEL}", unsafe { libc::getuid() });
        match run(Command::new("launchctl").args(["print", &domain])) {
            // `launchctl print` repeats `state =` for nested sections; keep the first of each.
            Ok(out) => {
                let mut seen = std::collections::HashSet::new();
                out.lines()
                    .map(str::trim)
                    .filter(|l| {
                        ["state =", "last exit code", "run interval", "runs ="]
                            .into_iter()
                            .find(|p| l.starts_with(p))
                            .is_some_and(|p| seen.insert(p))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            Err(_) => "not installed".into(),
        }
    } else if cfg!(target_os = "linux") {
        run(Command::new("systemctl").args([
            "--user",
            "status",
            "akashic-sync.timer",
            "--no-pager",
        ]))
        .unwrap_or_else(|_| "not installed".into())
    } else {
        "unsupported platform".into()
    };
    let log = cfg.home.join("sync.log");
    let tail = std::fs::read_to_string(&log)
        .map(|s| {
            s.lines()
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    Ok(format!("{state}\nlog ({}):\n{tail}", log.display()))
}

/// Whether the background sync is registered with the OS.
pub fn is_installed() -> bool {
    if cfg!(target_os = "macos") {
        let domain = format!("gui/{}/{LABEL}", unsafe { libc::getuid() });
        run(Command::new("launchctl").args(["print", &domain])).is_ok()
    } else if cfg!(target_os = "linux") {
        run(Command::new("systemctl").args(["--user", "is-enabled", "akashic-sync.timer"])).is_ok()
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn cfg() -> Config {
        Config {
            home: "/Users/a b/.akashic".into(),
            claude_home: "/Users/a b/.claude".into(),
            codex_home: "/Users/a&b/.codex".into(),
            compress_after: Some(Duration::from_secs(7 * 86_400)),
        }
    }

    #[test]
    fn plist_pins_paths_and_escapes() {
        let p = launchd_plist(Path::new("/usr/local/bin/akashic"), &cfg(), 300);
        assert!(p.contains("<string>/Users/a&amp;b/.codex</string>"));
        assert!(p.contains("<integer>300</integer>"));
        assert!(p.contains("<string>--compress-after-days</string>\n        <string>7</string>"));
        assert!(p.contains("<string>--quiet</string>"));
    }

    #[test]
    fn systemd_quotes_spaces() {
        let (service, timer) = systemd_units(Path::new("/usr/bin/akashic"), &cfg(), 600);
        assert!(service.contains("--home \"/Users/a b/.akashic\""));
        assert!(timer.contains("OnUnitActiveSec=600s"));
    }
}
