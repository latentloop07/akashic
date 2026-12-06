//! Sync pipeline: discover -> mirror into the vault -> parse what changed -> index.
//!
//! Workers (one per core) mirror and parse files in parallel and stream events to a single
//! writer thread that owns the SQLite connection and commits in batches. Appended files are
//! parsed from where the previous sync stopped; rewritten files are re-parsed from scratch.
//! A lock file ensures only one sync runs at a time.

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};

use crate::config::Config;
use crate::model::{Cursor, PARSER_VERSION, Session};
use crate::sources::{
    self, Discovered, FileKind, SourceFilter, claude, drive, new_parser, tail_sha,
};
use crate::store::{Packed, RawFile, SessionState, Store, pack};
use crate::vault::{MirrorOutcome, Vault};

/// Messages per event sent to the writer.
const BATCH: usize = 1000;
/// Events buffered between workers and the writer (bounds memory).
const CHANNEL: usize = 16;
/// Commit at least this often.
const COMMIT_EVERY_ROWS: usize = 50_000;
const COMMIT_EVERY: Duration = Duration::from_secs(2);

#[derive(Debug, Default, serde::Serialize)]
pub struct SyncReport {
    pub scanned: usize,
    pub unchanged: usize,
    pub new_files: usize,
    pub appended: usize,
    /// Sources rewritten in place; the old copy was kept as a numbered version.
    pub rotated: usize,
    /// Same content found at a new path (archived or compressed by the source tool).
    pub relocated: usize,
    pub sessions_indexed: usize,
    pub messages_indexed: usize,
    pub bad_lines: usize,
    pub compressed_files: usize,
    pub compressed_bytes_saved: u64,
    pub elapsed_ms: u128,
    pub errors: Vec<String>,
}

enum Event {
    Raw(RawFile),
    Mirrored {
        outcome: MirrorOutcome,
        relocated: bool,
    },
    Begin {
        key: String,
        session: Session,
        start_seq: i64,
    },
    Messages {
        key: String,
        messages: Vec<Packed>,
    },
    Done {
        key: String,
        session: Session,
        cursor: Cursor,
        bad_lines: usize,
    },
    Error(String),
}

struct Work {
    key: String,
    kind: FileKind,
    found: Option<Discovered>,
    stat: Option<(String, i64, i64)>,
    prev: Option<RawFile>,
    state: Option<SessionState>,
    mirror: bool,
    force_full: bool,
}

pub fn sync(cfg: &Config, filter: SourceFilter) -> Result<SyncReport> {
    let lock = acquire_lock(cfg)?;
    sync_locked(cfg, filter, lock)
}

/// Sync, but give up waiting for another sync after `wait`. Returns `None` if it gave up (the
/// archive is then only as fresh as the other sync makes it).
pub fn sync_within(
    cfg: &Config,
    filter: SourceFilter,
    wait: Duration,
) -> Result<Option<SyncReport>> {
    fs::create_dir_all(&cfg.home)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cfg.home.join("sync.lock"))?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return sync_locked(cfg, filter, file).map(Some),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200))
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

fn sync_locked(cfg: &Config, filter: SourceFilter, _lock: File) -> Result<SyncReport> {
    let started = Instant::now();
    let store = Store::open(&cfg.db_path())?;
    let vault = Vault::open(cfg.vault_dir())?;
    let raw = store.raw_files_by_key()?;
    let states = store.session_states()?;
    let mut report = SyncReport::default();

    let mut work = Vec::new();
    let mut seen = HashSet::new();
    for found in sources::discover(cfg, filter) {
        report.scanned += 1;
        seen.insert(found.logical_key.clone());
        let meta = match fs::metadata(&found.src_path) {
            Ok(m) => m,
            // Deleted between discovery and now: the vault copy (if any) is untouched.
            Err(e) => {
                report
                    .errors
                    .push(format!("{}: {e}", found.src_path.display()));
                continue;
            }
        };
        let size = meta.len() as i64;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        let src = found.src_path.to_string_lossy().into_owned();
        let prev = raw.get(&found.logical_key).cloned();
        let state = states.get(&found.logical_key).cloned();

        let stat_same = prev
            .as_ref()
            .is_some_and(|p| p.src_path == src && p.src_size == size && p.src_mtime == mtime);
        let index_current = !found.kind.is_parsed()
            || state.as_ref().is_some_and(|s| {
                s.parser_version == PARSER_VERSION
                    && s.cursor.as_ref().map(|c| c.vault_sha.as_str())
                        == prev.as_ref().map(|p| p.sha256.as_str())
            });
        if stat_same && index_current {
            report.unchanged += 1;
            continue;
        }
        if stat_same {
            report.unchanged += 1;
        }
        work.push(Work {
            key: found.logical_key.clone(),
            kind: found.kind,
            stat: Some((src, size, mtime)),
            found: Some(found),
            prev,
            state,
            mirror: !stat_same,
            force_full: false,
        });
    }

    // History whose source is gone lives only in the vault. After an upgrade changes the parser,
    // re-parse it from the vault so old sessions get the same treatment as new ones.
    for (key, st) in &states {
        if seen.contains(key) || st.parser_version == PARSER_VERSION {
            continue;
        }
        let Some(prev) = raw.get(key) else { continue };
        if !filter.includes(&prev.source) || vault.locate(key).is_none() {
            continue;
        }
        work.push(Work {
            key: key.clone(),
            kind: FileKind::parse_str(&prev.kind),
            found: None,
            stat: None,
            prev: Some(prev.clone()),
            state: None,
            mirror: false,
            force_full: true,
        });
    }

    let mut report = run(cfg, store, &vault, work, report)?;
    report.elapsed_ms = started.elapsed().as_millis();
    Ok(report)
}

