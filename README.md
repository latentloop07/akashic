# akashic

A lifetime, lossless archive of your AI coding-agent conversations.

Claude Code deletes local transcripts after 30 days. Codex keeps everything, but only on one laptop,
and compresses and moves files as they age. `akashic` copies every byte into a vault that it never
deletes, then indexes the conversations so you can list, read, search and export them, for as long as
you want.

Supported today: **Claude Code** (sessions and subagents) and **Codex CLI** (rollouts, including
compressed and archived ones). Any session can be **shared with one code** and opened in either
harness, on any machine.

## Install

```sh
./install.sh        # installs the binary (prebuilt release, or built from source) and runs `akashic setup`
akashic doctor      # checks every piece and tells you how to fix anything missing
```

`akashic setup` does everything in one step, and running it again is safe: it starts background
archiving, adds `/akashic:share` to Claude Code, makes `akashic://` links clickable, and lets you
paste a link into zsh and press Enter. `akashic setup --uninstall` removes all of it.

## Quick start

```sh
cargo install --path .
akashic sync                     # copy new data into ~/.akashic and index it
akashic service install          # keep syncing every 5 minutes in the background
akashic sessions                 # newest first
akashic show 498068ab            # read a session (id or unique prefix)
akashic search "circuit breaker" # best match first; --recent newest first; --exhaustive ranks all
akashic raw 498068ab 42          # the original JSON line behind message #42
akashic export 498068ab > s.jsonl
akashic status                   # totals, disk use, history that survives only in the vault
akashic verify                   # re-hash the vault to detect disk corruption (2.4 GB in ~1 s)
```

`akashic service install` uses launchd on macOS and a systemd user timer on Linux (`--dry-run` shows
what it writes; `service status` and `service uninstall` manage it). Without it, run `akashic sync`
more often than every 30 days or keep `akashic watch` running, so Claude Code's cleanup never runs
first.

Paths can be overridden with `--home`, `--claude-home` and `--codex-home`, or `AKASHIC_HOME`,
`CLAUDE_CONFIG_DIR` and `CODEX_HOME`. `--compress-after-days N` (default 7, 0 = never) controls vault
compression.

## Share a session: one link, any harness, any machine

```sh
akashic setup        # once: adds /akashic:share to Claude Code, makes share links open in a terminal
```

**Sharing, from inside the agent:**

| In | Type | What happens |
|---|---|---|
| Claude Code | `/akashic:share` | A prompt hook shares the session up to this point and shows the link right in the chat. No model turn, no tokens, about a second. (`/share` itself is Claude Code's built-in bug-report command, so the plugin's command is namespaced.) |
| Codex | `!akashic share` | Codex runs it as a shell command with no model turn. akashic reads the current thread from `CODEX_THREAD_ID`. (Codex does not allow custom slash commands.) |
| Any terminal | `akashic share [session]` | Shows a preview and asks before uploading. |

Verified end to end with the real tools (Claude Code 2.1, Codex CLI 0.174): Claude → Claude,
Claude → Codex, Codex → Claude and Codex → Codex all resume with the conversation, the code and
the ability to keep working. A nightly CI job repeats this against the newest releases of both
(`scripts/live-compat.sh`, `.github/workflows/live.yml`).

**Opening, as anyone with akashic:** click the link, or paste it into a terminal and press Enter.

```sh
akashic https://latentloop07.github.io/akashic-links/#5Kd3NBUAdUnhyzenEwVLy9pBKxSwXvE9FMPyR4UKZvpe
# asks: Claude Code, Codex, or read
```

The conversation resumes from where `/akashic:share` was typed, in the harness the opener picks, with
the code checked out beside their own.

```sh
akashic open <link> --in codex          # pick the harness directly; --in view to read it here
akashic open 498068ab --in codex        # your own session, on this machine, in the other harness
akashic share --file chat.akashic       # no upload: an encrypted file plus a key to send separately
akashic unshare <link>                  # revoke: the link stops working
akashic setup --uninstall               # remove the plugin and link handler
```

`share` reads the session from the vault, so it works even after the agent deleted its own copy. It
shows exactly what will leave the machine and asks before uploading. `open` writes a native session
for the chosen harness, puts the code in place, and starts the agent (`--no-launch` prints the
command instead).

**What travels**

| | |
|---|---|
| Conversation | The full active branch, with subagents, compaction and saved large outputs. The same harness gets it natively (Claude thinking keeps its signatures). |
| Code | HEAD commit, unpushed commits (as a git bundle), uncommitted changes (binary-safe patch) and new files. The opener gets a fresh clone, or a new worktree beside their existing clone, on a new `akashic/<tag>` branch. Their own checkout is never touched. |
| Permissions | Allow/deny rules and the permission mode, applied only with `--apply-permissions` after review. Bypass modes are never carried over. |

**Crossing harnesses (Claude Code ⇄ Codex)**

