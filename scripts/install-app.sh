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
# can die while the install body keeps running. Foreground commands run via
# run_unlocked / run_unlocked_capture inside a per-step Perl supervisor that keeps
# fd 8 and fd 9 open with FD_CLOEXEC set before fork/exec, so SIGKILL to this shell
# keeps locks held until the foreground step finishes while surviving background
# helpers can never inherit either lock, and trapped signals stop active descendants
# before this shell exits and releases the locks.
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
defer_sig=0
deferred_sig=""
run_marker=$(mktemp "${TMPDIR:-/tmp}/runner-dashboard-install.marker.XXXXXX")
cap_file=$(mktemp "${TMPDIR:-/tmp}/runner-dashboard-install.out.XXXXXX")
run_token="$$-$(perl -MTime::HiRes=time -e 'printf "%d", time()*1000000')"
trap 'rm -f "$run_marker" "$cap_file"' EXIT

stop_active_children() {
  perl -e '
    use strict;
    use warnings;
    use Time::HiRes qw(sleep time);

    my ($shell_pid, $pgid, $marker, $token) = @ARGV;
    my $self = $$;

    my $discover = sub {
      my %found;
      my (%children, %pgids);
      if (open(my $ps, "-|", "/bin/ps", "-x", "-o", "pid=,ppid=,pgid=")) {
        while (my $line = <$ps>) {
          if ($line =~ /^\s*(\d+)\s+(\d+)\s+(\d+)/) {
            my ($p, $pp, $pg) = ($1, $2, $3);
            push @{ $children{$pp} }, $p;
            $pgids{$p} = $pg;
          }
        }
        close($ps);
      }
      if ($pgid ne "") {
        my @queue = ($pgid);
        for my $p (keys %pgids) {
          push @queue, $p if $pgids{$p} == $pgid;
        }
        my %seen;
        while (my $cur = shift @queue) {
          next if $seen{$cur}++;
          $found{$cur} = 1;
          push @queue, @{ $children{$cur} } if $children{$cur};
        }
      }
      if ($marker ne "" && -e $marker && open(my $lf, "-|", "/usr/sbin/lsof", "-t", $marker)) {
        while (my $line = <$lf>) {
          $found{$1} = 1 if $line =~ /^\s*(\d+)/;
        }
        close($lf);
      }
      if ($token ne "" && open(my $pe, "-|", "/bin/ps", "eww", "-x")) {
        while (my $line = <$pe>) {
          if ($line =~ /^\s*(\d+)\s+.*\b_RUNNER_DASHBOARD_INSTALL_RUN=\Q$token\E(?:\s|$)/) {
            $found{$1} = 1;
          }
        }
        close($pe);
      }
      delete $found{$shell_pid};
      delete $found{$self};
      return \%found;
    };

    my %tracked = %{ $discover->() };
    kill("TERM", -$pgid) if $pgid ne "";
    for my $p (keys %tracked) {
      kill("TERM", $p);
    }

    if ($pgid ne "" || %tracked) {
      my $grace_end = time() + 0.2;
      while (time() < $grace_end) {
        my $any_alive = grep { ($pgid eq "" || $_ != $pgid) && kill(0, $_) } keys %tracked;
        last if !$any_alive && $pgid eq "";
        sleep(0.02);
      }
    }

    my $extra = $discover->();
    $tracked{$_} = 1 for keys %$extra;
    kill("KILL", -$pgid) if $pgid ne "";
    for my $p (keys %tracked) {
      kill("KILL", $p);
    }

    # Wait until every discovered descendant (other than the direct child, which the
    # parent shell reaps right after this helper returns) has exited.
    my $wait_end = time() + 2.0;
    while (time() < $wait_end) {
      my @still_alive = grep { ($pgid eq "" || $_ != $pgid) && kill(0, $_) } keys %tracked;
      if (!@still_alive) {
        my $more = $discover->();
        my @new_alive = grep { ($pgid eq "" || $_ != $pgid) && kill(0, $_) } keys %$more;
        last unless @new_alive;
        for my $p (@new_alive) {
          $tracked{$p} = 1;
          kill("KILL", $p);
        }
      }
      sleep(0.02);
    }
  ' "$$" "$active_pgid" "$run_marker" "$run_token" 2>/dev/null || true

  if [ -n "$active_pgid" ]; then
    /bin/kill -KILL "-$active_pgid" 2>/dev/null || /bin/kill -KILL "$active_pgid" 2>/dev/null || true
    wait "$active_pgid" 2>/dev/null || true
    active_pgid=""
  fi
}

