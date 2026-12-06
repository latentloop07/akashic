#!/usr/bin/env bash
# Live compatibility check against the real Claude Code and Codex CLIs.
#
# For each direction (Claude→Claude, Claude→Codex, Codex→Claude, Codex→Codex):
#   1. the source harness reads a file holding a random code word (a real tool call + output),
#   2. akashic shares the session to an encrypted file and opens it in the target harness,
#   3. the target harness resumes it with tools disabled and must answer the code word from
#      the carried-over conversation alone.
#
# Needs: `claude` and `codex` signed in (or ANTHROPIC_API_KEY / OPENAI_API_KEY), and an akashic
# binary (AKASHIC_BIN, default ./target/release/akashic). Optional: CLAUDE_MODEL, CODEX_MODEL.
# Sessions it creates in ~/.claude and ~/.codex are deleted on exit.
set -euo pipefail

AK="$(cd "$(dirname "${AKASHIC_BIN:-./target/release/akashic}")" && pwd)/$(basename "${AKASHIC_BIN:-akashic}")"
[ -x "$AK" ] || { echo "akashic binary not found: $AK" >&2; exit 2; }
CLAUDE_HOME="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
CODEX_HOME_DIR="${CODEX_HOME:-$HOME/.codex}"
work="$(mktemp -d "${TMPDIR:-/tmp}/akashic-live.XXXXXX")"
work="$(cd "$work" && pwd -P)"
created=()
failures=0

cleanup() {
  for id in "${created[@]:-}"; do
    [ -n "$id" ] || continue
    find "$CLAUDE_HOME/projects" -maxdepth 2 \( -name "$id.jsonl" -o -name "$id" \) -exec rm -rf {} + 2>/dev/null || true
    find "$CODEX_HOME_DIR/sessions" -name "rollout-*$id.jsonl" -delete 2>/dev/null || true
  done
  # Claude Code's per-project folders for the temporary directories (named after their path).
  local prefix
  prefix=$(printf '%s' "$work" | sed 's/[^A-Za-z0-9]/-/g')
  rm -rf "$CLAUDE_HOME/projects/$prefix"-* 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

claude_args=(--output-format json)
[ -n "${CLAUDE_MODEL:-}" ] && claude_args+=(--model "$CLAUDE_MODEL")
codex_args=(--skip-git-repo-check)
[ -n "${CODEX_MODEL:-}" ] && codex_args+=(-m "$CODEX_MODEL")

log() { printf '  %s\n' "$*"; }

# Start a session in $1 (claude|codex) that reads a file holding a fresh code word.
# Sets SEED_ID and SEED_WORD.
seed() {
  local harness=$1 dir word id
  word="LANTERN-$RANDOM-$RANDOM"
  dir="$work/src-$harness"
  mkdir -p "$dir"
  printf '%s\n' "$word" > "$dir/codeword.txt"
  # Exact instruction, so the code word is always in a tool output (not just an exit status).
  local ask="Read codeword.txt with a tool (in a shell: cat codeword.txt) so its contents appear in the output, then reply with only: noted."
  if [ "$harness" = claude ]; then
    id=$(cd "$dir" && claude -p "$ask" "${claude_args[@]}" --allowedTools Read </dev/null \
      | python3 -c 'import json,sys; print(json.load(sys.stdin)["session_id"])')
  else
    id=$(cd "$dir" && codex exec "${codex_args[@]}" --json -s read-only "$ask" </dev/null \
      | python3 -c '
import json, sys
for line in sys.stdin:
    try: e = json.loads(line)
    except ValueError: continue
    if e.get("type") == "thread.started": print(e["thread_id"])')
  fi
  [ -n "$id" ] || { echo "could not start a $harness session" >&2; return 1; }
  created+=("$id")
  SEED_ID=$id SEED_WORD=$word
}

# Share session $2 from harness $1, open it in $3, resume with tools off, check for $4.
check() {
  local from=$1 id=$2 to=$3 word=$4 name="$1 → $3" out key launch cwd new answer
  out=$("$AK" --home "$work/ak-share" share "$id" --file "$work/$from-$to.akashic" --no-code --yes 2>&1) \
    || { log "✗ $name: share failed"; echo "$out" | sed 's/^/      /'; return 1; }
  key=$(printf '%s\n' "$out" | grep -o -- '--key=[A-Za-z0-9_-]*' | head -1 | cut -d= -f2)
  launch=$("$AK" --home "$work/ak-open-$to" open "$work/$from-$to.akashic" --key="$key" \
    --in "$to" --dir "$work/dst-$from-$to" --no-launch --yes 2>"$work/open.err") \
    || { log "✗ $name: open failed"; sed 's/^/      /' "$work/open.err"; return 1; }
  if [[ "$launch" =~ cd\ ([^ ]+)\ \&\&\ (claude\ --resume|codex\ resume)\ ([0-9a-f-]+) ]]; then
    cwd=${BASH_REMATCH[1]}; new=${BASH_REMATCH[3]}
  else
    log "✗ $name: unexpected open output: $launch"; return 1
  fi
  created+=("$new")
  # Codex edits earlier prompts only in paginated threads; an opened thread must be one.
  if [ "$to" = codex ] && codex migrate-rollouts --help >/dev/null 2>&1; then
    local rollout
    rollout=$(find "$CODEX_HOME_DIR/sessions" -name "rollout-*-$new.jsonl" | head -1)
    if ! head -1 "$rollout" 2>/dev/null | grep -q '"history_mode":"paginated"'; then
      log "✗ $name: the opened Codex thread is not paginated (prompts could not be edited)"
      return 1
    fi
  fi
  local q="Without using any tools: what exact code word did codeword.txt contain earlier in this conversation? Reply with only the code word."
  if [ "$to" = claude ]; then
    answer=$(cd "$cwd" && claude -p --resume "$new" "$q" "${claude_args[@]}" \
      --disallowedTools Bash Read Glob Grep Write Edit </dev/null 2>&1 \
      | python3 -c 'import json,sys; d=sys.stdin.read()
try: print(json.loads(d).get("result",""))
except ValueError: print(d)') || true
  else
    answer=$(cd "$cwd" && codex exec "${codex_args[@]}" -s read-only -o "$work/last.txt" resume "$new" "$q" </dev/null >/dev/null 2>"$work/codex.err"; cat "$work/last.txt" 2>/dev/null || cat "$work/codex.err") || true
  fi
  if printf '%s' "$answer" | grep -q -- "$word"; then
    log "✓ $name"
  else
    log "✗ $name: expected $word, got: $(printf '%s' "$answer" | tr '\n' ' ' | cut -c1-300)"
    return 1
  fi
}

echo
log "akashic live compatibility · $("$AK" --version 2>/dev/null || echo akashic)"
log "claude $(claude --version 2>/dev/null | head -1) · $(codex --version 2>/dev/null | head -1)"
echo
seed claude; cid=$SEED_ID cword=$SEED_WORD
seed codex; xid=$SEED_ID xword=$SEED_WORD
for pair in "claude $cid claude $cword" "claude $cid codex $cword" \
            "codex $xid claude $xword" "codex $xid codex $xword"; do
  # shellcheck disable=SC2086
  check $pair || failures=$((failures + 1))
done
echo
if [ "$failures" -gt 0 ]; then
  log "$failures direction(s) failed"
  exit 1
fi
log "all directions passed"
