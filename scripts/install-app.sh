#!/bin/sh
# Builds Runner Dashboard and installs it as /Applications/Runner Dashboard.app.
#
#   sh scripts/install-app.sh
#
# Env overrides: INSTALL_DIR (default /Applications), SKIP_BUILD=1 to install
# the last build without rebuilding.
#
# The app is built with its Git commit (RUNNER_DASHBOARD_COMMIT, "-dirty" when tracked
# files had uncommitted changes) and the repository's HTTPS URL (RUNNER_DASHBOARD_REPO,
# taken from origin unless set). Its Update button compares that commit with main.
# RELAUNCH=1 opens the app after installing it.
#
# The new copy is staged next to the destination, then swapped in with two
# renames, so a failed build or copy leaves the installed app untouched.
# Pasted GitHub tokens and settings live in the Keychain and
# ~/Library/Application Support, not in the app, so they survive reinstalls.
set -eu

APP="Runner Dashboard.app"
ROOT="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
# A relative INSTALL_DIR is relative to the checkout, as before. One absolute path serves
# both the lock and the install.
DEST_DIR="${INSTALL_DIR:-/Applications}"
case "$DEST_DIR" in
  /*) ;;
  *) DEST_DIR="$ROOT/$DEST_DIR" ;;
esac

# One install at a time into a folder, from Terminal or from the app's Update button, so two
# installs never stage or swap the same bundle.
if [ -z "${RUNNER_DASHBOARD_INSTALL_LOCKED:-}" ]; then
  status=0
  INSTALL_DIR="$DEST_DIR" RUNNER_DASHBOARD_INSTALL_LOCKED=1 \
    lockf -k -t 0 "$DEST_DIR/.$APP.install-lock" sh "$ROOT/scripts/install-app.sh" "$@" || status=$?
  [ "$status" = 75 ] && echo "error: another install of Runner Dashboard into $DEST_DIR is running. Try again after it finishes." >&2
  exit "$status"
fi

cd "$(dirname "$0")/.."
BUILT="target/release/bundle/macos/$APP"

if [ "${SKIP_BUILD:-0}" != 1 ]; then
  pnpm install --frozen-lockfile
  commit=$(git rev-parse HEAD)
  git diff --quiet HEAD || commit="$commit-dirty"
  repo="${RUNNER_DASHBOARD_REPO:-$(git remote get-url origin | sed -E 's#^(ssh://)?git@github\.com[:/]#https://github.com/#')}"
  case "$repo" in
    http://*@* | https://*@*) echo "error: the repository URL has credentials in it. Use an SSH remote or Git's credential helper." >&2; exit 1 ;;
  esac
  RUNNER_DASHBOARD_COMMIT=$commit RUNNER_DASHBOARD_REPO=$repo pnpm tauri build
fi
[ -d "$BUILT" ] || { echo "error: $BUILT wasn't built" >&2; exit 1; }
codesign --verify --deep --strict "$BUILT"

if [ ! -w "$DEST_DIR" ]; then
  echo "error: $DEST_DIR isn't writable by $(id -un)" >&2
  exit 1
fi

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
