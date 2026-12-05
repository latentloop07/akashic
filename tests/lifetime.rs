//! End-to-end tests over synthetic fixtures (no real transcripts).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agentlog::config::Config;
use agentlog::sources::SourceFilter;
use agentlog::store::Store;
use agentlog::sync::{reindex, sync};
use agentlog::vault::Vault;

const CLAUDE_SESSION: &str = "projects/-tmp-demo/11111111-1111-4111-8111-111111111111.jsonl";
const CODEX_ROLLOUT: &str =
    "rollout-2026-12-01T10-00-00-22222222-2222-4222-8222-222222222222.jsonl";

struct Env {
    _tmp: tempfile::TempDir,
    cfg: Config,
}

impl Env {
    fn new() -> Self {
        Self::with_compression(None)
    }

    fn with_compression(compress_after: Option<Duration>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        copy_dir(&fixtures.join("claude"), &tmp.path().join("claude"));
        copy_dir(&fixtures.join("codex"), &tmp.path().join("codex"));
        let cfg = Config {
            home: tmp.path().join("agentlog"),
            claude_home: tmp.path().join("claude"),
            codex_home: tmp.path().join("codex"),
            compress_after,
        };
        Self { _tmp: tmp, cfg }
    }

    fn store(&self) -> Store {
        Store::open(&self.cfg.db_path()).unwrap()
    }

    fn codex_rollout(&self) -> PathBuf {
        self.cfg
            .codex_home
            .join("sessions/2026/12/01")
            .join(CODEX_ROLLOUT)
    }

    fn claude_session(&self) -> PathBuf {
        self.cfg.claude_home.join(CLAUDE_SESSION)
    }

    fn sync(&self) -> agentlog::sync::SyncReport {
        let r = sync(&self.cfg, SourceFilter::All).unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        r
    }

    fn message_count(&self, id: &str) -> usize {
        let store = self.store();
        store
            .messages(&store.find_session(id).unwrap().session.id)
            .unwrap()
            .len()
    }
}

fn copy_dir(from: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(from) {
        let entry = entry.unwrap();
        let dest = to.join(entry.path().strip_prefix(from).unwrap());
        if entry.file_type().is_dir() {
            fs::create_dir_all(&dest).unwrap();
        } else {
            fs::copy(entry.path(), &dest).unwrap();
        }
    }
}

fn append(path: &Path, text: &str) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

fn codex_user_line(text: &str) -> String {
    format!(
        "{{\"timestamp\":\"2026-12-01T11:00:00.000Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"{text}\"}}]}}}}\n"
    )
}

fn packed(msgs: &[agentlog::model::Message]) -> Vec<agentlog::store::Packed> {
    msgs.iter().cloned().map(agentlog::store::pack).collect()
}

/// Seqs must be 0..n with no gaps or duplicates.
fn assert_dense_seqs(env: &Env, id: &str) {
    let store = env.store();
    let msgs = store
        .messages(&store.find_session(id).unwrap().session.id)
        .unwrap();
    for (i, m) in msgs.iter().enumerate() {
        assert_eq!(m.seq, i as i64, "seq gap in {id}");
    }
}

