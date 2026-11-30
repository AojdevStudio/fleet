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
# PORT, PID, URL, SESSION, REPO and REV come from the run's run.env, loaded by load_state.
# shellcheck disable=SC2153
set -euo pipefail

SKILL_DIR="$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
REPO="$(git -C "$SKILL_DIR" rev-parse --show-toplevel)"
tmp_root="${TMPDIR:-/tmp}"
VRD_ROOT="${VRD_ROOT:-${tmp_root%/}/verify-runner-dashboard}"
PORT_FIRST=5600
PORT_LAST=5699

die() { echo "verify: $*" >&2; exit 1; }
need_run() { [ -n "${VRD_RUN:-}" ] || die "set VRD_RUN to the id that launch printed"; }
run_dir() { echo "$VRD_ROOT/runs/$VRD_RUN"; }
evidence_dir() { echo "$VRD_ROOT/evidence/$VRD_RUN"; }
port_lock() { echo "$VRD_ROOT/ports/$1"; }

load_state() {
  need_run
  local state
  state="$(run_dir)/run.env"
  [ -f "$state" ] || die "no state for run $VRD_RUN at $state (already cleaned up?)"
  # shellcheck source=/dev/null
  . "$state"
}

write_state() {
  local name
  for name in VRD_RUN PORT PID URL SESSION REPO REV; do
    printf '%s=%q\n' "$name" "${!name}"
  done >"$(run_dir)/run.env.tmp"
  mv "$(run_dir)/run.env.tmp" "$(run_dir)/run.env"
}

port_listener() { lsof -nP -t -iTCP:"$1" -sTCP:LISTEN 2>/dev/null || true; }

# A port is reserved by a symlink named for it that points at the owning run's id. ln fails when
# the link exists, so two launches never reserve one port. A link whose run folder is gone is stale.
reserve_port() {
  local lock owner
  lock="$(port_lock "$1")"
  mkdir -p "$VRD_ROOT/ports"
  ln -sn "$VRD_RUN" "$lock" 2>/dev/null && return 0
  owner="$(readlink "$lock" 2>/dev/null)" || return 1
  [ ! -d "$VRD_ROOT/runs/$owner" ] || return 1
  [ "$(readlink "$lock" 2>/dev/null)" = "$owner" ] && rm -f "$lock"
  ln -sn "$VRD_RUN" "$lock" 2>/dev/null
}

release_port() {
  local lock
  lock="$(port_lock "$1")"
  if [ "$(readlink "$lock" 2>/dev/null)" = "$VRD_RUN" ]; then rm -f "$lock"; fi
}

descendants() {
  local child
  for child in $(pgrep -P "$1" 2>/dev/null || true); do
    echo "$child"
    descendants "$child"
  done
}

# Stops a process and its descendants. Prints the PIDs it signaled. Fails when one survives SIGKILL.
stop_tree() {
  local pids p left=""
  pids="$(descendants "$1" | tr '\n' ' ')$1"
  for p in $pids; do kill "$p" 2>/dev/null || true; done
  for _ in $(seq 1 20); do
    left=""
    for p in $pids; do if kill -0 "$p" 2>/dev/null; then left="$left $p"; fi; done
    [ -z "$left" ] && break
    sleep 0.25
  done
  for p in $left; do kill -9 "$p" 2>/dev/null || true; done
  for _ in $(seq 1 8); do
    left=""
    for p in $pids; do if kill -0 "$p" 2>/dev/null; then left="$left $p"; fi; done
    [ -z "$left" ] && break
    sleep 0.25
  done
  echo "$pids"
  [ -z "$left" ]
}

# PID is this run's Vite: the command launch ran, on this run's port, started in this checkout.
vite_owned() {
  local command cwd
  [ -n "${PID:-}" ] || return 1
  command="$(ps -o command= -p "$PID" 2>/dev/null)" || return 1
  [[ "$command" == *"node_modules/vite/bin/vite.js --host 127.0.0.1 --port $PORT --strictPort" ]] || return 1
  cwd="$(lsof -a -p "$PID" -d cwd -Fn 2>/dev/null | sed -n 's/^n//p')"
  [ "$cwd" = "$REPO" ]
}

head_now() { git -C "$REPO" rev-parse HEAD; }

ab() { agent-browser --session "$SESSION" "$@"; }

