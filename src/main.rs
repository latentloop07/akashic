use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand};

use agentlog::config::Config;
use agentlog::sources::SourceFilter;
use agentlog::store::{RANK_CANDIDATES, SearchOrder, Store};
use agentlog::sync::{self, SyncReport};
use agentlog::vault::Vault;

/// A lifetime, lossless archive of your Claude Code and Codex conversations.
#[derive(Parser)]
#[command(name = "agentlog", version)]
struct Cli {
    /// agentlog data directory [env: AGENTLOG_HOME] [default: ~/.agentlog]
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
}

fn main() -> Result<()> {
    let cli = Cli::parse();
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
                    agentlog::service::install(&cfg, interval.max(30), dry_run)?
                }
                ServiceAction::Uninstall => agentlog::service::uninstall()?,
                ServiceAction::Status => agentlog::service::status(&cfg)?,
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
                println!("no sessions archived yet; run `agentlog sync`");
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

/// Current UTC time as `YYYY-MM-DDTHH:MM:SSZ` (for log lines).
fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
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