/// Rebuild the whole index from the vault alone (no source file is read).
pub fn reindex(cfg: &Config) -> Result<SyncReport> {
    let _lock = acquire_lock(cfg)?;
    let started = Instant::now();
    let store = Store::open(&cfg.db_path())?;
    let vault = Vault::open(cfg.vault_dir())?;
    store.clear_index()?;
    let work = store
        .all_raw_files()?
        .into_iter()
        .filter(|f| FileKind::parse_str(&f.kind).is_parsed())
        .map(|f| Work {
            key: f.logical_key.clone(),
            kind: FileKind::parse_str(&f.kind),
            found: None,
            stat: None,
            prev: Some(f),
            state: None,
            mirror: false,
            force_full: true,
        })
        .collect();
    let mut report = run(cfg, store, &vault, work, SyncReport::default())?;
    report.elapsed_ms = started.elapsed().as_millis();
    Ok(report)
}

pub fn optimize(cfg: &Config) -> Result<()> {
    let _lock = acquire_lock(cfg)?;
    Store::open(&cfg.db_path())?.optimize()
}

fn run(
    cfg: &Config,
    store: Store,
    vault: &Vault,
    work: Vec<Work>,
    mut report: SyncReport,
) -> Result<SyncReport> {
    let (tx, rx) = sync_channel::<Event>(CHANNEL);
    let writer = std::thread::spawn(move || write_events(store, rx));
    let meta_changed = Mutex::new(BTreeSet::new());

    // Sidecar files (subagent metadata) first, so transcripts parsed next can read them.
    let (sidecars, mut main): (Vec<&Work>, Vec<&Work>) =
        work.iter().partition(|w| w.kind == FileKind::ClaudeMeta);
    // Largest files first, so one huge rollout is not left running alone at the end.
    main.sort_by_key(|w| {
        std::cmp::Reverse(
            w.stat
                .as_ref()
                .map(|s| s.1)
                .or(w.prev.as_ref().map(|p| p.vault_size))
                .unwrap_or(0),
        )
    });
    for batch in [sidecars, main] {
        in_order_parallel(&batch, &tx, |tx, w| {
            if let Err(e) = process(w, vault, tx, &meta_changed) {
                let _ = tx.send(Event::Error(format!("{}: {e:#}", w.key)));
            }
        });
    }
    // A subagent's metadata (title, model) changed but its transcript did not: re-parse the
    // transcript so the session picks up the new title.
    let in_run: BTreeSet<&str> = work.iter().map(|w| w.key.as_str()).collect();
    let followups: Vec<String> = meta_changed
        .into_inner()
        .unwrap_or_default()
        .into_iter()
        .filter(|k| !in_run.contains(k.as_str()) && vault.locate(k).is_some())
        .collect();
    in_order_parallel(&followups, &tx, |tx, key| {
        if let Err(e) = parse_file(FileKind::ClaudeSession, key, vault, None, None, tx) {
            let _ = tx.send(Event::Error(format!("{key}: {e:#}")));
        }
    });
    drop(tx);

    let written = writer
        .join()
        .map_err(|_| anyhow!("index writer thread panicked"))??;
    report.unchanged += written.unchanged;
    report.new_files += written.new_files;
    report.appended += written.appended;
    report.rotated += written.rotated;
    report.relocated += written.relocated;
    report.sessions_indexed += written.sessions_indexed;
    report.messages_indexed += written.messages_indexed;
    report.bad_lines += written.bad_lines;
    report.errors.extend(written.errors);

    if let Some(after) = cfg.compress_after {
        let (files, saved) = vault.compress_cold(after)?;
        report.compressed_files = files;
        report.compressed_bytes_saved = saved;
    }
    Ok(report)
}

