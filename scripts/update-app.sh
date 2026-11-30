#!/bin/sh
# Brings the installed Runner Dashboard up to date with origin/main.
#
#   sh scripts/update-app.sh
#
# Pulls main, then compares its commit with the one the installed app was built
# from. Installs with scripts/install-app.sh only when they differ.
# INSTALL_DIR works as in install-app.sh.
set -eu

cd "$(dirname "$0")/.."
APP="Runner Dashboard.app"
plist="${INSTALL_DIR:-/Applications}/$APP/Contents/Info.plist"

branch=$(git rev-parse --abbrev-ref HEAD)
if [ "$branch" != main ]; then
  echo "error: this checkout is on $branch. Switch to main, then run this again." >&2
  exit 1
fi
git pull --ff-only --quiet origin main

latest=$(git describe --always --dirty --abbrev=12)
installed=$(/usr/libexec/PlistBuddy -c "Print :CFBundleVersion" "$plist" 2>/dev/null || echo "not installed")

if [ "$installed" = "$latest" ]; then
  echo "Runner Dashboard is up to date ($latest)."
  exit 0
fi
echo "Installed: $installed. Latest: $latest. Updating…"
exec sh scripts/install-app.sh
