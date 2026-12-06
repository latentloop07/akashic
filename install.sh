#!/bin/sh
# Install akashic and wire it up in one step.
#
#   ./install.sh            from a checkout
#   curl -fsSL https://raw.githubusercontent.com/latentloop07/akashic/main/install.sh | sh
#
# 1. Installs a prebuilt binary from the latest GitHub release when one exists for this
#    platform; otherwise builds from source with cargo.
# 2. Runs `akashic setup`: background archiving, the Claude Code /akashic:share plugin,
#    clickable akashic:// links, and paste-to-open in zsh.
set -eu

REPO="${AKASHIC_REPO:-latentloop07/akashic}"
BIN_DIR="${AKASHIC_BIN_DIR:-$HOME/.local/bin}"

say() { printf '  %s\n' "$*"; }
die() { printf '  error: %s\n' "$*" >&2; exit 1; }

printf '\n  akashic installer\n\n'

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)  target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Linux-x86_64)  target=x86_64-unknown-linux-gnu ;;
  Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
  *) target="" ;;
esac

installed=""
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# 1a. Prebuilt release binary (gh handles private repositories; curl handles public ones).
if [ -n "$target" ] && [ -z "${AKASHIC_FROM_SOURCE:-}" ]; then
  asset="akashic-$target.tar.gz"
  got=""
  if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
    gh release download --repo "$REPO" --pattern "$asset" --pattern "$asset.sha256" \
      --dir "$tmp" >/dev/null 2>&1 && got=1
  fi
  if [ -z "$got" ] && command -v curl >/dev/null 2>&1; then
    base="https://github.com/$REPO/releases/latest/download"
    curl -fsSL "$base/$asset" -o "$tmp/$asset" 2>/dev/null \
      && curl -fsSL "$base/$asset.sha256" -o "$tmp/$asset.sha256" 2>/dev/null && got=1
  fi
  if [ -n "$got" ]; then
    expected=$(cut -d' ' -f1 < "$tmp/$asset.sha256")
    if command -v shasum >/dev/null 2>&1; then
      actual=$(shasum -a 256 "$tmp/$asset" | cut -d' ' -f1)
    else
      actual=$(sha256sum "$tmp/$asset" | cut -d' ' -f1)
    fi
    [ "$expected" = "$actual" ] || die "checksum mismatch for $asset"
    tar -xzf "$tmp/$asset" -C "$tmp"
    mkdir -p "$BIN_DIR"
    install -m 755 "$tmp/akashic" "$BIN_DIR/akashic"
    installed="$BIN_DIR/akashic"
    say "installed release binary to $installed"
  fi
fi

# 1b. Build from source.
if [ -z "$installed" ]; then
  if ! command -v cargo >/dev/null 2>&1; then
    [ -x "$HOME/.cargo/bin/cargo" ] && PATH="$HOME/.cargo/bin:$PATH" \
      || die "no release binary for this platform and Rust is not installed. Install Rust from https://rustup.rs, then run this again."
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

# 2. Wire it up. (AKASHIC_SETUP_ARGS passes options through, e.g. "--no-service".)
# shellcheck disable=SC2086
"$installed" setup ${AKASHIC_SETUP_ARGS:-} </dev/null

case ":$PATH:" in
  *":$(dirname "$installed"):"*) ;;
  *) say "add $(dirname "$installed") to your PATH (e.g. in ~/.zshrc) so \`akashic\` is found" ;;
esac