#[test]
fn indexes_claude_and_codex_sessions() {
    let env = Env::new();
    let report = env.sync();
    assert_eq!(report.new_files, 6); // 2 claude transcripts, 1 meta, 2 history files, 1 rollout
    assert_eq!(report.sessions_indexed, 3);
    assert_eq!(report.bad_lines, 0); // the half-written last line is held back, not counted bad

    let store = env.store();
    let claude = store.find_session("claude:11111111").unwrap();
    assert_eq!(
        claude.session.title.as_deref(),
        Some("Fix flaky retry test")
    );
    assert_eq!(claude.session.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(claude.session.git_branch.as_deref(), Some("main"));
    assert_eq!(
        claude.session.started_at.as_deref(),
        Some("2026-11-01T09:00:00.000Z")
    );
    let kinds: Vec<String> = store
        .messages(&claude.session.id)
        .unwrap()
        .into_iter()
        .map(|m| m.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            "text",
            "thinking",
            "tool_call",
            "tool_result",
            "text",
            "system",
            "summary"
        ]
    );

    let sub = store
        .find_session("claude:11111111-1111-4111-8111-111111111111/agent-abc")
        .unwrap();
    assert_eq!(
        sub.session.parent_id.as_deref(),
        Some("claude:11111111-1111-4111-8111-111111111111")
    );
    assert_eq!(sub.session.title.as_deref(), Some("Find backoff constants"));

    let codex = store.find_session("codex:2222").unwrap();
    assert_eq!(codex.session.model.as_deref(), Some("gpt-5.5-codex"));
    assert_eq!(codex.session.git_commit.as_deref(), Some("abc123"));
    assert_eq!(codex.session.tool_version.as_deref(), Some("0.140.0"));
    let msgs = store.messages(&codex.session.id).unwrap();
    let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
    // event_msg duplicates and fully encrypted reasoning are not indexed.
    assert_eq!(
        kinds,
        [
            "system",
            "meta",
            "text",
            "thinking",
            "tool_call",
            "tool_result",
            "tool_call",
            "tool_result",
            "text",
            "summary"
        ]
    );
    assert_eq!(msgs[4].tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(msgs[7].text, "Success. Updated src/payments.rs");

    let hits = store.search("circuit breaker", None, 10).unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|h| h.session_id.starts_with("codex:")));
    assert_eq!(store.search("jitter", Some("codex"), 10).unwrap().len(), 0);
    assert!(
        !store
            .search("jitter", Some("claude"), 10)
            .unwrap()
            .is_empty()
    );
    // Odd punctuation falls back to a phrase query instead of erroring.
    store.search("payments.rs:12", None, 10).unwrap();
}

#[test]
fn second_sync_reads_nothing() {
    let env = Env::new();
    env.sync();
    let again = env.sync();
    assert_eq!(again.unchanged, again.scanned);
    assert_eq!(again.sessions_indexed, 0);
    assert_eq!(again.messages_indexed, 0);
}

#[test]
fn history_survives_source_deletion() {
    let env = Env::new();
    env.sync();
    // Simulate Claude Code's 30-day cleanup and a wiped Codex directory.
    fs::remove_file(env.claude_session()).unwrap();
    fs::remove_dir_all(&env.cfg.codex_home).unwrap();
    env.sync();

    let store = env.store();
    assert_eq!(store.list_sessions(None, 100).unwrap().len(), 3);
    assert!(!store.search("jitter", None, 10).unwrap().is_empty());
    assert_eq!(store.stats().unwrap().preserved_only_in_vault, 3);
}

#[test]
fn appends_are_parsed_incrementally() {
    let env = Env::new();
    env.sync();
    let before = env.message_count("codex:2222");
    append(
        &env.codex_rollout(),
        &codex_user_line("now add metrics for breaker trips"),
    );

    let report = env.sync();
    assert_eq!(report.appended, 1);
    assert_eq!(report.rotated, 0);
    assert_eq!(report.messages_indexed, 1, "only the new line is parsed");
    assert_eq!(env.message_count("codex:2222"), before + 1);
    assert_dense_seqs(&env, "codex:2222");
    assert_eq!(
        env.store().search("breaker trips", None, 5).unwrap().len(),
        1
    );
}