# Stops what this launch started, then fails. When cleanup cannot finish, prints the run id so the
# caller can retry cleanup.
abort_launch() {
  if ! (cmd_cleanup) >&2; then
    echo "verify: cleanup of the failed launch did not finish. Retry it with VRD_RUN=$VRD_RUN $0 cleanup" >&2
    echo "VRD_RUN=$VRD_RUN" >&2
  fi
  die "$1"
}

# Waits for this run's Vite on PORT. Returns 0 when ready, 1 when another process holds the port,
# 2 when Vite exited for another reason, 3 when it did not answer in 30 seconds.
await_vite() {
  local others
  for _ in $(seq 1 60); do
    others="$(port_listener "$PORT" | grep -vx "$PID" || true)"
    [ -z "$others" ] || return 1
    if ! kill -0 "$PID" 2>/dev/null; then
      if grep -q 'is already in use' "$(run_dir)/vite.log"; then return 1; fi
      return 2
    fi
    if [ "$(port_listener "$PORT")" = "$PID" ] &&
      curl -fsS "$URL" 2>/dev/null | grep -q '<title>Runner Dashboard</title>'; then
      return 0
    fi
    sleep 0.5
  done
  return 3
}

cmd_launch() {
  command -v agent-browser >/dev/null || die "agent-browser is not on PATH (bun add -g agent-browser, then agent-browser install)"
  [ -x "$REPO/node_modules/.bin/vite" ] || (cd "$REPO" && pnpm install --frozen-lockfile)

  VRD_RUN="$(date +%Y%m%d-%H%M%S)-$$-$RANDOM"
  SESSION="vrd-$VRD_RUN"
  REV="$(head_now)"
  PORT=""
  PID=""
  URL=""
  local dir candidate status
  dir="$(run_dir)"
  [ ! -e "$dir" ] && [ ! -e "$(evidence_dir)" ] || die "run $VRD_RUN already exists under $VRD_ROOT"
  mkdir -p "$dir" "$(evidence_dir)"

  for candidate in $(seq "$PORT_FIRST" "$PORT_LAST"); do
    [ -z "$(port_listener "$candidate")" ] || continue
    reserve_port "$candidate" || continue
    PORT="$candidate"
    URL="http://127.0.0.1:$PORT/"
    (cd "$REPO" && exec nohup node node_modules/vite/bin/vite.js --host 127.0.0.1 --port "$PORT" --strictPort \
      >"$dir/vite.log" 2>&1 </dev/null) &
    PID=$!
    write_state
    status=0
    await_vite || status=$?
    case "$status" in
      0) break ;;
      1)
        stop_tree "$PID" >/dev/null || abort_launch "Vite $PID on taken port $PORT did not stop"
        release_port "$PORT"
        PORT="" PID="" URL=""
        ;;
      2)
        cat "$dir/vite.log" >&2
        abort_launch "Vite exited before it was ready"
        ;;
      *) abort_launch "Vite did not answer on $URL within 30 seconds" ;;
    esac
  done
  if [ -z "$PORT" ]; then
    rm -rf "$dir"
    rmdir "$(evidence_dir)"
    die "no free port in $PORT_FIRST-$PORT_LAST"
  fi

  ab set viewport 1440 900 >/dev/null || abort_launch "agent-browser could not set the viewport"
  ab open "$URL" >/dev/null || abort_launch "agent-browser could not open $URL"
  ab wait 'aside[aria-label="Fleet navigation"]' >/dev/null ||
    abort_launch "the page loaded but the sidebar never rendered"

  echo "VRD_RUN=$VRD_RUN"
  echo "url:      $URL"
  echo "session:  $SESSION"
  echo "evidence: $(evidence_dir)"
}

cmd_doctor() {
  load_state
  local fail=0 head sidebar='aside[aria-label="Fleet navigation"]'
  check() {
    local label="$1"
    shift
    if "$@"; then echo "ok    $label"; else echo "FAIL  $label"; fail=1; fi
  }
  alive() { kill -0 "$PID" 2>/dev/null; }
  serves_dashboard() { curl -fsS "$URL" | grep -q '<title>Runner Dashboard</title>'; }
  sidebar_visible() { ab is visible "$sidebar" 2>/dev/null | grep -q true; }
  shows_demo() { ab get text "$sidebar" 2>/dev/null | grep -q 'Demo · fictional machines'; }

  head="$(head_now)"
  check "Vite process $PID is alive" alive
  check "process $PID is this run's Vite" vite_owned
  check "port $PORT is owned by process $PID" test "$(port_listener "$PORT")" = "$PID"
  check "$URL serves Runner Dashboard" serves_dashboard
  check "browser session $SESSION is on $URL" \
    test "$(ab get url 2>/dev/null | tr -d '[:space:]' | sed 's/#.*//')" = "$URL"
  check "sidebar rendered" sidebar_visible
  check "demo data, not live (footer says fictional machines)" shows_demo
  check "checkout HEAD is still $REV, the revision launch recorded" test "$head" = "$REV"
  echo "      checkout $REPO at $head$(git -C "$REPO" diff --quiet HEAD -- || echo ' + uncommitted edits')"
  if [ "$head" != "$REV" ]; then echo "      HEAD moved since launch. Clean up this run and launch a new one."; fi
  return "$fail"
}

