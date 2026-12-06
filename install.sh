#!/bin/sh
# Install or update akashic, and optionally open a share, in one step.
#
#   curl -fsSL https://luna-prompts.github.io/akashic/install | sh                install / update
#   curl -fsSL https://luna-prompts.github.io/akashic/open | sh -s <token>        ...then open a share
#   ./install.sh [<link>]                                                          from a checkout
#
# 1. If akashic is missing or older than the latest release, installs the prebuilt release binary
#    for this platform (checksum verified), in place of the old one; otherwise builds from source.
#    An up-to-date install is left alone.
# 2. After an install or update, runs `akashic setup`: background archiving, the Claude Code
#    /akashic:share plugin, clickable links, and paste-to-open in zsh.
# 3. With a share link or token, opens it (asks: Claude Code, Codex, or read). In that case it
#    asks before installing or updating anything (AKASHIC_YES=1 skips the question).
set -eu

REPO="${AKASHIC_REPO:-luna-prompts/akashic}"
share="${1:-}"

say() { printf '  %s\n' "$*" >&2; }
# Opening a share: stay quiet unless something needs saying; akashic draws the screen.
die() { printf '  error: %s\n' "$*" >&2; exit 1; }

# The keyboard, even when this script arrives through a pipe: the terminal's own device (Codex
# can't read from /dev/tty on macOS), else /dev/tty.
TTY=$(ps -o tty= -p $$ 2>/dev/null | tr -d ' ')
case "$TTY" in
  "" | "?" | "??") TTY=/dev/tty ;;
  /dev/*) ;;
  *) TTY="/dev/$TTY" ;;
esac
(: <"$TTY") 2>/dev/null || TTY=""

paint() { if [ -z "${NO_COLOR:-}" ]; then printf '\033[%sm%s\033[0m' "$1" "$2"; else printf '%s' "$2"; fi; }

# menu <default> <option>...: an arrow-key menu on the terminal (as in akashic and Codex).
# Prints the chosen number; prints nothing when cancelled.
menu() {
  sel=$1; shift
  n=$#
  [ -n "$TTY" ] || return 0
  esc=$(printf '\033')
  old=$(stty -g <"$TTY") || return 0
  trap 'stty "$old" <"$TTY"; printf "\033[?25h\n" >&2; exit 130' INT
  stty -icanon -echo min 1 time 0 <"$TTY"
  printf '\033[?25l' >&2
  drawn=0 done=""
  while :; do
    # Draw (over the previous drawing).
    [ "$drawn" -gt 0 ] && printf '\033[%sA' "$drawn" >&2
    i=1
    for o in "$@"; do
      if [ "$i" -eq "$sel" ]; then
        printf '\r\033[2K%s %s\n' "$(paint '38;5;141' '›')" "$(paint '1;38;5;141' "$i. $o")" >&2
      else
        printf '\r\033[2K  %s\n' "$i. $o" >&2
      fi
      i=$((i + 1))
    done
    printf '\r\033[2K\n\r\033[2K  %s\n' "$(paint 2 '↑/↓ select · enter confirm · esc cancel')" >&2
    drawn=$((n + 2))
    [ -n "$done" ] && break
    # Read one key.
    key=$(dd bs=1 count=1 <"$TTY" 2>/dev/null)
    case "$key" in
      "") done=1 ;;  # Enter
      "$esc")
        stty min 0 time 1 <"$TTY"
        rest=$(dd bs=1 count=2 <"$TTY" 2>/dev/null)
        stty min 1 time 0 <"$TTY"
        case "$rest" in
          "[A" | OA) sel=$((sel > 1 ? sel - 1 : n)) ;;
          "[B" | OB) sel=$((sel < n ? sel + 1 : 1)) ;;
          "") sel=0; break ;;  # Esc
        esac
        ;;
      k) sel=$((sel > 1 ? sel - 1 : n)) ;;
      j) sel=$((sel < n ? sel + 1 : 1)) ;;
      q) sel=0; break ;;
      [1-9]) [ "$key" -le "$n" ] && { sel=$key; done=1; } ;;
    esac
  done
  stty "$old" <"$TTY"
  printf '\033[?25h' >&2
  trap - INT
  [ "$sel" -gt 0 ] && echo "$sel"
  return 0
}

# "1.2.3" -> comparable number (each part < 1000).
vnum() { echo "$1" | awk -F. '{ printf "%d", ($1 * 1000000) + ($2 * 1000) + $3 }'; }

[ -z "$share" ] && printf '\n  ◆ akashic\n\n' >&2

# ------------------------------------------------------------ what is here, what is current
current=""
for c in "$(command -v akashic 2>/dev/null || true)" "$HOME/.local/bin/akashic" "${CARGO_HOME:-$HOME/.cargo}/bin/akashic"; do
  if [ -n "$c" ] && [ -x "$c" ]; then current="$c"; break; fi
done
have=""
[ -n "$current" ] && have=$("$current" --version 2>/dev/null | awk '{print $2}')

# Latest release, from the redirect of /releases/latest (no API rate limit).
latest=""
if command -v curl >/dev/null 2>&1; then
  url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest" 2>/dev/null || true)
  case "$url" in */tag/v*) latest=${url##*/tag/v} ;; esac
fi

# Update in place, so the akashic already on PATH is the one that changes.
if [ -n "${AKASHIC_BIN_DIR:-}" ]; then
  BIN_DIR=$AKASHIC_BIN_DIR
elif [ -n "$current" ] && [ -w "$(dirname "$current")" ]; then
  BIN_DIR=$(dirname "$current")
else
  BIN_DIR="$HOME/.local/bin"
fi

need=1
if [ -n "$have" ] && { [ -z "$latest" ] || [ "$(vnum "$have")" -ge "$(vnum "$latest")" ]; }; then
  need=""
  [ -z "$share" ] && say "akashic $have is up to date"
fi
[ -n "${AKASHIC_FROM_SOURCE:-}" ] && need=1

# Opening a share installs nothing without a yes. (The plain install command is the yes.)
if [ -n "$need" ] && [ -n "$share" ] && [ -z "${AKASHIC_YES:-}" ]; then
  printf '\n  %s %s\n\n' "$(paint '38;5;141' '◆')" "$(paint 1 akashic)" >&2
  if [ -z "$have" ]; then
    say "$(paint 1 'Opening this conversation needs akashic.')"
    say "$(paint 2 "It isn't installed yet. It's open source: github.com/$REPO")"
    printf '\n' >&2
    if [ "$(menu 1 'Install akashic and open it' 'Cancel')" != 1 ]; then
      printf '\n' >&2
      say "Nothing was installed."
      exit 0
    fi
  else
    say "$(paint 1 "A newer akashic is available ($have → ${latest:-latest}).")"
    printf '\n' >&2
    [ "$(menu 1 'Update and open' "Open with $have")" = 1 ] || need=""
  fi
  printf '\n' >&2
fi

installed="$current"
if [ -n "$need" ]; then
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64)  target=aarch64-apple-darwin ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    Linux-x86_64)  target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
    *) target="" ;;
  esac
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  installed=""
  if [ -n "$share" ]; then
    if [ -n "$have" ]; then say "◦ updating akashic $have → ${latest:-latest}…"; else say "◦ installing akashic ${latest:-}…"; fi
  fi

  # Prebuilt release binary.
  if [ -n "$target" ] && [ -z "${AKASHIC_FROM_SOURCE:-}" ] && command -v curl >/dev/null 2>&1; then
    asset="akashic-$target.tar.gz"
    base="https://github.com/$REPO/releases/latest/download"
    if curl -fsSL "$base/$asset" -o "$tmp/$asset" 2>/dev/null \
      && curl -fsSL "$base/$asset.sha256" -o "$tmp/$asset.sha256" 2>/dev/null; then
      expected=$(cut -d' ' -f1 < "$tmp/$asset.sha256")
      if command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 "$tmp/$asset" | cut -d' ' -f1)
      else
        actual=$(sha256sum "$tmp/$asset" | cut -d' ' -f1)
      fi
      [ "$expected" = "$actual" ] || die "checksum mismatch for $asset"
      tar -xzf "$tmp/$asset" -C "$tmp"
      mkdir -p "$BIN_DIR"
      # Replace atomically: a running akashic keeps its old file.
      cp "$tmp/akashic" "$BIN_DIR/.akashic.new" && chmod 755 "$BIN_DIR/.akashic.new"
      mv -f "$BIN_DIR/.akashic.new" "$BIN_DIR/akashic"
      installed="$BIN_DIR/akashic"
    fi
  fi

  # Build from source.
  if [ -z "$installed" ]; then
    if ! command -v cargo >/dev/null 2>&1; then
      if [ -x "$HOME/.cargo/bin/cargo" ]; then
        PATH="$HOME/.cargo/bin:$PATH"
      else
        die "no prebuilt akashic for this platform and Rust is not installed. Install Rust from https://rustup.rs, then run this again."
      fi
    fi
    here=$(cd "$(dirname "$0")" 2>/dev/null && pwd || echo "")
    if [ -n "$here" ] && [ -f "$here/Cargo.toml" ] && grep -q '^name = "akashic"' "$here/Cargo.toml"; then
      say "building from $here (takes a minute the first time)"
      cargo install --locked --quiet --path "$here"
    else
      say "building from github.com/$REPO (takes a minute the first time)"
      cargo install --locked --quiet --git "https://github.com/$REPO" akashic
    fi
    installed="${CARGO_HOME:-$HOME/.cargo}/bin/akashic"
  fi

  now=$("$installed" --version 2>/dev/null | awk '{print $2}')
  if [ -z "$share" ]; then
    if [ -n "$have" ]; then say "updated akashic $have → $now"; else say "installed akashic $now"; fi
  fi

  # Wire it up. With a share to open, skip archiving existing history first: the background
  # service does that right after. (AKASHIC_SETUP_ARGS passes options, e.g. "--no-service".)
  quick=""
  if [ -n "$share" ] && "$installed" setup --quick --dry-run --no-service --no-claude --no-links --no-shell \
    </dev/null >/dev/null 2>&1; then
    quick="--quick"
  fi
  if [ -n "$share" ]; then
    # One line instead of setup's full report; show the report only if setup fails.
    # shellcheck disable=SC2086
    if log=$("$installed" setup $quick ${AKASHIC_SETUP_ARGS:-} </dev/null 2>&1); then
      if [ -n "$have" ]; then say "✓ akashic updated to $now"; else say "✓ akashic $now installed and set up"; fi
    else
      printf '%s\n' "$log" >&2
      say "setup did not finish; run: akashic setup"
    fi
  else
    # shellcheck disable=SC2086
    "$installed" setup $quick ${AKASHIC_SETUP_ARGS:-} </dev/null >&2 || say "setup did not finish; run: akashic setup"
  fi

  case ":$PATH:" in
    *":$(dirname "$installed"):"*) ;;
    *)
      case "${SHELL:-}" in
        */zsh) ;;  # setup's zsh integration adds it for new terminals
        *) say "add $(dirname "$installed") to your PATH so \`akashic\` is found in new terminals" ;;
      esac
      ;;
  esac
fi

# ------------------------------------------------------------ open the share
# `exec` skips the EXIT trap, so clean up now.
[ -n "${tmp:-}" ] && rm -rf "$tmp"
if [ -n "$share" ]; then
  case "$share" in
    akashic://* | https://* | ak1.*) ;;
    *) share="akashic://$share" ;;
  esac
  # Piped from curl, stdin is this script; akashic and the harness need the keyboard.
  [ -n "$TTY" ] && exec "$installed" open "$share" <"$TTY"
  exec "$installed" open "$share"
fi