cleanup_on_signal() {
  sig="$1"
  if [ "$in_swap" -eq 1 ] || [ "$defer_sig" -eq 1 ]; then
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

# Run a foreground command inside a Perl supervisor that keeps fd 8 (change.lock)
# and fd 9 (.install-lock) open with FD_CLOEXEC set before fork/exec:
# - If this shell is killed with SIGKILL mid-step (e.g. during ditto), the supervisor
#   still holds both locks until the foreground command exits.
# - Neither the command nor any detached background helper inherits fd 8 or fd 9, so
#   locks are released immediately once the foreground command exits.
# - Stdin and fd 7 open the empty per-run marker file (EOF like /dev/null, survives
#   close_fds=True on fd 0) and _RUNNER_DASHBOARD_INSTALL_RUN tags the env so trapped
#   signals stop descendants even across setsid() + close_fds=True.
_run_step_perl='
  use strict;
  use warnings;
  no warnings "exec";
  use Errno;
  use Fcntl qw(F_SETFD FD_CLOEXEC);
  setpgrp(0, 0);
  open(my $f8, "<&=", 8) or die "fd 8: $!\n";
  fcntl($f8, F_SETFD, FD_CLOEXEC) or die "cloexec 8: $!\n";
  open(my $f9, "<&=", 9) or die "fd 9: $!\n";
  fcntl($f9, F_SETFD, FD_CLOEXEC) or die "cloexec 9: $!\n";
  my $pid;
  $SIG{TERM} = $SIG{INT} = $SIG{HUP} = sub { kill("TERM", $pid) if $pid; };
  $pid = fork();
  die "fork: $!\n" unless defined $pid;
  if ($pid == 0) {
    $SIG{TERM} = $SIG{INT} = $SIG{HUP} = "DEFAULT";
    exec(@ARGV) or die "exec $ARGV[0]: $!\n";
  }
  while (1) {
    my $r = waitpid($pid, 0);
    last if $r >= 0 || !$!{EINTR};
  }
  my $st = $?;
  exit($st & 127 ? 128 + ($st & 127) : $st >> 8);
'

run_unlocked() {
  deferred_sig=""
  defer_sig=1
  ( exec <"$run_marker" 7<"$run_marker"; _RUNNER_DASHBOARD_INSTALL_RUN="$run_token" exec perl -e "$_run_step_perl" -- "$@" ) &
  active_pgid=$!
  defer_sig=0
  if [ -n "$deferred_sig" ]; then
    sig="$deferred_sig"
    deferred_sig=""
    cleanup_on_signal "$sig"
  fi
  rc=0
  wait "$active_pgid" || rc=$?
  # If the step supervisor itself died abnormally (signal, rc > 128) while this shell
  # is still alive, stop any surviving foreground child group before returning under
  # `set -e` and releasing fd 8 & fd 9.
  if [ "$rc" -gt 128 ]; then
    stop_active_children
  fi
  active_pgid=""
  return "$rc"
}

# Like run_unlocked, but captures stdout into the named variable in the parent shell
# without a command substitution or pipeline subshell so signals still cancel it.
run_unlocked_capture() {
  out_var="$1"
  shift
  : >"$cap_file"
  deferred_sig=""
  defer_sig=1
  ( exec <"$run_marker" >"$cap_file" 7<"$run_marker"; _RUNNER_DASHBOARD_INSTALL_RUN="$run_token" exec perl -e "$_run_step_perl" -- "$@" ) &
  active_pgid=$!
  defer_sig=0
  if [ -n "$deferred_sig" ]; then
    sig="$deferred_sig"
    deferred_sig=""
    cleanup_on_signal "$sig"
  fi
  rc=0
  wait "$active_pgid" || rc=$?
  if [ "$rc" -gt 128 ]; then
    stop_active_children
  fi
  active_pgid=""
  captured=$(cat "$cap_file")
  eval "$out_var=\$captured"
  return "$rc"
}

# Run a swap/rollback command with lock fds closed and INT/TERM/HUP ignored so a
# process-group Ctrl-C cannot kill mv mid-swap while the parent shell defers it.
run_swap_cmd() {
  ( trap '' INT TERM HUP; exec </dev/null 8<&- 9<&-; exec "$@" )
}

# A github.com repository's public HTTPS URL, from the remote forms git takes: https://, ssh:// and
# [user@]host:owner/repo. An https user part and port are dropped, so no credential reaches the
# build. An SSH remote counts only when git's SSH command (GIT_SSH_COMMAND, core.sshCommand, or
# ssh), asked with -G for the remote's user and port, resolves its host to github.com or
# ssh.github.com. Anything else gets no URL rather than a wrong one.
github_url() {
  case "$1" in
    *[!A-Za-z0-9@:/._-]*) return 0 ;;
    https://*) gh_rest=${1#https://}; gh_ssh="" ;;
    ssh://*) gh_rest=${1#ssh://}; gh_ssh=1 ;;
    *://*) return 0 ;;
    *:*)
      # scp form: no slash may come before the first colon.
      case "${1%%:*}" in */*) return 0 ;; esac
      gh_rest="${1%%:*}/${1#*:}"; gh_ssh=1 ;;
    *) return 0 ;;
  esac
  gh_auth=${gh_rest%%/*}
  gh_path=${gh_rest#*/}
  case "$gh_auth" in
    *@*) gh_user=${gh_auth%@*}; gh_hostport=${gh_auth##*@} ;;
    *) gh_user=""; gh_hostport=$gh_auth ;;
  esac
  gh_host=${gh_hostport%%:*}
  gh_port=""
  case "$gh_hostport" in *:*) gh_port=${gh_hostport#*:} ;; esac
  case "$gh_user" in *@*) return 0 ;; esac
  case "$gh_port" in
    '') ;;
    *[!0-9]*|0*|??????*) return 0 ;;
    *) [ "$gh_port" -le 65535 ] || return 0 ;;
  esac
  gh_host=$(printf '%s' "$gh_host" | tr 'A-Z' 'a-z')
  case "$gh_host" in ''|-*) return 0 ;; esac
  if [ -n "$gh_ssh" ]; then
    case "$gh_user" in -*|*[!A-Za-z0-9._-]*) return 0 ;; esac
    # git config exits 1 when the setting is unset, which must not stop the install under set -e.
    gh_ssh_cmd=${GIT_SSH_COMMAND:-$(git config --get core.sshCommand 2>/dev/null || true)}
    gh_conf=$(sh -c "${gh_ssh_cmd:-ssh} -G \"\$@\"" sh ${gh_user:+-l "$gh_user"} ${gh_port:+-p "$gh_port"} "$gh_host" 2>/dev/null) || return 0
    gh_host=$(printf '%s\n' "$gh_conf" | awk '$1 == "hostname" { print $2; exit }')
    case "$gh_host" in github.com|ssh.github.com) ;; *) return 0 ;; esac
  else
    [ "$gh_host" = github.com ] || return 0
  fi
  gh_path=${gh_path%/}
  gh_path=${gh_path%.git}
  gh_owner=${gh_path%%/*}
  gh_repo=${gh_path#*/}
  case "$gh_owner" in ''|.|..|*[@:]*) return 0 ;; esac
  case "$gh_repo" in ''|.|..|*[/@:]*|"$gh_path") return 0 ;; esac
  printf 'https://github.com/%s/%s\n' "$gh_owner" "$gh_repo"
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
# Swap/rollback commands also ignore INT/TERM/HUP so a process-group Ctrl-C cannot
# abort mv between the two renames.
in_swap=1
if [ -d "$DEST_DIR/$APP" ]; then
  run_swap_cmd mv "$DEST_DIR/$APP" "$old"
fi
if ! run_swap_cmd mv "$staged" "$DEST_DIR/$APP"; then
  echo "error: couldn't move the new copy into place. Putting the old one back." >&2
  [ -d "$old" ] && run_swap_cmd mv "$old" "$DEST_DIR/$APP"
  in_swap=0
  if [ -n "$deferred_sig" ]; then
    rm -f "$run_marker" "$cap_file"
    trap - "$deferred_sig"
    /bin/kill "-$deferred_sig" "$$"
  fi
  [ "${RELAUNCH:-0}" = 1 ] && ( exec </dev/null 8<&- 9<&-; exec open "$DEST_DIR/$APP" )
  exit 1
fi
# The new copy is in place, so a leftover backup is only a warning.
run_swap_cmd rm -rf "$old" || echo "warning: couldn't remove $old. Delete it before the next install." >&2
in_swap=0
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
