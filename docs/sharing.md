# Sharing sessions

One link carries a conversation — and the code it was working on — to anyone, on any machine,
into the harness they choose.

- [Share](#share)
- [Open](#open)
- [What travels](#what-travels)
- [Crossing harnesses](#crossing-harnesses-claude-code--codex)
- [Links](#links)
- [Security model](#security-model)
- [Commands](#commands)

## Share

| In | Type | What happens |
|---|---|---|
| Claude Code | `/akashic:share` | A prompt hook shares the session up to this point and prints the link in the chat. No model turn, no tokens, about a second. |
| Codex | `$share` | Pick **share** from the menu and press Enter. The same kind of prompt hook answers, with no model turn. |
| Codex, without the plugin | `!akashic share` | Codex runs it as a shell command (no model turn); akashic finds the thread through `CODEX_THREAD_ID`. |
| Any terminal | `akashic share [session]` | Shows a preview of exactly what will leave the machine and asks before uploading. |

`/share` itself is Claude Code's built-in bug-report command, so the plugin's command is
namespaced. Codex's slash commands are built in and cannot be extended, so there it is a plugin skill
in the `$` menu. Codex runs a hook only after you approve it: choose **Trust** when it shows "Hooks
need review" (once), or use `/hooks`. Without approval, `$share` still works through a model turn.
Installing akashic by opening a share skips the Codex plugin; `akashic setup` adds it.

`share` reads the session from the akashic vault, so it works even after the agent has deleted its
own copy. `/akashic:share no-code` (or `$akashic:share no-code`) leaves the code out.

## Open

A share prints one command. Pasted into any Mac or Linux terminal, it opens the conversation:

```sh
curl -fsSL https://luna-prompts.github.io/akashic/open | sh -s <token>
```

It installs or updates akashic (prebuilt binary, checksum verified), sets it up without first
archiving the opener's whole history (the background service does that right after), and opens the
share. The token is passed to the script as an argument; it never goes into a URL.

The share also prints a link, `https://luna-prompts.github.io/akashic/#<token>`, for chat apps and
browsers. Its page has an **Open conversation** button (with akashic installed, the terminal opens
directly; without, it copies the command above). With akashic, the link can also be pasted into a
terminal:

```text
$ https://luna-prompts.github.io/akashic/#5Kd3NBUAdUnhyzenEwVLy9pBKxSwXvE9FMPyR4UKZvpe

  Where do you want to continue?

› 1. Claude Code  native, exactly as it was
  2. Codex        converted from Claude Code
  3. Read it      here in the terminal, nothing written
```

akashic writes a native session for the chosen harness, puts the code in place and starts the agent.
The conversation resumes from where the share was made.

## What travels

| | |
|---|---|
| **Conversation** | The full active branch, with subagents, compaction and saved large outputs. The same harness gets it natively (Claude thinking keeps its signatures). |
| **Code** | HEAD commit, unpushed commits (as a git bundle), uncommitted changes (binary-safe patch) and new files. The opener gets a fresh clone, or a new worktree beside their existing clone, on a new `akashic/<tag>` branch. Their own checkout is never touched. |
| **Permissions** | Allow/deny rules and the permission mode, applied only with `--apply-permissions` after review. Bypass modes are never carried over. |

## Crossing harnesses (Claude Code ⇄ Codex)

| Usual loss | What akashic does |
|---|---|
| Thinking dropped | Reasoning is signed or encrypted per provider, so it can't be replayed natively across vendors. akashic carries it as marked text the new model can read, shows it as reasoning in Codex's UI, and keeps the original in the share. `--reasoning drop` leaves it out. |
| Tool calls become text | Mapped onto the target's own tools: Bash ⇄ `exec_command`, Edit/Write ⇄ `apply_patch`, Read/Grep/Glob → shell equivalents. Only tools with no counterpart (web fetch, MCP) become text, together with their results. Every call is paired with a result, as both APIs require. |
| Long outputs cut off | Output over `--max-inline` (24 KB by default) keeps its head and tail inline, and the whole output is saved to a file whose path is in the transcript, so the agent can read all of it. Claude's own saved outputs move with the session. |
| Permissions lost | Claude `Bash(cmd:*)` rules become Codex `prefix_rule`s and back; acceptEdits/plan map to workspace-write/read-only sandboxes. Opt-in only. |
| Compaction | Carried natively: Claude `compact_boundary` ⇄ Codex `compacted`. The new agent continues from the summary, and the history before it stays visible. |

All four directions are verified against the real CLIs by
[`scripts/live-compat.sh`](../scripts/live-compat.sh), nightly in CI against the newest releases.

## Links

```text
https://luna-prompts.github.io/akashic/#<token>
```

The token is base58 of `version | gist id | 128-bit secret`, about 45 characters. It sits after `#`,
which browsers never send to a server. The [landing page](../site) is static, makes no network
requests, and only turns the token into an **Open in terminal** button (`akashic://<token>`) and a
copyable command.

The terminal accepts every form: the web link (on any host), `akashic://<token>`, and older
`akashic://open/g/<gist>#<key>` / `ak1.g.<gist>.<key>` links. `AKASHIC_LINK_BASE` points new links at
another landing page; set it empty for plain `akashic://` links.

## Security model

**Encryption.** Each share is sealed with XChaCha20-Poly1305 under a 256-bit key derived (SHA-256,
domain-separated) from a fresh 128-bit random secret. The secret exists only in the link, so the
storage — a secret GitHub gist created with your `gh` login, or a file you send — holds ciphertext
it cannot read. Tampering is detected by the AEAD tag.

**What is removed before packing.**
- Claude Code bookkeeping that is not conversation: account and organization ids, raw API requests,
  cost and credential records, file-history backups. Codex account ids and `world_state` (connected
  apps, file system layout).
- Secrets: cloud, GitHub, Anthropic, OpenAI, Slack, Stripe and npm tokens, private keys, JWTs, URL
  passwords, `password=`-style assignments, secret-looking environment variable values, and your git
  email.
- `.env` files, keys, credential files and `.claude/settings.local.json`.

Scrubbing is a safety net, not a guarantee. Read the preview before you confirm.

**Opening someone else's share is safe by design.** A share is data, never code:
- Files are written only inside the folder akashic creates (a fresh clone or a new worktree), never
  through symlinks, never over existing files.
- Agent and tool settings (`.claude/`, `.codex/`, `.mcp.json`, `.envrc`, `.git/`) are never restored
  from a share. The sharer's permission rules apply only with `--apply-permissions`, after review.
- Commit ids, paths, folder names and timestamps from the share are validated before git or the file
  system sees them. Shared text is stripped of terminal control sequences before it is printed.

**Revocation.** `akashic unshare <link>` deletes the gist; the link stops working once GitHub's
short-lived cache expires, usually within a few minutes. Anyone who already
opened it keeps their copy.

## Commands

```sh
akashic share [session]                 # preview, confirm, upload; prints the link
akashic share --file chat.akashic       # no upload: an encrypted file plus a key to send separately
akashic open <link>                     # asks: Claude Code, Codex, or read
akashic open <link> --in codex          # pick the harness directly; --in view to read it here
akashic open 498068ab --in codex        # one of your own sessions, in the other harness
akashic open <link> --no-launch         # prepare everything, print the resume command
akashic unshare <link>                  # revoke
```
