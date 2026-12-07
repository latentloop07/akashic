use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand};

mod share_cmd;
mod ui;

use akashic::config::Config;
use akashic::share::Target;
use akashic::share::convert::ReasoningMode;
use akashic::sources::SourceFilter;
use akashic::store::{RANK_CANDIDATES, SearchOrder, Store};
use akashic::sync::{self, SyncReport};
use akashic::util::utc_now;
use akashic::vault::Vault;

/// A lifetime, lossless archive of your Claude Code and Codex conversations.
#[derive(Parser)]
#[command(name = "akashic", version)]
struct Cli {
    /// akashic data directory [env: AKASHIC_HOME] [default: ~/.akashic]
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    /// Claude Code directory [env: CLAUDE_CONFIG_DIR] [default: ~/.claude]
    #[arg(long, global = true)]
    claude_home: Option<PathBuf>,
    /// Codex directory [env: CODEX_HOME] [default: ~/.codex]
    #[arg(long, global = true)]
    codex_home: Option<PathBuf>,
    /// Compress vault files idle for this many days (0 = never) [default: 7]
    #[arg(long, global = true)]
    compress_after_days: Option<u64>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Install and start the background sync.
    Install {
        /// Seconds between syncs.
        #[arg(long, default_value_t = 300)]
        interval: u64,
        /// Print what would be installed without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Stop and remove the background sync.
    Uninstall,
    /// Show whether the background sync is running and its recent log.
    Status,
}

#[derive(Subcommand)]
enum Command {
    /// Copy new conversation data into the vault and update the index.
    Sync {
        #[arg(long, value_enum, default_value_t = SourceFilter::All)]
        source: SourceFilter,
        #[arg(long)]
        json: bool,
        /// Print only when something changed or failed (for background runs).
        #[arg(long)]
        quiet: bool,
    },
    /// Run `sync` in the background on a timer (launchd on macOS, systemd on Linux).
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Keep syncing on an interval (foreground).
    Watch {
        /// Seconds between syncs.
        #[arg(long, default_value_t = 60)]
        interval: u64,
    },
    /// List sessions, newest first.
    Sessions {
        #[arg(long, value_enum, default_value_t = SourceFilter::All)]
        source: SourceFilter,
        #[arg(long, short, default_value_t = 20)]
        limit: i64,
        #[arg(long)]
        json: bool,
    },
    /// Print one session's conversation.
    Show {
        /// Session id, native id, or a unique prefix of either.
        id: String,
        /// Only these kinds (comma-separated): text,thinking,tool_call,tool_result,summary,meta,system,image
        #[arg(long, value_delimiter = ',')]
        kinds: Vec<String>,
        /// Do not truncate long messages.
        #[arg(long)]
        full: bool,
    },
    /// Print the original raw JSON line behind one message, straight from the vault.
    Raw {
        /// Session id or unique prefix.
        id: String,
        /// Message seq (as shown by `show` and `search`).
        seq: i64,
    },
    /// Full-text search across every archived conversation.
    Search {
        query: String,
        #[arg(long, value_enum, default_value_t = SourceFilter::All)]
        source: SourceFilter,
        #[arg(long, short, default_value_t = 20)]
        limit: i64,
        /// Newest first instead of best match.
        #[arg(long, conflicts_with = "exhaustive")]
        recent: bool,
        /// Rank every match, not just the newest 20,000 (slower for very common terms).
        #[arg(long)]
        exhaustive: bool,
        #[arg(long)]
        json: bool,
    },
    /// Export a session in the normalized schema as JSONL (session line, then one line per message).
    Export { id: String },
    /// Archive totals, including history that survives only in the vault.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Rebuild the index from the vault without reading any source files.
    Reindex,
    /// Compact the search index and database (run occasionally after large syncs).
    Optimize,
    /// Re-hash every vault file and compare with its recorded SHA-256 (detects disk corruption).
    Verify {
        #[arg(long)]
        json: bool,
    },
    /// Share a session as an encrypted code that opens in Claude Code or Codex, on any machine.
    Share {
        /// Session id or prefix [default: the newest session started in this directory]
        id: Option<String>,
        /// Write an encrypted file instead of uploading; prints the key to open it
        #[arg(long)]
        file: Option<PathBuf>,
        /// Leave the code (commit, unpushed commits, uncommitted changes) out
        #[arg(long)]
        no_code: bool,
        /// Do not scrub secrets before sharing (not recommended)
        #[arg(long)]
        no_redact: bool,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
        /// Print only the link on stdout (details go to stderr)
        #[arg(long)]
        link_only: bool,
    },
    /// Open a share code, a share file, or one of your own sessions, in the harness you choose.
    Open {
        /// A share code (ak1...), a share file, or a local session id
        what: String,
        /// Where to open it [default: ask]
        #[arg(long = "in", value_enum)]
        target: Option<Target>,
        /// Key for an encrypted share file
        #[arg(long)]
        key: Option<String>,
        /// Directory to put the code in (or run in) [default: a matching repo here, else a new clone here]
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Do not restore the shared code; run in --dir or the current directory
        #[arg(long)]
        no_code: bool,
        /// How to carry reasoning into a different harness
        #[arg(long, value_enum, default_value_t)]
        reasoning: ReasoningMode,
        /// Review and apply the sharer's permission rules
        #[arg(long)]
        apply_permissions: bool,
        /// Only write the session; print the command that resumes it
        #[arg(long)]
        no_launch: bool,
        /// With --in view: print everything, untruncated
        #[arg(long)]
        full: bool,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
        /// Tool output longer than this (bytes) is kept in a file, with head and tail inline
        #[arg(long, default_value_t = 24 * 1024)]
        max_inline: usize,
    },
    /// Add /akashic:share to Claude Code and $share to Codex, and make akashic:// links open in a terminal.
    Setup {
        /// Remove what setup added
        #[arg(long)]
        uninstall: bool,
        /// Show what would change
        #[arg(long)]
        dry_run: bool,
        /// Skip the Claude Code plugin
        #[arg(long)]
        no_claude: bool,
        /// Skip the Codex plugin
        #[arg(long)]
        no_codex: bool,
        /// Skip the akashic:// link handler
        #[arg(long)]
        no_links: bool,
        /// Skip the zsh integration (paste a link, press Enter)
        #[arg(long)]
        no_shell: bool,
        /// Skip the background sync
        #[arg(long)]
        no_service: bool,
        /// Don't archive existing history first; the background service does it shortly after
        #[arg(long, hide = true)]
        quick: bool,
    },
    /// Check that everything akashic relies on is in place, and how to fix what is not.
    Doctor,
    /// Update akashic to the latest release (same as re-running the installer).
    Update,
    /// Entry points for agent hooks (used by the plugins `setup` installs).
    #[command(hide = true)]
    Hook {
        /// `claude-prompt` or `codex-prompt`
        kind: String,
    },
    /// Revoke a share you created, so its code stops working.
    Unshare {
        /// The share code, or the id `akashic share` printed
        code: String,
    },
}

fn main() {
    if let Err(e) = run() {
        ui::fail(&format!("{e:#}"));
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // `akashic <link>` (a pasted share link) means `akashic open <link>`.
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(first) = args.get(1).and_then(|a| a.to_str())
        && akashic::share::transport::ShareCode::looks_like(first)
    {
        args.insert(1, "open".into());
    }
    let cli = Cli::parse_from(args);
    let cfg = Config::resolve(
        cli.home,
        cli.claude_home,
        cli.codex_home,
        cli.compress_after_days,
    )?;
    let source_name = |f: SourceFilter| match f {
        SourceFilter::All => None,
        SourceFilter::Claude => Some("claude"),
        SourceFilter::Codex => Some("codex"),
    };

    match cli.command {
        Command::Share {
            id,
            file,
            no_code,
            no_redact,
            yes,
            link_only,
        } => share_cmd::share(
            &cfg,
            share_cmd::ShareArgs {
                id,
                file,
                no_code,
                no_redact,
                yes,
                link_only,
            },
        )?,
        Command::Open {
            what,
            target,
            key,
            dir,
            no_code,
            reasoning,
            apply_permissions,
            no_launch,
            full,
            yes,
            max_inline,
        } => share_cmd::open(
            &cfg,
            share_cmd::OpenArgs {
                what,
                target,
                key,
                dir,
                no_code,
                reasoning,
                apply_permissions,
                no_launch,
                full,
                yes,
                max_inline,
            },
        )?,
        Command::Unshare { code } => share_cmd::unshare(&code)?,
        Command::Setup {
            uninstall,
            dry_run,
            no_claude,
            no_codex,
            no_links,
            no_shell,
            no_service,
            quick,
        } => {
            use akashic::setup;
            ui::brand(if uninstall {
                "Removing integrations"
            } else {
                "Setting up"
            });
            let mut steps: Vec<(&str, Result<String>)> = Vec::new();
            if !no_service {
                steps.push((
                    "background sync",
                    if uninstall {
                        akashic::service::uninstall()
                    } else if dry_run {
                        Ok("would install the background sync (every 5 minutes)".into())
                    } else {
                        let first = if quick {
                            Ok(())
                        } else {
                            sync::sync(&cfg, SourceFilter::All).map(|_| ())
                        };
                        match first.and_then(|_| akashic::service::install(&cfg, 300, false)) {
                            Ok(_) => Ok("Background sync: archiving every 5 minutes".into()),
                            // Not fatal: containers and minimal Linux installs have no user
                            // service manager. Everything else still works.
                            Err(e) => {
                                ui::warn(&format!(
                                    "Background sync unavailable here ({e:#}); run `akashic sync` regularly or keep `akashic watch` running"
                                ));
                                Ok("Archive created".into())
                            }
                        }
                    },
                ));
            }
            if !no_claude {
                steps.push((
                    "Claude Code",
                    if uninstall {
                        setup::uninstall_claude_plugin()
                    } else if which_on_path("claude") || dry_run {
                        setup::install_claude_plugin(&cfg.home, dry_run)
                    } else {
                        Ok("Claude Code not installed; skipped its plugin".into())
                    },
                ));
            }
            // Codex asks the user to review a new hook at its next start. Someone opening their first
            // share (`--quick`) should land in the conversation, not in that question.
            if !no_codex && !quick {
                steps.push((
                    "Codex",
                    if uninstall {
                        setup::uninstall_codex_plugin(&cfg.codex_home)
                    } else {
                        setup::install_codex_plugin(&cfg.home, &cfg.codex_home, dry_run)
                    },
                ));
            }
            if !no_links {
                steps.push((
                    "links",
                    if uninstall {
                        setup::uninstall_link_handler()
                    } else {
                        setup::install_link_handler(dry_run)
                    },
                ));
            }
            if !no_shell {
                steps.push((
                    "shell",
                    if uninstall {
                        setup::uninstall_shell()
                    } else {
                        setup::install_shell(dry_run)
                    },
                ));
            }
            let mut failed = false;
            for (name, r) in steps {
                match r {
                    Ok(msg) => ui::ok(&msg),
                    Err(e) => {
                        failed = true;
                        ui::fail(&format!("{name}: {e:#}"))
                    }
                }
            }
            eprintln!();
            if failed {
                std::process::exit(1);
            }
            if !uninstall && !dry_run {
                ui::note("Check everything any time with: akashic doctor");
                eprintln!();
            }
        }
        Command::Update => {
            let url = format!("{}install", akashic::share::transport::DEFAULT_LINK_BASE);
            let status = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("curl -fsSL '{url}' | sh"))
                .status()
                .map_err(|e| anyhow::anyhow!("running the installer: {e}"))?;
            if !status.success() {
                anyhow::bail!("the update did not finish (installer: {url})");
            }
        }
        Command::Doctor => {
            use akashic::setup::{self, Health};
            ui::header("doctor");
            let checks = setup::doctor(&cfg);
            let width = checks.iter().map(|c| c.name.len()).max().unwrap_or(10);
            for c in &checks {
                let mark = match c.health {
                    Health::Ok => ui::green("✓"),
                    Health::Missing => ui::yellow("○"),
                    Health::Broken => ui::red("✗"),
                };
                eprintln!("  {mark} {:<width$}  {}", c.name, ui::dim(&c.detail));
                if let Some(fix) = &c.fix {
                    eprintln!("    {:<width$}  → {}", "", ui::accent(fix));
                }
            }
            eprintln!();
            if checks.iter().any(|c| c.health == Health::Broken) {
                std::process::exit(1);
            }
        }
        Command::Hook { kind } => match kind.as_str() {
            "claude-prompt" => share_cmd::prompt_hook(&cfg, false)?,
            "codex-prompt" => share_cmd::prompt_hook(&cfg, true)?,
            other => anyhow::bail!("unknown hook {other}"),
        },
        Command::Sync {
            source,
            json,
            quiet,
        } => {
            let report = sync::sync(&cfg, source)?;
            let changed = report.new_files
                + report.appended
                + report.rotated
                + report.relocated
                + report.compressed_files
                > 0;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if !quiet || changed || !report.errors.is_empty() {
                print_report(&report);
            }
            if !report.errors.is_empty() {
                std::process::exit(2);
            }
        }
        Command::Service { action } => {
            let out = match action {
                ServiceAction::Install { interval, dry_run } => {
                    akashic::service::install(&cfg, interval.max(30), dry_run)?
                }
                ServiceAction::Uninstall => akashic::service::uninstall()?,
                ServiceAction::Status => akashic::service::status(&cfg)?,
            };
            println!("{out}");
        }
        Command::Watch { interval } => loop {
            match sync::sync(&cfg, SourceFilter::All) {
                Ok(r)
                    if r.new_files + r.appended + r.rotated + r.relocated > 0
                        || !r.errors.is_empty() =>
                {
                    print_report(&r)
                }
                Ok(_) => {}
                Err(e) => eprintln!("sync failed: {e:#}"),
            }
            std::thread::sleep(Duration::from_secs(interval.max(5)));
        },
        Command::Sessions {
            source,
            limit,
            json,
        } => {
            let store = Store::open(&cfg.db_path())?;
            let rows = store.list_sessions(source_name(source), limit)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
                return Ok(());
            }
            if rows.is_empty() {
                println!("no sessions archived yet; run `akashic sync`");
                return Ok(());
            }
            let width = rows
                .iter()
                .map(|r| r.session.id.len())
                .max()
                .unwrap_or(0)
                .min(60);
            for r in rows {
                let s = &r.session;
                let when = s
                    .updated_at
                    .as_deref()
                    .or(s.started_at.as_deref())
                    .unwrap_or("-");
                let label = s.title.as_deref().or(s.cwd.as_deref()).unwrap_or("");
                println!(
                    "{:<width$}  {:<19}  {:>6}  {}",
                    s.id,
                    when.get(..19).unwrap_or(when),
                    r.message_count,
                    one_line(label, 70)
                );
            }
        }
        Command::Show { id, kinds, full } => {
            let store = Store::open(&cfg.db_path())?;
            let row = store.find_session(&id)?;
            let s = &row.session;
            let mut out = std::io::stdout().lock();
            writeln!(out, "# {}", s.title.as_deref().unwrap_or(&s.id))?;
            writeln!(
                out,
                "id: {}  model: {}  version: {}",
                s.id,
                s.model.as_deref().unwrap_or("-"),
                s.tool_version.as_deref().unwrap_or("-")
            )?;
            writeln!(
                out,
                "cwd: {}  branch: {}{}",
                s.cwd.as_deref().unwrap_or("-"),
                s.git_branch.as_deref().unwrap_or("-"),
                s.git_commit
                    .as_deref()
                    .map(|c| format!("  commit: {c}"))
                    .unwrap_or_default()
            )?;
            if let Some(p) = &s.parent_id {
                writeln!(out, "parent: {p}")?;
            }
            writeln!(
                out,
                "{} .. {}\n",
                s.started_at.as_deref().unwrap_or("?"),
                s.updated_at.as_deref().unwrap_or("?")
            )?;
            for m in store.messages(&s.id)? {
                if !kinds.is_empty() && !kinds.iter().any(|k| k == &m.kind) {
                    continue;
                }
                let tool = m
                    .tool_name
                    .as_deref()
                    .map(|t| format!(" {t}"))
                    .unwrap_or_default();
                let text = if full {
                    m.text.clone()
                } else {
                    truncate(&m.text, 1200)
                };
                writeln!(
                    out,
                    "── [{}] {} {}{} {}",
                    m.seq,
                    m.role,
                    m.kind,
                    tool,
                    m.ts.as_deref().unwrap_or("")
                )?;
                writeln!(out, "{text}\n")?;
            }
        }
        Command::Raw { id, seq } => {
            let store = Store::open(&cfg.db_path())?;
            let row = store.find_session(&id)?;
            let (key, offset) = store.raw_location(&row.session.id, seq)?;
            let vault = Vault::open(cfg.vault_dir())?;
            let mut line = Vec::new();
            vault
                .reader_at(&key, offset)?
                .read_until(b'\n', &mut line)?;
            std::io::stdout().write_all(&line)?;
        }
        Command::Search {
            query,
            source,
            limit,
            recent,
            exhaustive,
            json,
        } => {
            let store = Store::open(&cfg.db_path())?;
            let order = if recent {
                SearchOrder::Recent
            } else if exhaustive {
                SearchOrder::Relevance { candidates: None }
            } else {
                SearchOrder::Relevance {
                    candidates: Some(RANK_CANDIDATES),
                }
            };
            let hits = store.search_with(&query, source_name(source), limit, order)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&hits)?);
                return Ok(());
            }
            if hits.is_empty() {
                println!("no matches");
            }
            for h in hits {
                let when = h.ts.as_deref().unwrap_or("");
                println!(
                    "{}  #{}  {} {}  {}",
                    h.session_id,
                    h.seq,
                    h.role,
                    h.kind,
                    when.get(..10).unwrap_or(when)
                );
                println!(
                    "    {}\n",
                    h.snippet.split_whitespace().collect::<Vec<_>>().join(" ")
                );
            }
        }
        Command::Export { id } => {
            let store = Store::open(&cfg.db_path())?;
            let row = store.find_session(&id)?;
            let mut out = std::io::BufWriter::new(std::io::stdout().lock());
            writeln!(
                out,
                "{}",
                serde_json::to_string(&serde_json::json!({ "type": "session", "session": row }))?
            )?;
            for m in store.messages(&row.session.id)? {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string(&serde_json::json!({ "type": "message", "message": m }))?
                )?;
            }
        }
        Command::Status { json } => {
            let store = Store::open(&cfg.db_path())?;
            let st = store.stats()?;
            let (disk, versions) = Vault::open(cfg.vault_dir())?.disk_usage();
            let index = std::fs::metadata(cfg.db_path())
                .map(|m| m.len())
                .unwrap_or(0);
            if json {
                let mut v = serde_json::to_value(&st)?;
                v["vault_disk_bytes"] = disk.into();
                v["kept_old_versions"] = versions.into();
                v["index_bytes"] = index.into();
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("vault:     {}", cfg.vault_dir().display());
            for (source, n) in &st.sessions_by_source {
                println!("sessions:  {n} from {source}");
            }
            println!("messages:  {}", st.messages);
            println!(
                "archived:  {} files, {} of conversation data, {} on disk, {} old versions kept",
                st.raw_files,
                human(st.archived_bytes as u64),
                human(disk),
                versions
            );
            println!("index:     {}", human(index));
            println!(
                "preserved: {} files survive only in the vault (source deleted or moved)",
                st.preserved_only_in_vault
            );
            println!(
                "range:     {} .. {}",
                st.oldest.as_deref().unwrap_or("-"),
                st.newest.as_deref().unwrap_or("-")
            );
        }
        Command::Reindex => print_report(&sync::reindex(&cfg)?),
        Command::Verify { json } => {
            let r = sync::verify(&cfg)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!(
                    "verified {} files ({}): {} corrupt, {} missing",
                    r.checked,
                    human(r.bytes),
                    r.corrupt.len(),
                    r.missing.len()
                );
                for k in &r.corrupt {
                    println!("corrupt: {k}");
                }
                for k in &r.missing {
                    println!("missing: {k}");
                }
            }
            if !r.corrupt.is_empty() || !r.missing.is_empty() {
                std::process::exit(3);
            }
        }
        Command::Optimize => {
            sync::optimize(&cfg)?;
            let index = std::fs::metadata(cfg.db_path())
                .map(|m| m.len())
                .unwrap_or(0);
            println!("index optimized: {}", human(index));
        }
    }
    Ok(())
}

fn which_on_path(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

fn print_report(r: &SyncReport) {
    print!("{} ", utc_now());
    println!(
        "scanned {} files: {} new, {} appended, {} rewritten (old copy kept), {} relocated, {} unchanged; \
         indexed {} messages in {} sessions ({:.2}s)",
        r.scanned,
        r.new_files,
        r.appended,
        r.rotated,
        r.relocated,
        r.unchanged,
        r.messages_indexed,
        r.sessions_indexed,
        r.elapsed_ms as f64 / 1000.0
    );
    if r.compressed_files > 0 {
        println!(
            "compressed {} idle files, saved {}",
            r.compressed_files,
            human(r.compressed_bytes_saved)
        );
    }
    if r.bad_lines > 0 {
        println!(
            "skipped {} unparseable lines (kept in the vault)",
            r.bad_lines
        );
    }
    for e in &r.errors {
        eprintln!("error: {e}");
    }
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!(
        "{cut}… [{} more chars, use --full]",
        s.chars().count() - max
    )
}

fn one_line(s: &str, max: usize) -> String {
    truncate(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}
