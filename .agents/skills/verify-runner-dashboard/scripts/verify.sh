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
VRD_ROOT="${VRD_ROOT:-${tmp_root%/}/verify-runner-dashboard-$(id -u)}"
PORT_FIRST=5600
PORT_LAST=5699

die() { echo "verify: $*" >&2; exit 1; }
run_dir() { echo "$VRD_ROOT/runs/$VRD_RUN"; }
evidence_dir() { echo "$VRD_ROOT/evidence/$VRD_RUN"; }
port_lock() { echo "$VRD_ROOT/ports/$1"; }

need_run() {
  case "${VRD_RUN:-}" in
    '') die "set VRD_RUN to the id that launch printed" ;;
    *[!0-9-]*) die "VRD_RUN=$VRD_RUN is not a run id that launch prints" ;;
  esac
}

# Feature ids and labels become file names in the evidence folder.
need_name() {
  case "$2" in
    '' | .* | *[!A-Za-z0-9._-]*) die "$1 '$2' must use only letters, digits, '.', '_' and '-', and not start with '.'" ;;
  esac
}

# Everything this script reads or writes lives under VRD_ROOT, so it must be a real directory
# that only the current user controls. A new one is made private (0700).
ensure_root() {
  while [ "$VRD_ROOT" != "/" ] && [ "${VRD_ROOT%/}" != "$VRD_ROOT" ]; do
    VRD_ROOT="${VRD_ROOT%/}"
  done
  mkdir -p -- "$(dirname -- "$VRD_ROOT")"
  mkdir -m 0700 -- "$VRD_ROOT" 2>/dev/null || true
  [ -d "$VRD_ROOT" ] && [ ! -L "$VRD_ROOT" ] && [ -O "$VRD_ROOT" ] ||
    die "$VRD_ROOT must be a directory owned by $(id -un), not a symlink. Refusing to use it."
  perl -e 'my $m = (stat($ARGV[0]))[2]; exit(defined($m) && (($m & 0022) == 0) ? 0 : 1)' "$VRD_ROOT" ||
    die "$VRD_ROOT is group- or world-writable. Run chmod 0700 or choose a private VRD_ROOT."
  VRD_ROOT="$(CDPATH='' cd -- "$VRD_ROOT" && pwd -P)"
}

# run.env holds KEY=VALUE lines. It is parsed as data, never run as shell code.
load_state() {
  need_run
  local state line key value run=""
  state="$(run_dir)/run.env"
  [ -f "$state" ] || die "no state for run $VRD_RUN at $state (already cleaned up?)"
  PORT="" PID="" URL="" SESSION="" REPO="" REV=""
  while IFS= read -r line || [ -n "$line" ]; do
    key="${line%%=*}"
    value="${line#*=}"
    case "$key" in
      VRD_RUN) run="$value" ;;
      PORT) PORT="$value" ;;
      PID) PID="$value" ;;
      URL) URL="$value" ;;
      SESSION) SESSION="$value" ;;
      REPO) REPO="$value" ;;
      REV) REV="$value" ;;
      *) die "$state has a line this script never writes: $line" ;;
    esac
  done <"$state"
  [ "$run" = "$VRD_RUN" ] || die "$state names run '$run', not $VRD_RUN"
  case "$PORT" in '' | *[!0-9]*) die "$state has PORT '$PORT', not a port number" ;; esac
  case "$PID" in '' | *[!0-9]*) die "$state has PID '$PID', not a process id" ;; esac
  [ "$URL" = "http://127.0.0.1:$PORT/" ] || die "$state has URL '$URL', not http://127.0.0.1:$PORT/"
  [ "$SESSION" = "vrd-$VRD_RUN" ] || die "$state has SESSION '$SESSION', not vrd-$VRD_RUN"
}

write_state() {
  local name tmp
  tmp="$(run_dir)/run.env.tmp"
  for name in VRD_RUN PORT PID URL SESSION REPO REV; do
    case "${!name}" in *$'\n'*) echo "verify: $name has a line break, so run.env cannot hold it" >&2; return 1 ;; esac
  done
  { for name in VRD_RUN PORT PID URL SESSION REPO REV; do printf '%s=%s\n' "$name" "${!name}"; done; } >"$tmp" ||
    return 1
  mv "$tmp" "$(run_dir)/run.env"
}

