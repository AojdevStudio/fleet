#!/usr/bin/env bash
# Drive Runner Dashboard's browser preview (Vite + the demo fixture) in an isolated run.
#
#   verify.sh launch                         start Vite on a free port and a private browser session
#   VRD_RUN=<id> verify.sh doctor            read-only health check of that run
#   VRD_RUN=<id> verify.sh browser <args>    agent-browser, bound to the run's session
#   VRD_RUN=<id> verify.sh capture <feature> <label>   save proof into the evidence folder
#   VRD_RUN=<id> verify.sh cleanup           stop what launch started; keep the evidence
#   verify.sh runs                           list runs whose state is still on disk
#
# A run never touches the desktop app, its data folder, the local API port, the user's own
# Vite on 5487, real hosts or GitHub. Cleanup stops only the processes this run started.
# PORT, PID, URL, SESSION and REV come from the run's run.env, loaded by load_state.
# shellcheck disable=SC2153
set -euo pipefail

SKILL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
REPO="$(git -C "$SKILL_DIR" rev-parse --show-toplevel)"
if [ -z "${VRD_ROOT:-}" ]; then
  if [ -d /Volumes/AgentStorage ]; then VRD_ROOT=/Volumes/AgentStorage/scratch/verify-runner-dashboard
  else VRD_ROOT="${TMPDIR:-/tmp}/verify-runner-dashboard"; fi
fi
PORT_FIRST=5600
PORT_LAST=5699

die() { echo "verify: $*" >&2; exit 1; }
need_run() { [ -n "${VRD_RUN:-}" ] || die "set VRD_RUN to the id that launch printed"; }
run_dir() { echo "$VRD_ROOT/runs/$VRD_RUN"; }
evidence_dir() { echo "$VRD_ROOT/evidence/$VRD_RUN"; }

load_state() {
  need_run
  local state
  state="$(run_dir)/run.env"
  [ -f "$state" ] || die "no state for run $VRD_RUN at $state (already cleaned up?)"
  # shellcheck source=/dev/null
  . "$state"
}

port_listener() { lsof -nP -t -iTCP:"$1" -sTCP:LISTEN 2>/dev/null || true; }

descendants() {
  local child
  for child in $(pgrep -P "$1" 2>/dev/null || true); do
    echo "$child"
    descendants "$child"
  done
}

ab() { agent-browser --session "$SESSION" "$@"; }

cmd_launch() {
  command -v agent-browser >/dev/null || die "agent-browser is not on PATH (bun add -g agent-browser, then agent-browser install)"
  [ -x "$REPO/node_modules/.bin/vite" ] || (cd "$REPO" && pnpm install --frozen-lockfile)

  VRD_RUN="$(date +%Y%m%d-%H%M%S)-$$-$RANDOM"
  local dir port pid url
  dir="$(run_dir)"
  [ ! -e "$dir" ] && [ ! -e "$(evidence_dir)" ] || die "run $VRD_RUN already exists under $VRD_ROOT"
  mkdir -p "$dir" "$(evidence_dir)"

  port=""
  for candidate in $(seq "$PORT_FIRST" "$PORT_LAST"); do
    if [ -z "$(port_listener "$candidate")" ]; then port="$candidate"; break; fi
  done
  [ -n "$port" ] || die "no free port in $PORT_FIRST-$PORT_LAST"

  (cd "$REPO" && exec nohup node node_modules/vite/bin/vite.js --host 127.0.0.1 --port "$port" --strictPort \
    >"$dir/vite.log" 2>&1 </dev/null) &
  pid=$!
  url="http://127.0.0.1:$port/"
  cat >"$dir/run.env" <<EOF
VRD_RUN='$VRD_RUN'
PORT='$port'
PID='$pid'
URL='$url'
SESSION='vrd-$VRD_RUN'
REPO='$REPO'
REV='$(git -C "$REPO" rev-parse HEAD)'
EOF
  load_state

  local i
  for i in $(seq 1 60); do
    if ! kill -0 "$PID" 2>/dev/null; then
      cat "$dir/vite.log" >&2
      cmd_cleanup >&2 || true
      die "Vite exited before it was ready"
    fi
    curl -fsS "$URL" 2>/dev/null | grep -q '<title>Runner Dashboard</title>' && break
    [ "$i" -lt 60 ] || { cmd_cleanup >&2 || true; die "Vite did not answer on $URL within 30 seconds"; }
    sleep 0.5
  done

  ab set viewport 1440 900 >/dev/null
  ab open "$URL" >/dev/null
  if ! ab wait 'aside[aria-label="Fleet navigation"]' >/dev/null; then
    cmd_cleanup >&2 || true
    die "the page loaded but the sidebar never rendered"
  fi

  echo "VRD_RUN=$VRD_RUN"
  echo "url:      $URL"
  echo "session:  $SESSION"
  echo "evidence: $(evidence_dir)"
}

