<div align="center">

# ◆ akashic

**Share an AI coding session with a link. Continue it in Claude Code or Codex, on any machine.**

[![CI](https://github.com/latentloop07/akashic/actions/workflows/ci.yml/badge.svg)](https://github.com/latentloop07/akashic/actions/workflows/ci.yml)
[![Live compatibility](https://github.com/latentloop07/akashic/actions/workflows/live.yml/badge.svg)](https://github.com/latentloop07/akashic/actions/workflows/live.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
![Platforms: macOS · Linux](https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Linux-lightgrey)

[Install](#install) · [Share a session](#share-a-session) · [Lifetime archive](#lifetime-archive) · [Security](#security) · [Docs](docs/)

<img src="docs/assets/demo.png" alt="Typing /akashic:share in Claude Code prints a link; pasting it on another machine offers Claude Code, Codex or read-only, and resumes the conversation with the code checked out." width="900">

</div>

---

Type `/akashic:share` in Claude Code and you get a link. Whoever opens it picks **Claude Code** or
**Codex**, and the conversation continues on their machine where you left off, with the code at
the same commit plus your uncommitted changes.

It is also a **lifetime archive**. Claude Code deletes transcripts after 30 days; akashic keeps a
byte-exact copy of every conversation, searchable in milliseconds.

## Why akashic

- **Any harness, both ways.** Claude Code ⇄ Codex, with thinking, tool calls, large outputs,
  compaction and permissions mapped onto the other tool's native formats, not flattened into text.
- **The code comes along.** HEAD, unpushed commits, uncommitted changes and new files, restored
  into a fresh clone or a worktree beside the opener's own checkout, never on top of it.
- **End-to-end encrypted.** The key lives only in the link; storage sees ciphertext. Secrets are
  scrubbed before anything leaves your machine.
- **Native, not a wrapper.** One command inside the agent: no model turn, no tokens, about a
  second. One click or paste to open.
- **Verified against the real tools.** Every direction is tested end to end against the newest
  Claude Code and Codex releases, every night.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/latentloop07/akashic/main/install.sh | sh
```

The installer uses a prebuilt binary when there is one for your platform (macOS and Linux, x86-64
and ARM) and otherwise builds from source with Cargo. It then runs `akashic setup`, which:

- adds `/akashic:share` to Claude Code (a plugin),
- makes share links open in your terminal when clicked,
- lets you paste a link into zsh and press Enter,
- starts background archiving (launchd on macOS, a systemd user timer on Linux).

Running it again is safe. `akashic doctor` checks every piece and says how to fix anything missing;
`akashic setup --uninstall` removes it all.

<details>
<summary>Install from a clone, or build manually</summary>

```sh
git clone https://github.com/latentloop07/akashic && ./akashic/install.sh
# or
cargo install --locked --git https://github.com/latentloop07/akashic
akashic setup
```

Requires Rust 1.89 or newer. Sharing by link needs the [GitHub CLI](https://cli.github.com) signed
in (`gh auth login`); opening a link needs nothing extra.

</details>

## Share a session

| Where you are | Type |
|---|---|
| Claude Code | `/akashic:share` |
| Codex | `!akashic share` |
| Any terminal | `akashic share` |

You get a link like:

```text
https://latentloop07.github.io/akashic-links/#5Kd3NBUAdUnhyzenEwVLy9pBKxSwXvE9FMPyR4UKZvpe
```

Send it anywhere. To open it, click it (or paste it into a terminal and press Enter) and pick a
harness:

```text
  Continue in
    1  Claude Code    native
    2  Codex          converted
    3  Read it        in this terminal, nothing written
```

```sh
akashic open <link> --in codex      # skip the question
akashic open 498068ab --in codex    # move one of your own sessions to the other harness
akashic share --file chat.akashic   # no upload: an encrypted file, plus a key to send separately
akashic unshare <link>              # revoke
```

**[Sharing guide →](docs/sharing.md)** What travels, how the harnesses are bridged, the link format
and the full security model.

## Lifetime archive

```sh
akashic sessions                    # every conversation, newest first
akashic search "circuit breaker"    # full-text search across all of them
akashic show 498068ab               # read one (id or unique prefix)
akashic export 498068ab > s.jsonl   # normalized JSONL
akashic status                      # totals, disk use, history that survives only in akashic
akashic verify                      # re-hash the vault to detect corruption
```

- **Nothing is lost.** Append-only vault; rewritten source files keep their previous versions.
- **Byte-exact and verifiable.** Every file's SHA-256 is recorded and checked.
- **Crash-safe.** Tested by killing syncs at random points; they resume without gaps or duplicates.
- **Fast.** 2.4 GB / 1.5M messages import in 14 s; a no-op re-sync takes 0.04 s; searches return in
  under 50 ms.

**[Archive guide →](docs/archive.md)** Commands, guarantees, architecture, schema and benchmarks.

## Security

- Shares are encrypted with XChaCha20-Poly1305 under a key derived from a 128-bit secret that exists
  only in the link. The part after `#` never reaches any server, including the landing page.
- Before packing, akashic removes account identifiers and harness bookkeeping, scrubs tokens, keys,
  passwords and secret-looking environment values, and leaves out `.env` and credential files. You
  see a preview and confirm before anything is uploaded.
- Opening a share never runs code from it, never writes outside the folder akashic creates, and
  never restores agent settings (`.claude/`, `.codex/`, `.mcp.json`). The sharer's permission rules
  apply only if you review and accept them.
- The archive stays on your machine (`~/.akashic`, mode `0700`). Nothing leaves unless you share.

Found a vulnerability? Please report it privately; see [SECURITY.md](SECURITY.md).

## Supported tools

| | Archive | Share from | Open in |
|---|:-:|:-:|:-:|
| Claude Code | ✓ sessions and subagents | ✓ `/akashic:share` | ✓ |
| Codex CLI | ✓ including compressed and archived rollouts | ✓ `!akashic share` | ✓ |

Verified with Claude Code 2.1 and Codex CLI 0.174, and nightly against the newest releases. Gemini
CLI, Cursor, OpenCode and Copilot CLI are on the [roadmap](#roadmap). Each new tool is one reader
and one writer on top of a shared schema, and contributions are welcome.

## Roadmap

- [x] Lifetime archive for Claude Code and Codex: vault, index, search, export, background service
- [x] Share by link: end-to-end encrypted, code and permissions included
- [x] Cross-harness conversion with native tools, reasoning, long outputs and compaction
- [x] Clickable links, in-agent sharing, nightly live compatibility tests
- [ ] Fit very long sessions to the target model's context window
- [ ] Living links: follow a session as it continues; read-only live view
- [ ] `akashic recall`: let agents search your past sessions (MCP)
- [ ] Gemini CLI, Cursor, OpenCode and Copilot CLI
- [ ] Homebrew, signed macOS binaries, Windows

## Contributing

Bug reports, fixes and adapters for new tools are all welcome. Start with
[CONTRIBUTING.md](CONTRIBUTING.md). The short version:

```sh
cargo test                                  # unit + end-to-end tests on synthetic fixtures
cargo clippy --all-targets -- -D warnings
scripts/live-compat.sh                      # optional: real Claude Code + Codex (~30 s)
```

## License

[Apache License 2.0](LICENSE).

akashic is an independent project, not affiliated with Anthropic or OpenAI. Claude Code and Codex
are trademarks of their respective owners.