/// Run `f` over `items` on all cores, handing out items strictly in order (so sorting
/// largest-first actually starts the largest files first).
fn in_order_parallel<T: Sync>(
    items: &[T],
    tx: &SyncSender<Event>,
    f: impl Fn(&SyncSender<Event>, &T) + Sync,
) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(items.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let tx = tx.clone();
            let (next, f) = (&next, &f);
            scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    f(&tx, item);
                }
            });
        }
    });
}

fn process(
    w: &Work,
    vault: &Vault,
    tx: &SyncSender<Event>,
    meta_changed: &Mutex<BTreeSet<String>>,
) -> Result<()> {
    let mut size = w.prev.as_ref().map_or(0, |p| p.vault_size as u64);
    let mut sha = w
        .prev
        .as_ref()
        .map(|p| p.sha256.clone())
        .unwrap_or_default();
    let mut rotated = false;
    if let (Some(found), true) = (&w.found, w.mirror) {
        let (src, src_size, src_mtime) = w.stat.clone().expect("discovered work has a stat");
        let known = w
            .prev
            .as_ref()
            .map(|p| (p.vault_size as u64, p.sha256.as_str()));
        let mirrored = vault.mirror(&found.src_path, found.compressed, &w.key, known)?;
        let relocated = mirrored.outcome == MirrorOutcome::Unchanged
            && w.prev.as_ref().is_some_and(|p| p.src_path != src);
        size = mirrored.size;
        sha = mirrored.sha256.clone();
        rotated = mirrored.outcome == MirrorOutcome::Rotated;
        send(
            tx,
            Event::Raw(RawFile {
                logical_key: w.key.clone(),
                source: found.source.to_string(),
                kind: found.kind.as_str().to_string(),
                src_path: src,
                src_size,
                src_mtime,
                vault_size: mirrored.size as i64,
                sha256: mirrored.sha256,
            }),
        )?;
        send(
            tx,
            Event::Mirrored {
                outcome: mirrored.outcome,
                relocated,
            },
        )?;
        if found.kind == FileKind::ClaudeMeta
            && mirrored.outcome != MirrorOutcome::Unchanged
            && let Some(t) = claude::transcript_key_for_meta(&w.key)
        {
            meta_changed.lock().expect("lock").insert(t);
        }
    }
    if !w.kind.is_parsed() {
        return Ok(());
    }

    // Resume from the saved cursor only if the parser is current, the file did not shrink or
    // get rewritten, and the bytes just before the cursor are exactly what was parsed.
    let current =
        |st: &SessionState| !rotated && !w.force_full && st.parser_version == PARSER_VERSION;
    if let Some(c) = w
        .state
        .as_ref()
        .filter(|st| current(st))
        .and_then(|st| st.cursor.as_ref())
        && c.vault_size == size
        && c.vault_sha == sha
    {
        // Exactly this content was already parsed (e.g. the source was only touched).
        return Ok(());
    }
    let resume = match &w.state {
        Some(st) if current(st) => st.cursor.as_ref().and_then(|c| {
            let intact = c.offset <= size
                && tail_sha(vault, &w.key, c.offset).ok().as_deref() == Some(c.tail_sha.as_str());
            intact.then(|| (st.session.clone(), c.clone()))
        }),
        _ => None,
    };
    parse_file(w.kind, &w.key, vault, resume, Some(sha), tx)
}

fn parse_file(
    kind: FileKind,
    key: &str,
    vault: &Vault,
    resume: Option<(Session, Cursor)>,
    content_sha: Option<String>,
    tx: &SyncSender<Event>,
) -> Result<()> {
    let (resume, cursor) = match resume {
        Some((session, cursor)) => (Some((session, cursor.extra.clone())), cursor),
        None => (None, Cursor::default()),
    };
    let mut parser = new_parser(kind, key, vault, resume).context("not a parsable file kind")?;
    send(
        tx,
        Event::Begin {
            key: key.to_string(),
            session: parser.session().clone(),
            start_seq: cursor.next_seq,
        },
    )?;
    let run = drive(
        parser.as_mut(),
        vault,
        key,
        cursor,
        BATCH,
        &mut |messages| {
            // Compress on the worker thread so the single writer only does SQLite work.
            let messages = messages.into_iter().map(pack).collect();
            send(
                tx,
                Event::Messages {
                    key: key.to_string(),
                    messages,
                },
            )
        },
    )?;
    let mut cursor = run.cursor;
    // The vault cannot change while the sync lock is held, so the whole content that was just
    // read is the content this hash describes.
    cursor.vault_sha = content_sha.unwrap_or_default();
    send(
        tx,
        Event::Done {
            key: key.to_string(),
            session: run.session,
            cursor,
            bad_lines: run.bad_lines,
        },
    )
}