#[test]
fn partial_last_line_is_indexed_once_when_completed() {
    let env = Env::new();
    env.sync();
    let before = env.message_count("claude:11111111");
    // The fixture ends mid-line; finish it, as Claude Code would.
    append(
        &env.claude_session(),
        "00.000Z\",\"message\":{\"role\":\"user\",\"content\":\"finished line\"}}\n",
    );
    let report = env.sync();
    assert_eq!(report.appended, 1);
    assert_eq!(env.message_count("claude:11111111"), before + 1);
    assert_dense_seqs(&env, "claude:11111111");
    assert_eq!(
        env.store()
            .search("\"finished line\"", None, 5)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn rewritten_source_keeps_old_version_and_reparses() {
    let env = Env::new();
    env.sync();
    fs::write(
        env.claude_session(),
        "{\"type\":\"user\",\"uuid\":\"x\",\"timestamp\":\"2026-11-02T00:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"rewritten\"}}\n",
    )
    .unwrap();

    let report = sync(&env.cfg, SourceFilter::Claude).unwrap();
    assert_eq!(report.rotated, 1);
    let vault_file = env.cfg.vault_dir().join("claude").join(CLAUDE_SESSION);
    let old = PathBuf::from(format!("{}.v1", vault_file.display()));
    assert!(
        fs::read_to_string(old)
            .unwrap()
            .contains("flaky retry test")
    );
    assert!(
        fs::read_to_string(&vault_file)
            .unwrap()
            .contains("rewritten")
    );
    assert_eq!(
        env.message_count("claude:11111111"),
        1,
        "re-parsed from scratch, no leftovers"
    );
    assert_eq!(Vault::open(env.cfg.vault_dir()).unwrap().disk_usage().1, 1);
    assert!(
        env.store().search("jitter", None, 5).unwrap().is_empty(),
        "stale FTS rows removed"
    );
}

#[test]
fn same_size_rewrite_is_detected() {
    let env = Env::new();
    env.sync();
    let src = env.codex_rollout();
    let text = fs::read_to_string(&src)
        .unwrap()
        .replace("circuit breaker", "circuit-BREAKER");
    fs::write(&src, text).unwrap();
    let report = env.sync();
    assert_eq!(report.rotated, 1);
    assert!(!env.store().search("BREAKER", None, 5).unwrap().is_empty());
    assert_dense_seqs(&env, "codex:2222");
}

#[test]
fn codex_compression_and_archiving_do_not_duplicate() {
    let env = Env::new();
    env.sync();

    // Codex compresses rollouts older than 7 days and can move them to archived_sessions/.
    let rollout = env.codex_rollout();
    let bytes = fs::read(&rollout).unwrap();
    let archived = env.cfg.codex_home.join("archived_sessions");
    fs::create_dir_all(&archived).unwrap();
    let zst = archived.join(format!("{CODEX_ROLLOUT}.zst"));
    fs::write(&zst, zstd::encode_all(&bytes[..], 3).unwrap()).unwrap();
    fs::remove_file(&rollout).unwrap();

    let report = sync(&env.cfg, SourceFilter::Codex).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.relocated, 1);
    assert_eq!(report.new_files, 0);
    assert_eq!(report.messages_indexed, 0);
    let store = env.store();
    assert_eq!(store.list_sessions(Some("codex"), 10).unwrap().len(), 1);
    let file = store
        .raw_file(&format!("codex/rollouts/{CODEX_ROLLOUT}"))
        .unwrap()
        .unwrap();
    assert!(file.src_path.ends_with(".zst"));
}

#[test]
fn compressed_vault_round_trips() {
    // Compress everything immediately.
    let env = Env::with_compression(Some(Duration::ZERO));
    let report = env.sync();
    assert!(report.compressed_files >= 5);
    let vault = Vault::open(env.cfg.vault_dir()).unwrap();
    let key = format!("claude/{CLAUDE_SESSION}");
    assert!(vault.locate(&key).unwrap().1, "stored compressed");

    // Appending to a source whose vault copy is compressed decompresses, appends, re-parses.
    append(
        &env.codex_rollout(),
        &codex_user_line("compressed then appended"),
    );
    let r = env.sync();
    assert_eq!(r.appended, 1);
    assert_eq!(r.messages_indexed, 1);
    assert_eq!(
        env.store()
            .search("\"compressed then appended\"", None, 5)
            .unwrap()
            .len(),
        1
    );

    // The index rebuilds from a compressed vault alone.
    fs::remove_dir_all(&env.cfg.claude_home).unwrap();
    fs::remove_dir_all(&env.cfg.codex_home).unwrap();
    let rebuilt = reindex(&env.cfg).unwrap();
    assert!(rebuilt.errors.is_empty(), "{:?}", rebuilt.errors);
    assert_eq!(rebuilt.sessions_indexed, 3);
    assert!(!env.store().search("jitter", None, 5).unwrap().is_empty());
}

#[test]
fn reindex_rebuilds_from_vault_only() {
    let env = Env::new();
    env.sync();
    let before = env.message_count("codex:2222");
    fs::remove_dir_all(&env.cfg.claude_home).unwrap();
    fs::remove_dir_all(&env.cfg.codex_home).unwrap();
    let report = reindex(&env.cfg).unwrap();
    assert_eq!(report.sessions_indexed, 3);
    assert!(report.errors.is_empty());
    assert_eq!(env.message_count("codex:2222"), before);
}

#[test]
fn concurrent_syncs_are_serialized() {
    let env = Env::new();
    let src = env.codex_rollout();
    std::thread::scope(|s| {
        for i in 0..6 {
            let cfg = env.cfg.clone();
            let src = src.clone();
            s.spawn(move || {
                append(&src, &codex_user_line(&format!("concurrent {i}")));
                sync(&cfg, SourceFilter::All).unwrap();
            });
        }
    });
    env.sync();
    let vault = env
        .cfg
        .vault_dir()
        .join("codex/rollouts")
        .join(CODEX_ROLLOUT);
    assert_eq!(
        fs::read(&src).unwrap(),
        fs::read(vault).unwrap(),
        "vault == source"
    );
    assert_dense_seqs(&env, "codex:2222");
    assert_eq!(env.store().search("concurrent", None, 50).unwrap().len(), 6);
}

#[test]
fn interrupted_write_never_duplicates() {
    let env = Env::new();
    env.sync();
    // Re-running begin_session at the same start seq (what a resumed sync does after a crash
    // between commits) must drop the rows it is about to rewrite, including their FTS entries.
    let store = env.store();
    let row = store.find_session("codex:2222").unwrap();
    let msgs = store.messages(&row.session.id).unwrap();
    store.begin().unwrap();
    let sid = store.begin_session(&row.session, &row.raw_key, 5).unwrap();
    store.insert_messages(sid, &packed(&msgs[5..])).unwrap();
    let sid2 = store.begin_session(&row.session, &row.raw_key, 5).unwrap();
    store.insert_messages(sid2, &packed(&msgs[5..])).unwrap();
    store.commit().unwrap();
    assert_eq!(store.messages(&row.session.id).unwrap().len(), msgs.len());
    assert_eq!(
        store
            .search("\"Wrapped PaymentsClient\"", None, 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn huge_messages_are_capped_in_index_but_whole_in_vault() {
    let env = Env::new();
    let big = "y".repeat(200_000);
    append(
        &env.codex_rollout(),
        &codex_user_line(&format!("needle {big}")),
    );
    env.sync();
    let store = env.store();
    let hit = &store.search("needle", None, 1).unwrap()[0];
    let msgs = store.messages(&hit.session_id).unwrap();
    let m = &msgs[hit.seq as usize];
    assert!(m.text.len() < 70_000);
    assert!(m.text.contains("truncated in index"));
    let (key, offset) = store.raw_location(&hit.session_id, hit.seq).unwrap();
    let vault = Vault::open(env.cfg.vault_dir()).unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut vault.reader_at(&key, offset).unwrap(), &mut line).unwrap();
    assert!(line.len() > 200_000 && line.contains("needle"));
}

#[test]
fn old_schema_is_migrated() {
    let env = Env::new();
    fs::create_dir_all(&env.cfg.home).unwrap();
    {
        let conn = rusqlite::Connection::open(env.cfg.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, junk TEXT);
             INSERT INTO sessions VALUES ('old', 'x');",
        )
        .unwrap();
    }
    env.sync();
    assert_eq!(env.store().list_sessions(None, 10).unwrap().len(), 3);
}

#[test]
fn subagent_metadata_change_updates_title() {
    let env = Env::new();
    env.sync();
    let meta = env.cfg.claude_home.join(
        "projects/-tmp-demo/11111111-1111-4111-8111-111111111111/subagents/agent-abc.meta.json",
    );
    fs::write(
        &meta,
        r#"{"description":"Renamed subagent","model":"claude-haiku-5-5"}"#,
    )
    .unwrap();
    env.sync();
    let s = env
        .store()
        .find_session("claude:11111111-1111-4111-8111-111111111111/agent-abc")
        .unwrap();
    assert_eq!(s.session.title.as_deref(), Some("Renamed subagent"));
    assert_dense_seqs(
        &env,
        "claude:11111111-1111-4111-8111-111111111111/agent-abc",
    );
}

#[test]
fn search_orders_agree_on_small_result_sets() {
    use agentlog::store::SearchOrder;
    let env = Env::new();
    for i in 0..30 {
        append(
            &env.codex_rollout(),
            &codex_user_line(&format!("ordering probe number{i}")),
        );
    }
    env.sync();
    let store = env.store();
    let all = |order| {
        let mut ids: Vec<i64> = store
            .search_with("probe", None, 100, order)
            .unwrap()
            .iter()
            .map(|h| h.seq)
            .collect();
        ids.sort();
        ids
    };
    let capped = all(SearchOrder::Relevance {
        candidates: Some(20_000),
    });
    assert_eq!(capped.len(), 30);
    assert_eq!(capped, all(SearchOrder::Relevance { candidates: None }));
    assert_eq!(capped, all(SearchOrder::Recent));
    // Newest first really is newest first.
    let recent = store.search_recent("probe", None, 3).unwrap();
    assert!(recent[0].seq > recent[1].seq && recent[1].seq > recent[2].seq);
    // A tiny candidate window still returns the newest matches.
    let tiny = store
        .search_with(
            "probe",
            None,
            100,
            SearchOrder::Relevance {
                candidates: Some(5),
            },
        )
        .unwrap();
    assert_eq!(tiny.len(), 5);
    assert!(tiny.iter().all(|h| h.seq >= recent[0].seq - 4));
}

#[test]
fn verify_detects_corruption_and_loss() {
    let env = Env::with_compression(None);
    env.sync();
    let clean = agentlog::sync::verify(&env.cfg).unwrap();
    assert_eq!(clean.checked, 6);
    assert!(clean.corrupt.is_empty() && clean.missing.is_empty());

    // Flip a byte in one vault file and delete another.
    let vault = env.cfg.vault_dir();
    let rollout = vault.join("codex/rollouts").join(CODEX_ROLLOUT);
    let mut bytes = fs::read(&rollout).unwrap();
    bytes[10] ^= 0x01;
    fs::write(&rollout, bytes).unwrap();
    fs::remove_file(vault.join("claude/history.jsonl")).unwrap();

    let r = agentlog::sync::verify(&env.cfg).unwrap();
    assert_eq!(r.corrupt, [format!("codex/rollouts/{CODEX_ROLLOUT}")]);
    assert_eq!(r.missing, ["claude/history.jsonl"]);
}

#[test]
fn verify_reads_compressed_vault() {
    let env = Env::with_compression(Some(Duration::ZERO));
    env.sync();
    let r = agentlog::sync::verify(&env.cfg).unwrap();
    assert_eq!(r.checked, 6);
    assert!(r.corrupt.is_empty() && r.missing.is_empty(), "{r:?}");
}

/// Line shapes from current Codex (`codex-rs/history/src/tests.rs`, `protocol/src/models.rs`):
/// multi-agent messages, structured tool-search arguments, encrypted compactions, and
/// bookkeeping lines that must stay raw-only.
const MODERN_CODEX: &str = r#"{"timestamp":"2026-12-02T09:00:00.000Z","type":"session_meta","payload":{"id":"33333333-3333-4333-8333-333333333333","timestamp":"2026-12-02T09:00:00.000Z","cwd":"/work/app","originator":"codex_cli_rs","cli_version":"0.180.0","git":{"commit_hash":"abc123","branch":"main"}}}
{"timestamp":"2026-12-02T09:00:00.050Z","ordinal":2,"type":"response_item","payload":{"type":"additional_tools","id":"at_1","role":"developer","tools":[{"type":"function","name":"exec"}]},"metadata":{"history_sequence":1,"sampled_through_sequence":0,"client_authored":false}}
{"timestamp":"2026-12-02T09:00:00.060Z","ordinal":3,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"33333333-3333-4333-8333-333333333333","thread_settings":{}}}
{"timestamp":"2026-12-02T09:00:00.070Z","ordinal":4,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"medium"}},"metadata":{"history_sequence":2,"harness_authored_configuration":true}}
{"timestamp":"2026-12-02T09:00:00.100Z","type":"turn_context","payload":{"cwd":"/work/app","approval_policy":"never","sandbox_policy":{"type":"read-only"},"model":"gpt-5.5-codex","summary":"auto"}}
{"timestamp":"2026-12-02T09:00:01.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"split the parser into modules"}]}}
{"timestamp":"2026-12-02T09:00:02.000Z","type":"response_item","payload":{"type":"tool_search_call","call_id":"ts1","status":"completed","execution":"client","arguments":{"query":"filesystem tools"}}}
{"timestamp":"2026-12-02T09:00:02.100Z","type":"response_item","payload":{"type":"tool_search_output","call_id":"ts1","status":"completed","execution":"client","tools":[{"type":"function","name":"read_file"},{"type":"function","name":"apply_patch"}]}}
{"timestamp":"2026-12-02T09:00:03.000Z","type":"inter_agent_communication","payload":{"author":"/root","recipient":"/root/refactorer","other_recipients":[],"content":"move tokenizer into its own module","trigger_turn":true}}
{"timestamp":"2026-12-02T09:00:03.100Z","type":"inter_agent_communication_metadata","payload":{"trigger_turn":true}}
{"timestamp":"2026-12-02T09:00:04.000Z","type":"response_item","payload":{"type":"agent_message","author":"/root/refactorer","recipient":"/root","content":[{"type":"input_text","text":"tokenizer moved, tests green"}]}}
{"timestamp":"2026-12-02T09:00:04.500Z","type":"response_item","payload":{"type":"agent_message","author":"/root/refactorer","recipient":"/root","content":[{"type":"encrypted_content","encrypted_content":"gAAAA"}]}}
{"timestamp":"2026-12-02T09:00:05.000Z","type":"token_usage_record","payload":{"thread_id":"33333333-3333-4333-8333-333333333333","turn_id":"turn-1","usage":{"input_tokens":10,"output_tokens":3,"total_tokens":13}}}
{"timestamp":"2026-12-02T09:00:05.100Z","type":"world_state","payload":{"full":true,"state":{"cwd":"/tmp"}}}
{"timestamp":"2026-12-02T09:00:05.200Z","type":"security_risk_score","payload":{"scores":{"action_risk":0.92}}}
{"timestamp":"2026-12-02T09:00:06.000Z","type":"response_item","payload":{"type":"compaction","encrypted_content":"gAAAA"}}
{"timestamp":"2026-12-02T09:00:06.100Z","type":"compacted","payload":{"message":"","compaction_response_id":null}}
{"timestamp":"2026-12-02T09:00:07.000Z","type":"response_item","payload":{"type":"image_generation_call","id":"ig_1","status":"completed","revised_prompt":"a module dependency graph","result":"iVBORw0KGgo"}}
{"timestamp":"2026-12-02T09:00:08.000Z","type":"response_item","payload":{"type":"some_future_item","text":"ignored"}}
{"timestamp":"2026-12-02T09:00:09.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done: tokenizer split out"}]}}
"#;

