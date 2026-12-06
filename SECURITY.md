# Security policy

akashic handles conversations that can contain source code and secrets, and it opens data that
other people send. Security reports are taken seriously and handled first.

## Reporting a vulnerability

Please **do not open a public issue**. Report privately through GitHub:
**[Security → Report a vulnerability](https://github.com/luna-prompts/akashic/security/advisories/new)**.

Include what you found, how to reproduce it, and the impact you see. You can expect an
acknowledgement within 3 days and a fix or mitigation plan within 14 days for confirmed issues. You
will be credited in the advisory unless you prefer otherwise.

## Supported versions

Fixes are released for the latest version. Please reproduce on the newest release before reporting.

## Threat model

**In scope:**

- **Confidentiality of shares.** Shares are sealed with XChaCha20-Poly1305 under a key derived from
  a 128-bit secret that exists only in the link. Storage (a secret GitHub gist, or a file) and the
  landing page must never be able to read a share. The landing page receives no part of the link
  after `#` and makes no network requests.
- **Opening a hostile share.** A crafted share must not write outside the folder akashic creates,
  follow symlinks, overwrite existing files, restore agent or tool settings (`.claude/`, `.codex/`,
  `.mcp.json`, `.envrc`, `.git/`), apply permission rules without review, inject terminal escape
  sequences, or pass unvalidated values to git or a shell.
- **Leaking the sharer's data.** Account identifiers, harness bookkeeping and credential files must
  not be included. Secret scrubbing is best effort, and the share preview exists so the sharer can
  check, but a secret pattern that is reliably missed is worth reporting.
- **The local archive.** `~/.akashic` is created with mode `0700`; nothing leaves the machine
  unless the user runs `akashic share`.

**Out of scope:**

- Someone who has the full link reading the share: the link *is* the key, by design. Revoke with
  `akashic unshare`.
- What the receiving agent does after the conversation is resumed; that is governed by the
  receiver's own Claude Code / Codex permission settings.
- Attacks that require local access to the user's account.
