# agentlog

A lifetime, lossless archive of your AI coding-agent conversations.

Claude Code deletes local transcripts after 30 days. Codex keeps everything, but only on one laptop,
and compresses and moves files as they age. `agentlog` copies every byte into a vault that it never
deletes, then indexes the conversations so you can list, read, search and export them, for as long as
you want.

Supported today: **Claude Code** (sessions and subagents) and **Codex CLI** (rollouts, including
compressed and archived ones).

## Quick start

```sh
cargo install --path .
agentlog sync                     # copy new data into ~/.agentlog and index it
agentlog service install          # keep syncing every 5 minutes in the background
agentlog sessions                 # newest first
agentlog show 498068ab            # read a session (id or unique prefix)
agentlog search "circuit breaker" # best match first; --recent newest first; --exhaustive ranks all
agentlog raw 498068ab 42          # the original JSON line behind message #42
agentlog export 498068ab > s.jsonl
agentlog status                   # totals, disk use, history that survives only in the vault
agentlog verify                   # re-hash the vault to detect disk corruption (2.4 GB in ~1 s)
```

`agentlog service install` uses launchd on macOS and a systemd user timer on Linux (`--dry-run` shows
what it writes; `service status` and `service uninstall` manage it). Without it, run `agentlog sync`
more often than every 30 days or keep `agentlog watch` running, so Claude Code's cleanup never runs
first.

Paths can be overridden with `--home`, `--claude-home` and `--codex-home`, or `AGENTLOG_HOME`,
`CLAUDE_CONFIG_DIR` and `CODEX_HOME`. `--compress-after-days N` (default 7, 0 = never) controls vault
compression.

## Guarantees

- **Nothing is lost.** The vault is append-only from agentlog's side. If a source file is rewritten,
  the previous copy is kept as `<file>.v1`, `.v2`... Deleting, archiving or compressing the source
  never touches the vault.
- **Byte-exact.** Each vault file's SHA-256 is recorded; appends are verified against it before the
  new tail is copied.
- **Crash-safe.** New files are written to a temp file, fsynced and renamed. Index writes are
  idempotent, so a sync killed at any point resumes without duplicates or gaps. Tested by
  SIGKILL-ing syncs at random points.
- **Verifiable.** `agentlog verify` re-hashes every vault file against its recorded SHA-256 and
  exits non-zero on corruption or loss, so it can run from cron or monitoring.
- **One sync at a time.** A lock file serializes `sync`, `watch`, the service and `reindex`.
- **Rebuildable index.** `agentlog reindex` rebuilds everything from the vault alone, and produces
  exactly what incremental syncing produced (checked by export digests).

## Performance

Measured on an M-series Mac. "Large" is 4,803 sessions, 2.4 GB, 1.5M messages with a realistic
(Zipf) vocabulary, including three 326 MB Codex rollouts.

| Operation (large corpus) | Time | Peak memory |
|---|---|---|
| First sync (cold import) | 14 s (~170 MB/s, ~110k messages/s) | 360 MB |
| Re-sync, nothing changed | 0.04 s | 26 MB |
| One line appended to a 326 MB rollout | 0.14 s | 27 MB |
| Search, term in 23k messages / rare term | 0.04 s / <0.01 s | small |
| Compress the vault after 7 idle days | 5 s | small |

| Storage (large corpus) | Size |
|---|---|
| Conversation data | 2.4 GB |
| Vault on disk after compression | 489 MB |
| Index (SQLite + FTS5) | 1.5–1.7 GB (synthetic random text; real logs compress better) |

The first small sync after a multi-GB import can take ~1.4 s once while caches warm and the
full-text index finishes deferred merges.

How:
- Files are streamed; memory does not grow with file size. Batches are bounded by bytes and count.
- Appended files are parsed only from where the last sync stopped.
- Workers (one per core, largest files first) mirror, parse and compress text in parallel; one
  writer thread owns SQLite and commits in batches.
- Message text is zstd-compressed in the index; the FTS5 index is contentless (tokens only).
- FTS5 tuning: 64 MiB in-memory token buffer (`hashsize`) and `automerge=16` (about 2x faster
  imports). The writer avoids UPSERTs: any statement that opens a savepoint makes FTS5 flush its
  buffer, which had made imports ~25% slower.
- Relevance search ranks the newest 20,000 matches (`--exhaustive` ranks all); `--recent` streams
  newest first.
- Set `AGENTLOG_PROFILE=1` to print where the writer spends its time.

## How it works

