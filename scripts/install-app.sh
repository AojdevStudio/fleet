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

lock="$DEST_DIR/.$APP.install-lock"
[ -e "$lock" ] || : >"$lock"

# Hold both the account-wide change.lock and the per-folder install-lock in a Perl parent
# with FD_CLOEXEC set before fork/exec, so neither pnpm/cargo build helpers nor relaunched
# processes can inherit either lock descriptor and strand it after the installer exits.
# (macOS 13 and 14's lockf can't lock a descriptor; read-only open works across accounts.)
export APP ROOT DEST_DIR BUILT
exec perl -e '
  use strict;
  use warnings;
  no warnings "exec";
  use Fcntl qw(:flock F_SETFD FD_CLOEXEC);

  my ($change_lock, $dir_lock, $dest_dir, $script_name) = @ARGV;
  open(my $bf, "<&=", 7) or die "body fd 7: $!\n";
  local $/;
  my $body = <$bf>;
  close($bf);

  # 1. Verify inherited change.lock on stdin (from app_update.rs) or lock the canonical file.
  my $clf;
  my @s0 = stat(STDIN);
  my @sf = stat($change_lock);
  if (@s0 && @sf && $s0[0] == $sf[0] && $s0[1] == $sf[1]) {
      flock(STDIN, LOCK_EX | LOCK_NB) or do {
          print STDERR "error: another fleet change or install of Runner Dashboard is running. Try again after it finishes.\n";
          exit 1;
      };
      open(my $dup, "<&", \*STDIN) or die "dup change.lock: $!\n";
      fcntl($dup, F_SETFD, FD_CLOEXEC) or die "cloexec change.lock: $!\n";
      $clf = $dup;
      open(STDIN, "<", "/dev/null") or die "/dev/null: $!\n";
  } else {
      open($clf, "<", $change_lock) or die "$change_lock: $!\n";
      fcntl($clf, F_SETFD, FD_CLOEXEC) or die "cloexec change.lock: $!\n";
      flock($clf, LOCK_EX | LOCK_NB) or do {
          print STDERR "error: another fleet change or install of Runner Dashboard is running. Try again after it finishes.\n";
          exit 1;
      };
  }

  # 2. Acquire the per-DEST_DIR install-lock (also serializes across macOS user accounts).
  open(my $dlf, "<", $dir_lock) or die "$dir_lock: $!\n";
  fcntl($dlf, F_SETFD, FD_CLOEXEC) or die "cloexec install-lock: $!\n";
  flock($dlf, LOCK_EX | LOCK_NB) or do {
      print STDERR "error: another install of Runner Dashboard into $dest_dir is running. Try again after it finishes.\n";
      exit 1;
  };

  my $pid = fork();
  die "fork: $!\n" unless defined $pid;
  if ($pid == 0) {
      exec("/bin/sh", "-eu", "-c", $body, $script_name);
      die "exec /bin/sh: $!\n";
  }
  waitpid($pid, 0);
  my $status = $?;
  exit($status & 127 ? 128 + ($status & 127) : $status >> 8);
' "$change_lock" "$lock" "$DEST_DIR" "$0" 7<<'__INSTALL_BODY__'
# Only a plain github.com repository, as its public HTTPS URL. Anything else (another host,
# a port, credentials, an SSH alias) gets no URL rather than a wrong or secret one.
github_url() {
  printf '%s\n' "$1" | sed -nE 's#^(https://github\.com/|git@github\.com:|ssh://git@github\.com/)([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)$#https://github.com/\2#p'
}

if [ "${SKIP_BUILD:-0}" != 1 ]; then
  pnpm install --frozen-lockfile
  commit=$(git rev-parse HEAD)
  git diff --quiet HEAD || commit="$commit-dirty"
  repo="$(github_url "${RUNNER_DASHBOARD_REPO:-$(git remote get-url origin 2>/dev/null || true)}")"
  # The build reads it from the environment, so a rejected value must not stay there.
  unset RUNNER_DASHBOARD_REPO
  if [ -n "$repo" ]; then
    RUNNER_DASHBOARD_COMMIT=$commit RUNNER_DASHBOARD_REPO=$repo pnpm tauri build
  else
    echo "warning: the repository URL isn't a plain github.com repository, so this build has no Update button." >&2
    RUNNER_DASHBOARD_COMMIT=$commit pnpm tauri build
  fi
fi
[ -d "$BUILT" ] || { echo "error: $BUILT wasn't built" >&2; exit 1; }
codesign --verify --deep --strict "$BUILT"

staged="$DEST_DIR/.$APP.installing"
old="$DEST_DIR/.$APP.previous"
rm -rf "$staged" "$old"
ditto "$BUILT" "$staged"
codesign --verify --deep --strict "$staged"

# The new copy is in place beside the old one. Quit the running copy only now, so a
# failed copy leaves it open, and the swap doesn't pull files out from under it.
if osascript -e 'application id "dev.runnerdashboard.app" is running' 2>/dev/null | grep -q true; then
  echo "Quitting Runner Dashboard…"
  osascript -e 'tell application id "dev.runnerdashboard.app" to quit' || true
  i=0
  while osascript -e 'application id "dev.runnerdashboard.app" is running' 2>/dev/null | grep -q true; do
    i=$((i + 1))
    [ $i -gt 20 ] && { echo "error: Runner Dashboard didn't quit. If a fleet change is running, wait for it to finish, then install again." >&2; exit 1; }
    sleep 0.5
  done
fi
if [ -d "$DEST_DIR/$APP" ]; then
  mv "$DEST_DIR/$APP" "$old"
fi
if ! mv "$staged" "$DEST_DIR/$APP"; then
  echo "error: couldn't move the new copy into place. Putting the old one back." >&2
  [ -d "$old" ] && mv "$old" "$DEST_DIR/$APP"
  [ "${RELAUNCH:-0}" = 1 ] && open "$DEST_DIR/$APP"
  exit 1
fi
# The new copy is in place, so a leftover backup is only a warning.
rm -rf "$old" || echo "warning: couldn't remove $old. Delete it before the next install." >&2

version=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$DEST_DIR/$APP/Contents/Info.plist")
echo "Installed Runner Dashboard $version${commit:+ ($commit)} at $DEST_DIR/$APP"
if [ "${RELAUNCH:-0}" = 1 ]; then
  open "$DEST_DIR/$APP"
fi
echo "Note: it's ad-hoc signed (no Developer ID), so after an update macOS may ask once to let it read the GitHub tokens you pasted into Settings."
__INSTALL_BODY__