port_listener() { lsof -nP -t -iTCP:"$1" -sTCP:LISTEN 2>/dev/null || true; }

# A port is reserved by a symlink named for it that points at the owning run's id. A link whose
# run folder is gone is stale and may be reclaimed. Every reserve and release holds an exclusive
# lock on ports/.alloc.lock from its first read of the link to its last write, so two launches
# never interleave a stale check with a reclaim. The lock dies with the process that holds it.
# Exit status: 0 done, 1 the port belongs to another run, anything else an error.
port_op() {
  mkdir -p "$VRD_ROOT/ports"
  perl -MFcntl=:flock -e '
    my ($op, $root, $port, $run) = @ARGV;
    sub fail { print STDERR "verify: @_\n"; exit 2 }
    open(my $lock, ">>", "$root/ports/.alloc.lock") or fail "cannot open the port lock: $!";
    flock($lock, LOCK_EX) or fail "cannot take the port lock: $!";
    my $link = "$root/ports/$port";
    my $owner = readlink($link);
    if ($op eq "release") {
      exit 0 unless defined $owner && $owner eq $run;
      unlink($link) or fail "cannot release port $port: $!";
      exit 0;
    }
    if (defined $owner) {
      exit 1 if -d "$root/runs/$owner";
      unlink($link) or fail "cannot reclaim the stale reservation of port $port: $!";
    } elsif (-e $link) {
      fail "$link is not a port reservation";
    }
    symlink($run, $link) or fail "cannot reserve port $port: $!";
  ' "$1" "$VRD_ROOT" "$2" "$VRD_RUN"
}

reserve_port() { port_op reserve "$1"; }
release_port() { port_op release "$1"; }

descendants() {
  local child
  for child in $(pgrep -P "$1" 2>/dev/null || true); do
    echo "$child"
    descendants "$child"
  done
}

proc_alive() {
  kill -0 "$1" 2>/dev/null || return 1
  local st
  st="$(ps -o stat= -p "$1" 2>/dev/null | tr -d '[:space:]')" || return 1
  case "$st" in '' | Z*) return 1 ;; *) return 0 ;; esac
}

# Stops a process and its descendants. Prints the PIDs it signaled. Fails when one survives SIGKILL.
stop_tree() {
  local pids p left=""
  pids="$(descendants "$1" | tr '\n' ' ')$1"
  for p in $pids; do kill "$p" 2>/dev/null || true; done
  for _ in $(seq 1 20); do
    left=""
    for p in $pids; do if proc_alive "$p"; then left="$left $p"; fi; done
    [ -z "$left" ] && break
    sleep 0.25
  done
  for p in $left; do kill -9 "$p" 2>/dev/null || true; done
  for _ in $(seq 1 8); do
    left=""
    for p in $pids; do if proc_alive "$p"; then left="$left $p"; fi; done
    [ -z "$left" ] && break
    sleep 0.25
  done
  echo "$pids"
  [ -z "$left" ]
}