```
~/.claude/projects/**.jsonl ──────┐                      ┌─ vault/  exact bytes, never deleted, zstd when cold
~/.codex/sessions/**.jsonl(.zst) ─┼─ discover ─ mirror ──┤
~/.codex/archived_sessions/ ──────┘      (parallel)      └─ parse from cursor ─ writer ─ index.sqlite
```

1. **Discover** source files and compare size and mtime with the last sync; unchanged files are
   skipped without being read.
2. **Mirror** changed files into `~/.agentlog/vault/<key>`. Codex rollouts are keyed by file name, so
   compression to `.zst` and moves into `archived_sessions/` are recognized, not duplicated.
3. **Parse** the vault copy (never the live file) into one normalized schema, resuming from a saved
   cursor. Before resuming, the last 4 KiB before the cursor is checked against its saved hash, so a
   rewritten file is re-parsed from scratch. A trailing line still being written is left for the next
   sync.
4. **Index** in SQLite: sessions, messages (text compressed) and an FTS5 full-text index.

### Normalized schema

A **session** has `id` (`claude:<uuid>`, `claude:<uuid>/agent-<id>`, `codex:<thread-id>`),
`parent_id` (subagent parent or fork origin), `title`, `cwd`, `git_repo`, `git_branch`, `git_commit`,
`model`, `tool_version`, `started_at`, `updated_at`.

A **message** has `seq`, `role`, `kind`, `ts`, `model`, `tool_name`, `tool_call_id`, `text`,
`raw_line` and `raw_offset` (where its original line is in the vault). Kinds: `text`, `thinking`,
`tool_call`, `tool_result`, `summary` (compaction), `meta` (injected context), `system`, `image`.
Text longer than 64 KiB is truncated in the index only; `agentlog raw` prints the original.

| Source entry | Indexed as |
|---|---|
| Claude `user` / `assistant` content blocks | one message per block |
| Claude `isCompactSummary` / `isMeta` | `summary` / `meta` |
| Claude `ai-title`, subagent `.meta.json` | session title |
| Claude telemetry, permission modes, file snapshots | raw only |
| Codex `response_item` (message, reasoning, function/custom/shell/web/tool-search/image calls and outputs) | messages |
| Codex `inter_agent_communication`, `agent_message` (multi-agent) | role `agent`, text `[author -> recipient] ...` |
| Codex `session_meta`, `turn_context` | session fields, model |
| Codex `compacted` with readable text | `summary` (encrypted-only compactions are raw only) |
| Codex `event_msg`, `token_usage_record`, `world_state`, `security_risk_score`, unknown types | raw only |
| `history.jsonl`, `session_index.jsonl` | raw only |

Note: Claude Code usually stores thinking blocks with only a signature and no text, so those
messages are empty in the source and in the index.

## Privacy

Transcripts contain whatever the agent read: source code, command output, sometimes secrets. The vault
is created with `0700` permissions and nothing leaves your machine. Redaction and encrypted sync are
the next milestones.

## Development

```sh
cargo test     # unit + end-to-end tests over synthetic fixtures (no real transcripts)
cargo clippy --all-targets
```

The end-to-end tests cover: both formats parsed into the schema, no-op re-sync, history surviving
source deletion, incremental appends, a half-written last line, rewrites (including same-size ones)
with old versions kept, Codex compression and archiving, a compressed vault round trip, concurrent
syncs, idempotent writes after an interruption, oversized messages, schema migration, and subagent
metadata changes, current Codex line types (multi-agent, tool search, encrypted compaction), and
re-parsing vault-only history after a parser upgrade.

Codex line shapes are taken from the openai/codex source (`codex-rs/protocol/src/models.rs`,
`codex-rs/history/src/tests.rs`). Unknown line types are kept in the vault and skipped by the
parser, so a new Codex release never breaks a sync; bumping `PARSER_VERSION` re-indexes everything,
including history whose source is gone.

Adding a source means one module in `src/sources/` with `discover()`, a `LineParser`, and fixtures.

## Roadmap

- [x] Claude Code and Codex capture, vault, index, search, export
- [x] Incremental, parallel, crash-safe sync; compressed vault and index
- [x] Background service (launchd / systemd)
- [ ] On-device redaction of secrets and PII (including tool arguments and outputs)
- [ ] Encrypted sync to a folder, S3/MinIO or a self-hosted server; merge across machines
- [ ] Cursor, Gemini CLI, Copilot CLI, OpenCode adapters
- [ ] Git links: sessions to the commits they produced
- [ ] MCP server: "you've solved this before" recall inside any agent

License: Apache-2.0