cmd_browser() {
  load_state
  ab "$@"
}

cmd_capture() {
  load_state
  [ $# -eq 2 ] || die "usage: capture <feature-id> <label>"
  local out label="$2" head requests url foreign
  head="$(head_now)"
  [ "$head" = "$REV" ] ||
    die "HEAD moved from $REV to $head since launch, so this run's proof would name the wrong revision. Clean up this run and launch a new one."
  out="$(evidence_dir)/$1"
  mkdir -p "$out"
  ab screenshot "$out/$label.png" >/dev/null
  ab snapshot -c >"$out/$label.aria.txt"
  ab get text main >"$out/$label.main.txt"
  requests="$(ab network requests)" ||
    die "agent-browser could not list the page's network requests, so the origins are unproven"
  printf '%s\n' "$requests" | { grep -Eo 'https?://[^/ ]+' || true; } | sort | uniq -c >"$out/$label.hosts.txt"
  [ -s "$out/$label.hosts.txt" ] ||
    die "agent-browser listed no requests, so the origins are unproven. See $out/$label.hosts.txt"
  foreign="$(awk '{ print $2 }' "$out/$label.hosts.txt" | grep -vxF "http://127.0.0.1:$PORT" || true)"
  [ -z "$foreign" ] ||
    die "the page contacted a host other than 127.0.0.1:$PORT ($(echo "$foreign" | tr '\n' ' ')), see $out/$label.hosts.txt"
  url="$(ab get url | tr -d '[:space:]')" || die "agent-browser could not read the page URL"
  printf '%s\t%s\t%s\t%s\t%s\n' "$(date -u +%FT%TZ)" "$1" "$label" "$url" "$REV" >>"$(evidence_dir)/manifest.tsv"
  ls -1 "$out/$label".*
}

cmd_cleanup() {
  load_state
  local pids="" holders sessions p
  ab close >/dev/null 2>&1 || true

  if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
    if vite_owned; then
      pids="$(stop_tree "$PID")" || die "processes $pids did not stop. Run state kept at $(run_dir)"
    else
      echo "verify: process $PID is not this run's Vite (the PID was reused), so cleanup left it alone" >&2
    fi
  fi

  if [ -n "$PORT" ]; then
    holders="$(port_listener "$PORT" | tr '\n' ' ')"
    if [ -n "$holders" ]; then
      for p in $holders; do
        case " $pids " in *" $p "*) die "port $PORT is still held by process $p after cleanup. Run state kept at $(run_dir)" ;; esac
      done
      echo "verify: port $PORT is held by process $holders, which this run did not start. Left alone." >&2
    fi
  fi

  sessions="$(agent-browser session list 2>&1)" ||
    die "could not list browser sessions to confirm $SESSION closed. Run state kept at $(run_dir)"
  if printf '%s\n' "$sessions" | grep -Fq -- "$SESSION"; then
    die "browser session $SESSION is still open. Run state kept at $(run_dir)"
  fi

  if [ -n "$PORT" ]; then release_port "$PORT"; fi
  rm -rf "$(run_dir)"
  echo "stopped run $VRD_RUN (processes: ${pids:-none}), port ${PORT:-none} released"
  echo "evidence kept: $(evidence_dir)"
}

cmd_runs() {
  local state
  for state in "$VRD_ROOT"/runs/*/run.env; do
    [ -f "$state" ] || { echo "no runs on disk under $VRD_ROOT/runs"; return 0; }
    # shellcheck source=/dev/null
    ( . "$state"; printf '%s  port %s  pid %s  %s\n' "$VRD_RUN" "$PORT" "$PID" \
        "$(vite_owned && echo running || echo stopped)" )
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