# Is PID this run's Vite: the command launch ran, on this run's port, started in this checkout?
# Returns 0 yes, 1 no (gone, or a different command or folder), 2 unknown: the process runs this
# run's Vite command but its working folder could not be read.
vite_owned() {
  local command cwd
  proc_alive "$PID" || return 1
  command="$(ps -o command= -p "$PID" 2>/dev/null)" || return 1
  [[ "$command" == *"node_modules/vite/bin/vite.js --host 127.0.0.1 --port $PORT --strictPort" ]] || return 1
  if ! cwd="$(lsof -a -p "$PID" -d cwd -Fn 2>/dev/null)"; then
    proc_alive "$PID" || return 1
    return 2
  fi
  cwd="$(printf '%s\n' "$cwd" | sed -n 's/^n//p')"
  [ -n "$cwd" ] || return 2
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

# The run state could not be written, so cleanup could never find this Vite. Stop it and free
# its port here instead.
abandon_launch() {
  local pids
  pids="$(stop_tree "$PID")" || die "$1. Processes $pids did not stop, and no run state records them"
  release_port "$PORT" || die "$1. Vite $PID stopped, but port $PORT stays reserved at $(port_lock "$PORT")"
  if ! rm -rf "$(run_dir)" || ! rmdir "$(evidence_dir)"; then
    echo "verify: could not remove $(run_dir) and $(evidence_dir)" >&2
  fi
  die "$1. Vite $PID stopped and port $PORT released"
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
  local dir candidate status node_bin
  dir="$(run_dir)"
  # A node shim (Volta, for one) runs the real node as its child. Launch the real binary, so the
  # PID this run records is the process that listens on the port.
  node_bin="$(cd "$REPO" && node -p 'process.execPath')" || die "node did not report its own path"
  [ ! -e "$dir" ] && [ ! -e "$(evidence_dir)" ] || die "run $VRD_RUN already exists under $VRD_ROOT"
  mkdir -p "$dir" "$(evidence_dir)"

  for candidate in $(seq "$PORT_FIRST" "$PORT_LAST"); do
    [ -z "$(port_listener "$candidate")" ] || continue
    status=0
    reserve_port "$candidate" || status=$?
    [ "$status" -ne 1 ] || continue
    if [ "$status" -ne 0 ]; then
      rm -rf "$dir"
      rmdir "$(evidence_dir)"
      die "could not reserve port $candidate"
    fi
    PORT="$candidate"
    URL="http://127.0.0.1:$PORT/"
    (cd "$REPO" && exec nohup "$node_bin" node_modules/vite/bin/vite.js --host 127.0.0.1 --port "$PORT" --strictPort \
      >"$dir/vite.log" 2>&1 </dev/null) &
    PID=$!
    write_state || abandon_launch "could not write the run state in $dir"
    status=0
    await_vite || status=$?
    case "$status" in
      0) break ;;
      1)
        stop_tree "$PID" >/dev/null || abort_launch "Vite $PID on taken port $PORT did not stop"
        release_port "$PORT" || abort_launch "could not release taken port $PORT"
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
  local feature="$1" label="$2" out head requests url foreign part manifest manifest_lock dirty_status capture_rev
  need_name feature "$feature"
  need_name label "$label"
  case "$(printf '%s' "$feature" | LC_ALL=C tr '[:upper:]' '[:lower:]')" in
    manifest.tsv) die "feature id '$feature' is reserved for the run manifest" ;;
  esac
  head="$(head_now)"
  [ "$head" = "$REV" ] ||
    die "HEAD moved from $REV to $head since launch, so this run's proof would name the wrong revision. Clean up this run and launch a new one."
  dirty_status="$(git -C "$REPO" status --porcelain --untracked-files=all)"
  if [ -n "$dirty_status" ]; then
    capture_rev="${REV}-dirty"
  else
    capture_rev="$REV"
  fi
  out="$(evidence_dir)/$feature"
  manifest="$(evidence_dir)/manifest.tsv"
  mkdir -p "$out"
  if [ -d "$manifest" ] || [ -L "$manifest" ]; then
    die "manifest path $manifest must be a regular file, not a directory or symlink"
  fi
  if [ -e "$manifest" ] && [ ! -w "$manifest" ]; then
    die "manifest $manifest is not writable"
  fi
  [ -w "$(evidence_dir)" ] || die "evidence directory $(evidence_dir) is not writable"
  # Files are written to a staging folder and replace earlier proof under this label only after
  # every check passes, with rollback on publish failure so accepted evidence is never half-replaced.
  STAGE="$(mktemp -d "$out/.stage-XXXXXX")"
  KEEP_STAGE=0
  trap '[ "${KEEP_STAGE:-0}" = 1 ] || rm -rf "$STAGE"' EXIT
  ab screenshot "$STAGE/$label.png" >/dev/null
  ab snapshot -c >"$STAGE/$label.aria.txt"
  ab get text main >"$STAGE/$label.main.txt"
  requests="$(ab network requests)" ||
    die "agent-browser could not list the page's network requests, so the origins are unproven"
  printf '%s\n' "$requests" | { grep -Eo 'https?://[^/ ]+' || true; } | sort | uniq -c >"$STAGE/$label.hosts.txt"
  [ -s "$STAGE/$label.hosts.txt" ] || die "agent-browser listed no requests, so the origins are unproven"
  foreign="$(awk '{ print $2 }' "$STAGE/$label.hosts.txt" | grep -vxF "http://127.0.0.1:$PORT" || true)"
  [ -z "$foreign" ] ||
    die "the page contacted a host other than 127.0.0.1:$PORT ($(echo "$foreign" | tr '\n' ' '))"
  url="$(ab get url | tr -d '[:space:]')" || die "agent-browser could not read the page URL"
  if [ -n "$dirty_status" ]; then
    (
      umask 077
      {
        printf '# status\n%s\n# diff\n' "$dirty_status"
        git -C "$REPO" diff HEAD --
      } >"$STAGE/$label.dirty.txt"
    )
  fi
  manifest_lock="$(evidence_dir)/.manifest.lock"
  if [ -d "$manifest_lock" ] || [ -L "$manifest_lock" ]; then
    die "manifest lock $manifest_lock must be a regular file, not a directory or symlink"
  fi
  (umask 077; : >>"$manifest_lock") || die "could not create manifest lock $manifest_lock"
  exec 9>>"$manifest_lock"
  perl -e 'use Fcntl qw(:flock); open(my $fh, ">&=", 9) or exit 2; flock($fh, LOCK_EX) or exit 2;' ||
    die "could not lock manifest at $manifest_lock"
  if [ -d "$manifest" ] || [ -L "$manifest" ]; then
    die "manifest path $manifest must be a regular file, not a directory or symlink"
  fi
  if [ -e "$manifest" ] && [ ! -w "$manifest" ]; then
    die "manifest $manifest is not writable"
  fi
  mkdir -p "$STAGE/backup"
  for part in png aria.txt main.txt hosts.txt dirty.txt; do
    if [ -e "$out/$label.$part" ]; then
      cp -p "$out/$label.$part" "$STAGE/backup/$label.$part" || die "could not back up $label.$part"
    fi
  done
  restore_capture_backup() {
    local b failed=0
    for b in png aria.txt main.txt hosts.txt dirty.txt; do
      if [ -e "$STAGE/backup/$label.$b" ]; then
        mv -f "$STAGE/backup/$label.$b" "$out/$label.$b" 2>/dev/null || failed=1
      else
        rm -f "$out/$label.$b" 2>/dev/null || failed=1
      fi
    done
    if [ "$failed" -ne 0 ]; then
      KEEP_STAGE=1
      echo "verify: rollback failed; preserved prior backup at $STAGE/backup" >&2
    fi
  }
  local manifest_tmp="$STAGE/manifest.new"
  if [ -f "$manifest" ]; then
    awk -F'\t' -v f="$feature" -v l="$label" '!(("" $2) == ("" f) && ("" $3) == ("" l))' "$manifest" >"$manifest_tmp"
  else
    : >"$manifest_tmp"
  fi
  printf '%s\t%s\t%s\t%s\t%s\n' "$(date -u +%FT%TZ)" "$feature" "$label" "$url" "$capture_rev" >>"$manifest_tmp"
  for part in png aria.txt main.txt hosts.txt; do
    if ! mv -f "$STAGE/$label.$part" "$out/$label.$part"; then
      restore_capture_backup
      die "could not move $label.$part into $out"
    fi
  done
  if [ -e "$STAGE/$label.dirty.txt" ]; then
    if ! mv -f "$STAGE/$label.dirty.txt" "$out/$label.dirty.txt"; then
      restore_capture_backup
      die "could not move $label.dirty.txt into $out"
    fi
  elif [ -e "$out/$label.dirty.txt" ]; then
    if ! rm -f "$out/$label.dirty.txt"; then
      restore_capture_backup
      die "could not remove stale $label.dirty.txt from $out"
    fi
  fi
  if ! mv -f "$manifest_tmp" "$manifest"; then
    restore_capture_backup
    die "could not update manifest $manifest"
  fi
  exec 9>&-
  ls -1 "$out/$label".*
}