#[test]
fn modern_codex_line_types() {
    let env = Env::new();
    let dir = env.cfg.codex_home.join("sessions/2026/12/02");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("rollout-2026-12-02T09-00-00-33333333-3333-4333-8333-333333333333.jsonl"),
        MODERN_CODEX,
    )
    .unwrap();
    let r = env.sync();
    assert_eq!(r.bad_lines, 0);

    let store = env.store();
    let row = store.find_session("codex:3333").unwrap();
    assert_eq!(row.session.model.as_deref(), Some("gpt-5.5-codex"));
    assert_eq!(row.session.git_branch.as_deref(), Some("main"));
    assert_eq!(
        row.session.title.as_deref(),
        Some("split the parser into modules")
    );
    let msgs = store.messages(&row.session.id).unwrap();
    let got: Vec<(&str, &str, &str)> = msgs
        .iter()
        .map(|m| (m.role.as_str(), m.kind.as_str(), m.text.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("user", "text", "split the parser into modules"),
            ("assistant", "tool_call", r#"{"query":"filesystem tools"}"#),
            ("tool", "tool_result", "read_file, apply_patch"),
            (
                "agent",
                "text",
                "[/root -> /root/refactorer] move tokenizer into its own module"
            ),
            (
                "agent",
                "text",
                "[/root/refactorer -> /root] tokenizer moved, tests green"
            ),
            ("assistant", "tool_call", "a module dependency graph"),
            ("assistant", "text", "done: tokenizer split out"),
        ]
    );
    assert_eq!(msgs[1].tool_name.as_deref(), Some("tool_search"));
    assert_eq!(msgs[1].tool_call_id, msgs[2].tool_call_id);
    // Lines that are not indexed are still addressable in the raw vault.
    assert!(
        store
            .search("tokenizer", None, 10)
            .unwrap()
            .iter()
            .any(|h| h.session_id == row.session.id)
    );
}

#[test]
fn parser_upgrade_reparses_history_that_exists_only_in_the_vault() {
    let env = Env::new();
    env.sync();
    let before = env.message_count("codex:2222");
    fs::remove_dir_all(&env.cfg.codex_home).unwrap();
    // Pretend the archive was built by an older parser.
    rusqlite::Connection::open(env.cfg.db_path())
        .unwrap()
        .execute(
            "UPDATE sessions SET parser_version = 1 WHERE id LIKE 'codex:%'",
            [],
        )
        .unwrap();
    let r = env.sync();
    assert_eq!(
        r.sessions_indexed, 1,
        "vault-only session must be re-parsed"
    );
    assert_eq!(env.message_count("codex:2222"), before);
    assert_dense_seqs(&env, "codex:2222");
    // And it settles: the next sync has nothing to redo.
    let r = env.sync();
    assert_eq!(r.sessions_indexed, 0);
    assert!(
        !env.store()
            .search("circuit breaker", None, 10)
            .unwrap()
            .is_empty()
    );
}