| Usual loss | What akashic does |
|---|---|
| Thinking dropped | Reasoning can't be replayed natively across vendors because it is signed or encrypted per provider. akashic carries it as marked text the new model can read, shows it as reasoning in Codex's UI, and keeps the original in the share. `--reasoning drop` leaves it out. |
| Tool calls become text | Mapped onto the target's own tools: Bash ⇄ `exec_command`, Edit/Write ⇄ `apply_patch`, Read/Grep/Glob → shell equivalents. Only tools with no counterpart (web fetch, MCP) become text, together with their results. Every call is paired with a result, as both APIs require. |
| Long outputs cut off | Output over `--max-inline` (24 KB by default) keeps its head and tail inline, and the whole output is saved to a file whose path is in the transcript, so the agent can read all of it. Claude's own saved outputs move with the session. |
| Permissions lost | Claude `Bash(cmd:*)` rules become Codex `prefix_rule`s and back. acceptEdits/plan map to workspace-write/read-only sandboxes. All of it requires opt-in. |
| Code not included | See "What travels". |
| Compaction | Carried natively: Claude `compact_boundary` ⇄ Codex `compacted`. The new agent continues from the summary, and the history before it stays visible. |

**Security.** Each share is encrypted with XChaCha20-Poly1305 under a fresh 256-bit key. The key exists
only in the code, so the storage (a secret GitHub gist made with your `gh` login, or a file you send)
cannot read the share. Before packing, akashic:
- removes Claude Code bookkeeping that is not conversation: account and organization ids, raw API
  requests, cost and credential records, and file-history backups;
- scrubs secrets: cloud, GitHub, Anthropic, OpenAI and Slack tokens, private keys, JWTs, URL
  passwords, `password=` style assignments, secret-looking environment variable values, and your git
  email;
- leaves out `.env`, keys, credential files and `.claude/settings.local.json`.

Scrubbing is a safety net, not a guarantee. Read the preview before you confirm.

**Opening someone else's share is safe by design.** A share is data, never code:
- Files are written only inside the folder akashic creates (a fresh clone, or a new worktree), never
  through symlinks, never over existing files.
- Agent and tool settings (`.claude/`, `.codex/`, `.mcp.json`, `.envrc`, `.git/`) are never restored
  from a share. The sharer's permission rules apply only with `--apply-permissions`, after review.
- Commit ids, paths, folder names and timestamps from the share are validated before git or the file
  system sees them. Shared text is stripped of terminal control sequences before it is printed.

**Links.** A share link is `https://latentloop07.github.io/akashic-links/#<token>`: clickable in
Slack, mail and docs. The token carries the gist id and a 128-bit secret (the 256-bit key is derived
from it) in one base58 string. It sits after `#`, which browsers never send to a server, and the
landing page (`site/`, static, no network requests) only turns it into an "Open in terminal" button
(`akashic://<token>`) and a copyable command. The terminal accepts every form: the web link,
`akashic://<token>`, and older `akashic://open/g/…#…` links. `AKASHIC_LINK_BASE` points new links at
another landing page (empty: plain `akashic://` links).

## Guarantees

- **Nothing is lost.** The vault is append-only from akashic's side. If a source file is rewritten,
  the previous copy is kept as `<file>.v1`, `.v2`... Deleting, archiving or compressing the source
  never touches the vault.
- **Byte-exact.** Each vault file's SHA-256 is recorded; appends are verified against it before the
  new tail is copied.
- **Crash-safe.** New files are written to a temp file, fsynced and renamed. Index writes are
  idempotent, so a sync killed at any point resumes without duplicates or gaps. Tested by
  SIGKILL-ing syncs at random points.
- **Verifiable.** `akashic verify` re-hashes every vault file against its recorded SHA-256 and
  exits non-zero on corruption or loss, so it can run from cron or monitoring.
- **One sync at a time.** A lock file serializes `sync`, `watch`, the service and `reindex`.
- **Rebuildable index.** `akashic reindex` rebuilds everything from the vault alone, and produces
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
- Set `AKASHIC_PROFILE=1` to print where the writer spends its time.

## How it works

```
~/.claude/projects/**.jsonl ──────┐                      ┌─ vault/  exact bytes, never deleted, zstd when cold
~/.codex/sessions/**.jsonl(.zst) ─┼─ discover ─ mirror ──┤
~/.codex/archived_sessions/ ──────┘      (parallel)      └─ parse from cursor ─ writer ─ index.sqlite
```

1. **Discover** source files and compare size and mtime with the last sync; unchanged files are
   skipped without being read.
2. **Mirror** changed files into `~/.akashic/vault/<key>`. Codex rollouts are keyed by file name, so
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
Text longer than 64 KiB is truncated in the index only; `akashic raw` prints the original.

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
is created with `0700` permissions and nothing leaves your machine unless you run `akashic share`.
That command scrubs secrets, encrypts the share end to end, and asks before uploading.

## Development

```sh
cargo test     # unit + end-to-end tests over synthetic fixtures (no real transcripts)
cargo clippy --all-targets
scripts/live-compat.sh   # real Claude Code + Codex, all four directions (~30 s, uses your logins)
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
- [x] Share by code: end-to-end encrypted, opens in Claude Code or Codex, code and permissions included
- [x] Cross-harness conversion with native tool mapping, reasoning, long-output and compaction handling
- [x] Secret scrubbing before anything leaves the machine
- [x] Clickable https share links (static landing page; the key never reaches a server)
- [x] Nightly live compatibility check against the newest Claude Code and Codex
- [ ] Expiring shares; live read-only viewing
- [ ] Encrypted sync to a folder, S3/MinIO or a self-hosted server; merge across machines
- [ ] Cursor, Gemini CLI, Copilot CLI, OpenCode adapters
- [ ] Git links: sessions to the commits they produced
- [ ] MCP server: "you've solved this before" recall inside any agent

License: Apache-2.0
