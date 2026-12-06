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

# The LunaPrompts monogram and the product name, as akashic draws them.
brand() {
  if [ -n "${NO_COLOR:-}" ] || [ "$(tput cols 2>/dev/null || echo 80)" -lt 64 ]; then
    printf '\n  %s %s %s  %s\n\n' "$(paint '38;5;141' '◆')" "$(paint 1 akashic)" "$(paint 2 'by LunaPrompts')" "$(paint 2 "$1")" >&2
    return
  fi
  printf '\n' >&2
  printf '  %s\n' '⢤⣤⢠⣤⠄   ⢤⣤⣤⣤⣤⣤⣤⣤⡀' >&2
  printf '  %s     %s\n' '⢸⣿⠸⡃    ⢸⣿⢰⡶⠶⠶⠶⣮⡻⣧' "$(paint 1 akashic)" >&2
  printf '  %s    %s\n' '⠘⣫⡾⠇    ⢸⣿⢸⡇   ⣸⡇⣿⠇' "$(paint 2 'by LunaPrompts')" >&2
  printf '  %s\n' '⠸⢟⣴⠇    ⢸⣿⢸⡇⠶⠶⠾⣛⣴⠟' >&2
  printf '  %s      %s\n' '⢰⠟⢡⡆    ⠸⠟⢸⡇⠛⠛⠛⠉⠁' "$1" >&2
  printf '  %s\n' '⢠⣿⠸⠷⠶⠶⠶⠶⢶⣿⢸⡇' >&2
  printf '  %s\n\n' '⠚⠛⠛⠛⠛⠛⠛⠛⠛⠛⠘⠓⠂' >&2
}

# menu <question> <default> <label> <detail> [<label> <detail>]...: a question with an arrow-key
# menu, as in akashic and Codex. Prints the chosen number; prints nothing when cancelled.
menu() {
  question=$1 sel=$2; shift 2
  n=$(($# / 2))
  [ -n "$TTY" ] || return 0
  esc=$(printf '\033')
  old=$(stty -g <"$TTY") || return 0
  trap 'stty "$old" <"$TTY"; printf "\033[?25h\n" >&2; exit 130' INT
  stty -icanon -echo min 1 time 0 <"$TTY"
  printf '\033[?25l' >&2
  drawn=0 done=""
  draw() {  # draw <text> over the previous drawing
    [ "$drawn" -gt 0 ] && printf '\033[%sA\r\033[J' "$drawn" >&2
    printf '%s\n' "$1" | sed 's/$/\r/' >&2
    drawn=$(printf '%s\n' "$1" | wc -l | tr -d ' ')
  }
  while :; do
    out="  $(paint 1 "$question")
"
    j=1
    while [ "$j" -le "$n" ]; do
      eval "label=\${$((j * 2 - 1))} detail=\${$((j * 2))}"
      if [ "$j" -eq "$sel" ]; then
        out="$out
  $(paint '38;5;141' "›") $(paint '38;5;141' "$j.") $(paint '1;38;5;141' "$label")
       $(paint '38;5;141' "$detail")"
      else
        out="$out
    $(paint 2 "$j.") $label
       $(paint 2 "$detail")"
      fi
      [ "$j" -lt "$n" ] && out="$out
"
      j=$((j + 1))
    done
    out="$out

  $(paint 2 'Press ')enter$(paint 2 ' to continue · ')↑/↓$(paint 2 ' to choose · ')esc$(paint 2 ' to cancel')"
    draw "$out"
    [ -n "$done" ] && break
    key=$(dd bs=1 count=1 <"$TTY" 2>/dev/null)
    case "$key" in
      "") done=1 ;;  # Enter
      "$esc")
        stty min 0 time 1 <"$TTY"
        seq=$(dd bs=1 count=2 <"$TTY" 2>/dev/null)
        stty min 1 time 0 <"$TTY"
        case "$seq" in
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
  # Fold the menu into one answered line.
  if [ "$sel" -gt 0 ]; then
    eval "answer=\${$((sel * 2 - 1))}"
    draw "  $(paint 32 ✓) $question  $(paint 1 "$answer")"
  else
    draw "  $(paint 2 ✗) $question  $(paint 2 cancelled)"
  fi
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
  brand "A conversation was shared with you"
  if [ -z "$have" ]; then
    say "Opening it needs akashic, which isn't installed on this computer yet."
    say "$(paint 2 "Open source, from LunaPrompts: github.com/$REPO")"
    printf '\n' >&2
    if [ "$(menu 'Install akashic?' 1 \
      'Install and open the conversation' 'About 10 seconds; nothing else changes' \
      'Cancel' 'Nothing is installed')" != 1 ]; then
      printf '\n' >&2
      say "$(paint 2 'Nothing was installed.')"
      printf '\n' >&2
      exit 0
    fi
  else
    say "A newer akashic is available: $have → ${latest:-latest}."
    printf '\n' >&2
    [ "$(menu 'Update akashic?' 1 \
      'Update and open' "Installs ${latest:-the latest} in place" \
      "Open with $have" 'Skip the update this time')" = 1 ] || need=""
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