cmd_doctor() {
  load_state
  local fail=0 command sidebar='aside[aria-label="Fleet navigation"]'
  check() {
    local label="$1"
    shift
    if "$@"; then echo "ok    $label"; else echo "FAIL  $label"; fail=1; fi
  }
  is_this_vite() { [[ "$command" == *vite.js*"--port $PORT"* ]]; }
  serves_dashboard() { curl -fsS "$URL" | grep -q '<title>Runner Dashboard</title>'; }
  sidebar_visible() { ab is visible "$sidebar" 2>/dev/null | grep -q true; }
  shows_demo() { ab get text "$sidebar" 2>/dev/null | grep -q 'Demo · fictional machines'; }

  command="$(ps -o command= -p "$PID" 2>/dev/null || true)"
  check "Vite process $PID is alive" test -n "$command"
  check "process $PID is this run's Vite" is_this_vite
  check "port $PORT is owned by process $PID" test "$(port_listener "$PORT")" = "$PID"
  check "$URL serves Runner Dashboard" serves_dashboard
  check "browser session $SESSION is on $URL" \
    test "$(ab get url 2>/dev/null | tr -d '[:space:]' | sed 's/#.*//')" = "$URL"
  check "sidebar rendered" sidebar_visible
  check "demo data, not live (footer says fictional machines)" shows_demo
  echo "      checkout $REPO at $REV$(git -C "$REPO" diff --quiet HEAD -- || echo ' + uncommitted edits')"
  return "$fail"
}

cmd_browser() {
  load_state
  ab "$@"
}

cmd_capture() {
  load_state
  [ $# -eq 2 ] || die "usage: capture <feature-id> <label>"
  local out label="$2"
  out="$(evidence_dir)/$1"
  mkdir -p "$out"
  ab screenshot "$out/$label.png" >/dev/null
  ab snapshot -c >"$out/$label.aria.txt"
  ab get text main >"$out/$label.main.txt"
  ab network requests 2>/dev/null | grep -Eo 'https?://[^/ ]+' | sort | uniq -c >"$out/$label.hosts.txt" || true
  printf '%s\t%s\t%s\t%s\t%s\n' "$(date -u +%FT%TZ)" "$1" "$label" "$(ab get url | tr -d '[:space:]')" "$REV" \
    >>"$(evidence_dir)/manifest.tsv"
  if grep -v "http://127.0.0.1:$PORT\$" "$out/$label.hosts.txt" | grep -q .; then
    echo "verify: the page contacted a host other than 127.0.0.1:$PORT, see $out/$label.hosts.txt" >&2
  fi
  ls -1 "$out/$label".*
}

cmd_cleanup() {
  load_state
  local pids p left=""
  ab close >/dev/null 2>&1 || true
  pids="$(descendants "$PID" | tr '\n' ' ')$PID"
  for p in $pids; do kill "$p" 2>/dev/null || true; done
  for _ in $(seq 1 20); do
    left=""
    for p in $pids; do kill -0 "$p" 2>/dev/null && left="$left $p"; done
    [ -z "$left" ] && break
    sleep 0.25
  done
  for p in $left; do kill -9 "$p" 2>/dev/null || true; done
  [ -z "$(port_listener "$PORT")" ] || die "port $PORT is still listening after cleanup"
  if agent-browser session list 2>/dev/null | grep -q "$SESSION"; then die "browser session $SESSION is still open"; fi
  rm -rf "$(run_dir)"
  echo "stopped run $VRD_RUN (processes: $pids), port $PORT is free"
  echo "evidence kept: $(evidence_dir)"
}

cmd_runs() {
  local state
  for state in "$VRD_ROOT"/runs/*/run.env; do
    [ -f "$state" ] || { echo "no runs on disk under $VRD_ROOT/runs"; return 0; }
    # shellcheck source=/dev/null
    ( . "$state"; printf '%s  port %s  pid %s  %s\n' "$VRD_RUN" "$PORT" "$PID" \
        "$(kill -0 "$PID" 2>/dev/null && echo running || echo stopped)" )
  done
}

case "${1:-}" in
  launch) shift; cmd_launch "$@" ;;
  doctor) shift; cmd_doctor "$@" ;;
  browser) shift; cmd_browser "$@" ;;
  capture) shift; cmd_capture "$@" ;;
  cleanup) shift; cmd_cleanup "$@" ;;
  runs) shift; cmd_runs "$@" ;;
  *) sed -n '2,12p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