cmd_cleanup() {
  load_state
  local pids="" holders sessions p owned=0
  ab close >/dev/null 2>&1 || true

  if proc_alive "$PID"; then
    vite_owned || owned=$?
    case "$owned" in
      0) pids="$(stop_tree "$PID")" || die "processes $pids did not stop. Run state kept at $(run_dir)" ;;
      1) echo "verify: process $PID is not this run's Vite (the PID was reused), so cleanup left it alone" >&2 ;;
      *) die "process $PID runs this run's Vite command on port $PORT, but its working folder could not be read, so cleanup cannot tell whether it is this run's. It is still running. Run state kept at $(run_dir)" ;;
    esac
  fi

  holders="$(port_listener "$PORT" | tr '\n' ' ')"
  if [ -n "$holders" ]; then
    for p in $holders; do
      case " $pids " in *" $p "*) die "port $PORT is still held by process $p after cleanup. Run state kept at $(run_dir)" ;; esac
    done
    echo "verify: port $PORT is held by process $holders, which this run did not start. Left alone." >&2
  fi

  sessions="$(agent-browser session list 2>&1)" ||
    die "could not list browser sessions to confirm $SESSION closed. Run state kept at $(run_dir)"
  if printf '%s\n' "$sessions" | grep -Fq -- "$SESSION"; then
    die "browser session $SESSION is still open. Run state kept at $(run_dir)"
  fi

  release_port "$PORT" || die "could not release port $PORT. Run state kept at $(run_dir)"
  local rdir entry
  rdir="$(run_dir)"
  for entry in "$rdir"/* "$rdir"/.[!.]* "$rdir"/..?*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    [ "$(basename -- "$entry")" = "run.env" ] && continue
    rm -rf -- "$entry" 2>/dev/null || true
  done
  local remaining=""
  if ! remaining="$(find "$rdir" -mindepth 1 -maxdepth 1 ! -name 'run.env')"; then
    die "stopped processes ${pids:-none} and released port $PORT, but could not scan $rdir. Run state kept at $rdir/run.env; run cleanup again after fixing permissions."
  fi
  if [ -n "$remaining" ]; then
    die "stopped processes ${pids:-none} and released port $PORT, but could not delete files inside $rdir. Run state kept at $rdir/run.env; run cleanup again after fixing permissions."
  fi
  rm -f -- "$rdir/run.env" 2>/dev/null || true
  rmdir -- "$rdir" 2>/dev/null || true
  if [ -e "$rdir" ]; then
    if [ -f "$rdir/run.env" ]; then
      die "stopped processes ${pids:-none} and released port $PORT, but could not delete $rdir. Run cleanup again, or delete it by hand."
    fi
    die "stopped processes ${pids:-none} and released port $PORT, but could not delete $rdir (run.env was already removed). Delete $rdir by hand."
  fi
  echo "stopped run $VRD_RUN (processes: ${pids:-none}), port $PORT released"
  echo "evidence kept: $(evidence_dir)"
}

cmd_runs() {
  local state fail=0
  for state in "$VRD_ROOT"/runs/*/run.env; do
    [ -f "$state" ] || { echo "no runs on disk under $VRD_ROOT/runs"; return 0; }
    (
      VRD_RUN="$(basename -- "$(dirname -- "$state")")"
      load_state
      owned=0
      vite_owned || owned=$?
      case "$owned" in 0) owned=running ;; 1) owned=stopped ;; *) owned="unknown (working folder unreadable)" ;; esac
      printf '%s  port %s  pid %s  %s\n' "$VRD_RUN" "$PORT" "$PID" "$owned"
    ) || fail=1
  done
  return "$fail"
}

case "${1:-}" in
  launch | doctor | browser | capture | cleanup | runs) ensure_root ;;
esac
case "${1:-}" in
  launch) shift; cmd_launch "$@" ;;
  doctor) shift; cmd_doctor "$@" ;;
  browser) shift; cmd_browser "$@" ;;
  capture) shift; cmd_capture "$@" ;;
  cleanup) shift; cmd_cleanup "$@" ;;
  runs) shift; cmd_runs "$@" ;;
  *) sed -n '2,12p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
