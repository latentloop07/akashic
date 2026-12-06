# Contributing to akashic

Thanks for helping. Bug reports, fixes, documentation and adapters for new tools are all welcome.

## Getting started

```sh
git clone https://github.com/luna-prompts/akashic && cd akashic
cargo build
cargo test
```

Rust 1.89 or newer. Tests run on macOS and Linux.

Before you open a pull request:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs the same checks on Ubuntu and macOS, plus end-to-end runs of the built binary (sync,
share to a file, open in each harness, installer in an isolated home).

### Live compatibility

```sh
cargo build --release
scripts/live-compat.sh
```

drives the real Claude Code and Codex CLIs through all four directions (Claude → Claude, Claude →
Codex, Codex → Claude, Codex → Codex). Each source session reads a file holding a random code word;
the target resumes with tools disabled and must answer it from the carried-over conversation. It
uses your own logins, takes about 30 seconds and deletes the sessions it creates. Run it when you
touch conversion, `share` or `open`. CI runs it nightly against the newest releases.

## Ground rules

- **Never commit real transcripts.** Tests use small synthetic fixtures in `tests/fixtures/`. Real
  sessions contain source code, command output and often secrets. When a bug only reproduces with a
  real session, reduce it to a synthetic fixture with the same shape.
- **Nothing is ever lost.** The vault is append-only from akashic's side. Changes to `sync` must keep
  the guarantees in [docs/archive.md](docs/archive.md#guarantees); the lifetime tests in
  `tests/lifetime.rs` check them.
- **A share is data, never code.** Anything that reads a share must treat it as hostile: validate
  paths, ids and timestamps, never follow symlinks, never restore agent settings. Add a case to
  `malicious_bundles_are_contained` in `tests/share.rs` for any new field that reaches the file
  system or a subprocess.
- **Unknown input is kept, not fatal.** New line types from Claude Code or Codex are stored in the
  vault and skipped by the parser, so a new release never breaks a sync.

## Project layout

| Path | What it is |
|---|---|
| `src/sources/` | One module per tool: discover files, parse lines into the normalized schema |
| `src/vault.rs`, `src/sync.rs`, `src/store.rs` | Byte-exact vault, incremental parallel sync, SQLite + FTS5 index |
| `src/share/` | Bundles, encryption, secret scrubbing, code capture/restore, conversion between harnesses |
| `src/share_cmd.rs`, `src/ui.rs` | `share` / `open` / `unshare` commands and terminal presentation |
| `src/setup.rs`, `src/service.rs` | Claude Code plugin, link handler, zsh integration, background service |
| `site/` | Static landing page for share links (deployed to GitHub Pages by `.github/workflows/pages.yml`) |
| `tests/` | End-to-end tests over synthetic fixtures |
| `scripts/live-compat.sh` | Live test against the real CLIs |

## Adding a tool

A new tool needs:

1. **Archive:** a module in `src/sources/` with `discover()`, a `LineParser` and fixtures.
2. **Share from it:** a cleaner in `src/share/native.rs` that keeps conversation and drops account
   data, and a reader into the intermediate representation in `src/share/ir.rs`.
3. **Open in it:** a writer in `src/share/convert.rs`, and a launch command in `src/share/mod.rs`.
4. Tests in both directions against an existing tool, and the tool added to
   `scripts/live-compat.sh` if it has a non-interactive mode.

Take line shapes from the tool's source or real (private) sessions, never guess them, and note the
version you verified against.

## Pull requests

- Keep each pull request focused on one change, with tests.
- Describe what you verified, including live runs where relevant.
- By contributing, you agree that your contributions are licensed under the
  [Apache License 2.0](LICENSE).

## Reporting bugs

Open an issue with the akashic version (`akashic --version`), your OS, the Claude Code / Codex
versions, and what `akashic doctor` prints. **Do not attach real transcripts or share links** to
public issues. For security problems, follow [SECURITY.md](SECURITY.md) instead.