fn send(tx: &SyncSender<Event>, event: Event) -> Result<()> {
    tx.send(event).map_err(|_| anyhow!("index writer stopped"))
}

fn write_events(store: Store, rx: Receiver<Event>) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    let mut sids = std::collections::HashMap::new();
    let mut rows = 0usize;
    let mut since = Instant::now();
    // AKASHIC_PROFILE=1 prints where the writer spends its time.
    let profile = std::env::var_os("AKASHIC_PROFILE").is_some();
    let mut t_insert = Duration::ZERO;
    let mut t_commit = Duration::ZERO;
    let mut t_idle = Duration::ZERO;
    store.begin()?;
    loop {
        let waited = Instant::now();
        let Ok(event) = rx.recv() else { break };
        t_idle += waited.elapsed();
        match event {
            Event::Raw(file) => store.upsert_raw_file(&file)?,
            Event::Mirrored { outcome, relocated } => match outcome {
                MirrorOutcome::New => report.new_files += 1,
                MirrorOutcome::Appended => report.appended += 1,
                MirrorOutcome::Rotated => report.rotated += 1,
                MirrorOutcome::Unchanged if relocated => report.relocated += 1,
                MirrorOutcome::Unchanged => report.unchanged += 1,
            },
            Event::Begin {
                key,
                session,
                start_seq,
            } => {
                let sid = store.begin_session(&session, &key, start_seq)?;
                sids.insert(key, sid);
            }
            Event::Messages { key, messages } => {
                let sid = *sids.get(&key).context("messages before session start")?;
                let t = Instant::now();
                store.insert_messages(sid, &messages)?;
                t_insert += t.elapsed();
                rows += messages.len();
                report.messages_indexed += messages.len();
            }
            Event::Done {
                key,
                session,
                cursor,
                bad_lines,
            } => {
                let sid = *sids.get(&key).context("session end before start")?;
                store.finish_session(sid, &session, &cursor)?;
                report.sessions_indexed += 1;
                report.bad_lines += bad_lines;
            }
            Event::Error(e) => report.errors.push(e),
        }
        rows += 1;
        if rows >= COMMIT_EVERY_ROWS || since.elapsed() >= COMMIT_EVERY {
            let t = Instant::now();
            store.commit()?;
            t_commit += t.elapsed();
            store.begin()?;
            rows = 0;
            since = Instant::now();
        }
    }
    let t = Instant::now();
    store.commit()?;
    t_commit += t.elapsed();
    if profile {
        eprintln!("writer: insert {t_insert:?}, commit {t_commit:?}, idle {t_idle:?}");
    }
    Ok(report)
}

/// Hold an exclusive lock on `<home>/sync.lock` for the duration of a sync.
fn acquire_lock(cfg: &Config) -> Result<File> {
    fs::create_dir_all(&cfg.home)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cfg.home.join("sync.lock"))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            eprintln!("another akashic sync is running; waiting for it to finish");
            file.lock()?;
        }
        Err(TryLockError::Error(e)) => return Err(e.into()),
    }
    Ok(file)
}

#[derive(Debug, Default, serde::Serialize)]
pub struct VerifyReport {
    pub checked: usize,
    pub bytes: u64,
    /// Vault content whose size or SHA-256 differs from what was recorded.
    pub corrupt: Vec<String>,
    /// Recorded files with no vault copy at all.
    pub missing: Vec<String>,
}

/// Re-hash every vault file (in parallel) and compare with the recorded size and SHA-256.
pub fn verify(cfg: &Config) -> Result<VerifyReport> {
    let _lock = acquire_lock(cfg)?;
    let store = Store::open(&cfg.db_path())?;
    let vault = Vault::open(cfg.vault_dir())?;
    let files = store.all_raw_files()?;
    let report = Mutex::new(VerifyReport::default());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(f) = files.get(i) else { break };
                    let outcome = if vault.locate(&f.logical_key).is_none() {
                        Err(true)
                    } else {
                        match vault.measure(&f.logical_key) {
                            Ok((size, sha)) if size as i64 == f.vault_size && sha == f.sha256 => {
                                Ok(size)
                            }
                            _ => Err(false),
                        }
                    };
                    let mut r = report.lock().expect("lock");
                    r.checked += 1;
                    match outcome {
                        Ok(size) => r.bytes += size,
                        Err(true) => r.missing.push(f.logical_key.clone()),
                        Err(false) => r.corrupt.push(f.logical_key.clone()),
                    }
                }
            });
        }
    });
    let mut report = report.into_inner().expect("lock");
    report.corrupt.sort();
    report.missing.sort();
    Ok(report)
}
