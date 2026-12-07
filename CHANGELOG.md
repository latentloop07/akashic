# Changelog

All notable changes are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.10] - 2026-12-07

### Added
- `$share` in Codex: pick **share** from the `$` menu and the link appears in the chat with no model
  turn, like `/akashic:share` in Claude Code. `akashic setup` installs it as a Codex plugin; Codex
  asks you to approve its hook once. `!akashic share` still works.

### Changed
- `akashic unshare` says that GitHub may serve a revoked share from its cache for a short while.

## [0.1.9] - 2026-12-06

### Fixed
- Editing an earlier prompt in Codex (Esc Esc) failed in opened conversations with
  "thread/revert only supports paginated threads". akashic now has Codex index the opened thread
  and migrate it to Codex's paginated format before resuming, so prompts can be edited as in any
  native Codex thread.
- Sharing a Codex thread after editing one of its prompts sent the old branch. akashic now shares
  the thread's current branch, together with the history before the edit.

## [0.1.8] - 2026-12-06

### Changed
- A redesigned terminal experience, after Codex's onboarding screens, with LunaPrompts branding:
  the LunaPrompts monogram drawn in braille beside "akashic · by LunaPrompts"; the shared
  conversation in a rounded panel with aligned details; two-line menu options with a description
  under each; a "Press enter to continue · ↑/↓ to choose · esc to cancel" footer; menus fold into
  one answered line once chosen. Narrow terminals and `NO_COLOR` get a compact version.
- The installer's install / update question uses the same branded screen and menu.
- The landing page and README carry the LunaPrompts mark.

## [0.1.7] - 2026-12-06

### Fixed
- Choosing Codex after pasting the share command crashed Codex on macOS ("reader source not set"):
  it was handed `/dev/tty` as its keyboard, which its terminal library can't poll. akashic and the
  installer now pass the terminal's own device.

### Changed
- Menus in the style of Codex's prompts: arrow keys (or j/k) to move, Enter to confirm, a number
  to pick, Esc to cancel. Used for choosing the harness, confirmations, and the installer's
  install / update question.
- A cleaner share card: title, one line of context, one line of what's included.

## [0.1.6] - 2026-12-06

### Changed
- `/akashic:share` and `akashic share` show only the title and the command to send.
- The share command asks before installing akashic ("akashic is needed to open this
  conversation. Install it now?") or updating it; nothing is installed without a yes.

## [0.1.5] - 2026-12-06

### Added
- The share command is copied to the clipboard automatically (`pbcopy`, `wl-copy`, `xclip` or
  `xsel`; `AKASHIC_NO_CLIPBOARD=1` turns it off).
- `akashic update` installs the latest release.
- `/install`: an install-only address, `curl -fsSL https://luna-prompts.github.io/akashic/install | sh`.

### Changed
- Opening a share from the one-line command is quiet: one status line while installing, nothing
  extra when akashic is already current.
- The harness menu defaults to one that is installed; when neither Claude Code nor Codex is, it
  defaults to reading and shows how to install each.
- Choosing a harness that isn't installed shows its install command.
- New terminals find `akashic` even when it was installed outside PATH (zsh integration).
- A bare share token is accepted (`akashic open <token>`), and a cut-off code or link gets a clear
  "copy the whole line again" message.

## [0.1.4] - 2026-12-06

### Changed
- **Shares print one command to send:**
  `curl -fsSL https://luna-prompts.github.io/akashic/open | sh -s <token>`. Pasted into any Mac or
  Linux terminal it installs or updates akashic as needed and opens the conversation; when akashic
  is already current it opens straight away. The link is still printed for chat apps and browsers.

## [0.1.3] - 2026-12-06

### Changed
- **One link for everyone.** Shares print just the link again. Its page has one **Open
  conversation** button: with akashic installed, the terminal opens straight into the
  conversation; without, the same click copies the install-and-open command, so it's one paste.

## [0.1.2] - 2026-12-06

### Added
- **One command for people without akashic.** Every share also prints
  `curl -fsSL https://luna-prompts.github.io/akashic/install.sh | sh -s <token>`: it installs akashic
  if it is missing, updates it if it is old, and opens the conversation. The landing page offers the
  same command behind one Copy button.

### Changed
- The installer updates an existing akashic in place, leaves an up-to-date one alone, and is served
  from the landing page (`https://luna-prompts.github.io/akashic/install.sh`).
- When opening a share right after installing, setup no longer archives the whole history first;
  the background service does that shortly after.

## [0.1.1] - 2026-12-06

### Changed
- The project moved to [luna-prompts/akashic](https://github.com/luna-prompts/akashic). Share links
  now point at `https://luna-prompts.github.io/akashic/`, served from this repository. Links made
  with 0.1.0 keep working: the old page redirects, and the CLI accepts them as before.

## [0.1.0] - 2026-12-06

### Added
- **Share by link.** `/akashic:share` in Claude Code, `!akashic share` in Codex, `akashic share`
  anywhere. End-to-end encrypted (XChaCha20-Poly1305), stored as a secret GitHub gist or a file.
- **Open in either harness.** Claude Code ⇄ Codex in both directions, with reasoning, native tool
  calls, long outputs, compaction and permissions carried over; the code (HEAD, unpushed commits,
  uncommitted changes, new files) restored into a fresh clone or worktree.
- Clickable `https://` links through a static landing page that never sees the key; `akashic://`
  links and paste-to-open in zsh.
- `akashic setup` / `akashic doctor`: Claude Code plugin, link handler, shell integration and
  background service in one step, with checks and fixes.
- Secret scrubbing and account-data removal before sharing; containment of hostile shares.
- Nightly live compatibility tests against the newest Claude Code and Codex releases.
- One-step installer with prebuilt binaries for macOS and Linux (x86-64, ARM).

### Archive (0.1)
- Lifetime, byte-exact vault of Claude Code and Codex conversations; incremental, parallel,
  crash-safe sync; SQLite + FTS5 index; `sessions`, `show`, `search`, `raw`, `export`, `status`,
  `verify`, `reindex`; launchd / systemd background service.

[Unreleased]: https://github.com/luna-prompts/akashic/compare/v0.1.10...HEAD
[0.1.10]: https://github.com/luna-prompts/akashic/compare/v0.1.9...v0.1.10
[0.1.9]: https://github.com/luna-prompts/akashic/compare/v0.1.8...v0.1.9
[0.1.8]: https://github.com/luna-prompts/akashic/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/luna-prompts/akashic/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/luna-prompts/akashic/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/luna-prompts/akashic/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/luna-prompts/akashic/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/luna-prompts/akashic/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/luna-prompts/akashic/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/luna-prompts/akashic/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/luna-prompts/akashic/releases/tag/v0.1.0
