#!/bin/sh
# Builds Runner Dashboard and installs it as /Applications/Runner Dashboard.app.
#
#   sh scripts/install-app.sh
#
# Env overrides: INSTALL_DIR (default /Applications), SKIP_BUILD=1 to install
# the last build without rebuilding.
#
# The app is built with its Git commit (RUNNER_DASHBOARD_COMMIT, "-dirty" when tracked
# files had uncommitted changes) and its public GitHub URL (RUNNER_DASHBOARD_REPO), taken
# from origin unless set. Its Update button compares that commit with main. A build whose
# origin isn't a plain GitHub repository gets no URL, so it shows no Update button.
# RELAUNCH=1 opens the app after installing it.
#
# The new copy is staged next to the destination, then swapped in with two
# renames, so a failed build or copy leaves the installed app untouched.
# Pasted GitHub tokens and settings live in the Keychain and
# ~/Library/Application Support, not in the app, so they survive reinstalls.
set -eu

APP="Runner Dashboard.app"
ROOT="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
# A relative INSTALL_DIR is relative to the checkout.
DEST_DIR="${INSTALL_DIR:-/Applications}"
case "$DEST_DIR" in
  /*) ;;
  *) DEST_DIR="$ROOT/$DEST_DIR" ;;
esac
BUILT="target/release/bundle/macos/$APP"

if [ ! -w "$DEST_DIR" ]; then
  echo "error: $DEST_DIR isn't writable by $(id -un)" >&2
  exit 1
fi

# Always use the account's canonical change.lock so an ambient environment variable cannot
# redirect standalone Terminal installs onto a different lock file.
change_lock="$HOME/Library/Application Support/dev.runnerdashboard.app/change.lock"
mkdir -p "$(dirname "$change_lock")"
[ -e "$change_lock" ] || : >"$change_lock"

# Hold both locks directly in this shell process (fd 8 = canonical change.lock,
# fd 9 = per-DEST_DIR install-lock) so there is no separate lock supervisor that
# can die while the install body keeps running. Build, git, osascript, and
# relaunch commands run via run_unlocked, which closes fd 8 and fd 9 in a child
# process group so surviving background helpers can never retain either lock,
# while the signal trap kills and reaps the active child group before this shell
# exits and releases the locks.
# (macOS 13 and 14's lockf can't lock a descriptor; read-only open works across accounts.)
rc=0
perl -e '
  use strict;
  use warnings;
  use Fcntl qw(:flock);
  my @s0 = stat(STDIN);
  my @sf = stat($ARGV[0]);
  exit 2 unless @s0 && @sf && $s0[0] == $sf[0] && $s0[1] == $sf[1];
  flock(STDIN, LOCK_EX | LOCK_NB) or exit 75;
  exit 0;
' "$change_lock" || rc=$?
if [ "$rc" -eq 0 ]; then
  exec 8<&0
  exec </dev/null
elif [ "$rc" -eq 75 ]; then
  echo "error: another fleet change or install of Runner Dashboard is running. Try again after it finishes." >&2
  exit 1
elif [ "$rc" -eq 2 ]; then
  exec 8<"$change_lock"
  rc=0
  perl -e '
    use strict;
    use warnings;
    use Fcntl qw(:flock);
    open(my $fh, "<&=", 8) or die "fd 8: $!\n";
    flock($fh, LOCK_EX | LOCK_NB) or exit 75;
  ' || rc=$?
  if [ "$rc" -eq 75 ]; then
    echo "error: another fleet change or install of Runner Dashboard is running. Try again after it finishes." >&2
    exit 1
  elif [ "$rc" -ne 0 ]; then
    exit "$rc"
  fi
else
  exit "$rc"
fi

lock="$DEST_DIR/.$APP.install-lock"
[ -e "$lock" ] || : >"$lock"
exec 9<"$lock"
rc=0
perl -e '
  use strict;
  use warnings;
  use Fcntl qw(:flock);
  open(my $fh, "<&=", 9) or die "fd 9: $!\n";
  flock($fh, LOCK_EX | LOCK_NB) or exit 75;
' || rc=$?
if [ "$rc" -eq 75 ]; then
  echo "error: another install of Runner Dashboard into $DEST_DIR is running. Try again after it finishes." >&2
  exit 1
elif [ "$rc" -ne 0 ]; then
  exit "$rc"
fi

active_pgid=""
in_swap=0
deferred_sig=""
run_marker=$(mktemp "${TMPDIR:-/tmp}/runner-dashboard-install.marker.XXXXXX")
cap_file=$(mktemp "${TMPDIR:-/tmp}/runner-dashboard-install.out.XXXXXX")
trap 'rm -f "$run_marker" "$cap_file"' EXIT

marker_pids() {
  /usr/sbin/lsof -t "$run_marker" 2>/dev/null | while IFS= read -r p; do
    [ -n "$p" ] && [ "$p" != "$$" ] && printf '%s\n' "$p"
  done || true
}

stop_active_children() {
  if [ -n "$active_pgid" ]; then
    /bin/kill -TERM "-$active_pgid" 2>/dev/null || /bin/kill -TERM "$active_pgid" 2>/dev/null || true
  fi
  for p in $(marker_pids); do
    /bin/kill -TERM "$p" 2>/dev/null || true
  done
  if [ -n "$active_pgid" ] || [ -n "$(marker_pids)" ]; then
    sleep 0.2
  fi
  if [ -n "$active_pgid" ]; then
    /bin/kill -KILL "-$active_pgid" 2>/dev/null || /bin/kill -KILL "$active_pgid" 2>/dev/null || true
    wait "$active_pgid" 2>/dev/null || true
    active_pgid=""
  fi
  # Re-scan after SIGKILL to catch any descendant that escaped the process group (e.g. setsid).
  i=0
  while [ "$i" -lt 20 ]; do
    pids=$(marker_pids)
    [ -z "$pids" ] && break
    for p in $pids; do
      /bin/kill -KILL "$p" 2>/dev/null || true
    done
    sleep 0.05
    i=$((i + 1))
  done
}

cleanup_on_signal() {
  sig="$1"
  if [ "$in_swap" -eq 1 ]; then
    deferred_sig="$sig"
    return 0
  fi
  trap '' TERM INT HUP
  stop_active_children
  rm -f "$run_marker" "$cap_file"
  trap - "$sig"
  /bin/kill "-$sig" "$$"
}
trap 'cleanup_on_signal TERM' TERM
trap 'cleanup_on_signal INT' INT
trap 'cleanup_on_signal HUP' HUP

# Run a command in its own process group with both lock descriptors closed, stdin
# redirected to /dev/null, and fd 7 open on the per-run marker file so cancellation
# can find and stop descendants even if they start a new session.
run_unlocked() {
  ( exec </dev/null 7<"$run_marker" 8<&- 9<&-; exec perl -e 'use strict; use warnings; no warnings "exec"; setpgrp(0, 0); exec @ARGV or die "exec $ARGV[0]: $!\n"' -- "$@" ) &
  active_pgid=$!
  rc=0
  wait "$active_pgid" || rc=$?
  active_pgid=""
  return "$rc"
}

# Like run_unlocked, but captures stdout into the named variable in the parent shell
# without a command substitution or pipeline subshell so signals still cancel it.
run_unlocked_capture() {
  out_var="$1"
  shift
  : >"$cap_file"
  ( exec </dev/null >"$cap_file" 7<"$run_marker" 8<&- 9<&-; exec perl -e 'use strict; use warnings; no warnings "exec"; setpgrp(0, 0); exec @ARGV or die "exec $ARGV[0]: $!\n"' -- "$@" ) &
  active_pgid=$!
  rc=0
  wait "$active_pgid" || rc=$?
  active_pgid=""
  captured=$(cat "$cap_file")
  eval "$out_var=\$captured"
  return "$rc"
}

# Only a plain github.com repository, as its public HTTPS URL. Anything else (another host,
# a port, credentials, an SSH alias) gets no URL rather than a wrong or secret one.
github_url() {
  printf '%s\n' "$1" | sed -nE 's#^(https://github\.com/|git@github\.com:|ssh://git@github\.com/)([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)$#https://github.com/\2#p'
}

is_app_running() {
  app_running=""
  run_unlocked_capture app_running osascript -e 'application id "dev.runnerdashboard.app" is running' 2>/dev/null || true
  case "$app_running" in
    *true*) return 0 ;;
    *) return 1 ;;
  esac
}

if [ "${SKIP_BUILD:-0}" != 1 ]; then
  run_unlocked pnpm install --frozen-lockfile
  commit=""
  run_unlocked_capture commit git rev-parse HEAD
  run_unlocked git diff --quiet HEAD || commit="$commit-dirty"
  raw_repo="${RUNNER_DASHBOARD_REPO:-}"
  if [ -z "$raw_repo" ]; then
    run_unlocked_capture raw_repo git remote get-url origin 2>/dev/null || raw_repo=""
  fi
  repo="$(github_url "$raw_repo")"
  # The build reads it from the environment, so a rejected value must not stay there.
  unset RUNNER_DASHBOARD_REPO
  if [ -n "$repo" ]; then
    run_unlocked env "RUNNER_DASHBOARD_COMMIT=$commit" "RUNNER_DASHBOARD_REPO=$repo" pnpm tauri build
  else
    echo "warning: the repository URL isn't a plain github.com repository, so this build has no Update button." >&2
    run_unlocked env "RUNNER_DASHBOARD_COMMIT=$commit" pnpm tauri build
  fi
fi
[ -d "$BUILT" ] || { echo "error: $BUILT wasn't built" >&2; exit 1; }
run_unlocked codesign --verify --deep --strict "$BUILT"

staged="$DEST_DIR/.$APP.installing"
old="$DEST_DIR/.$APP.previous"
run_unlocked rm -rf "$staged"
# Preserve an existing backup if a prior crash left the destination bundle missing.
if [ -d "$DEST_DIR/$APP" ]; then
  run_unlocked rm -rf "$old"
fi
run_unlocked ditto "$BUILT" "$staged"
run_unlocked codesign --verify --deep --strict "$staged"

# The new copy is in place beside the old one. Quit the running copy only now, so a
# failed copy leaves it open, and the swap doesn't pull files out from under it.
if is_app_running; then
  echo "Quitting Runner Dashboard…"
  run_unlocked osascript -e 'tell application id "dev.runnerdashboard.app" to quit' || true
  i=0
  while is_app_running; do
    i=$((i + 1))
    [ $i -gt 20 ] && { echo "error: Runner Dashboard didn't quit. If a fleet change is running, wait for it to finish, then install again." >&2; exit 1; }
    run_unlocked sleep 0.5
  done
fi

# Defer cancellation across the two renames so the installed bundle is never left
# missing between moving the old copy aside and moving the staged copy into place.
in_swap=1
if [ -d "$DEST_DIR/$APP" ]; then
  ( exec </dev/null 8<&- 9<&-; exec mv "$DEST_DIR/$APP" "$old" )
fi
if ! ( exec </dev/null 8<&- 9<&-; exec mv "$staged" "$DEST_DIR/$APP" ); then
  echo "error: couldn't move the new copy into place. Putting the old one back." >&2
  [ -d "$old" ] && ( exec </dev/null 8<&- 9<&-; exec mv "$old" "$DEST_DIR/$APP" )
  in_swap=0
  if [ -n "$deferred_sig" ]; then
    rm -f "$run_marker" "$cap_file"
    trap - "$deferred_sig"
    /bin/kill "-$deferred_sig" "$$"
  fi
  [ "${RELAUNCH:-0}" = 1 ] && ( exec </dev/null 8<&- 9<&-; exec open "$DEST_DIR/$APP" )
  exit 1
fi
in_swap=0
# The new copy is in place, so a leftover backup is only a warning.
run_unlocked rm -rf "$old" || echo "warning: couldn't remove $old. Delete it before the next install." >&2
if [ -n "$deferred_sig" ]; then
  rm -f "$run_marker" "$cap_file"
  trap - "$deferred_sig"
  /bin/kill "-$deferred_sig" "$$"
fi

version=""
run_unlocked_capture version /usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$DEST_DIR/$APP/Contents/Info.plist"
echo "Installed Runner Dashboard $version${commit:+ ($commit)} at $DEST_DIR/$APP"
if [ "${RELAUNCH:-0}" = 1 ]; then
  ( exec </dev/null 8<&- 9<&-; exec open "$DEST_DIR/$APP" )
fi
echo "Note: it's ad-hoc signed (no Developer ID), so after an update macOS may ask once to let it read the GitHub tokens you pasted into Settings."
