# Built into the app, so the installed app decides what runs. Resets the app's own source copy
# to GitHub's main, then runs that revision's installer.
# Env: SOURCE (the copy), REPO (its GitHub URL), LOCK (the process ID file),
# INSTALL_DIR and RELAUNCH for install-app.sh.
set -eu
mkdir -p "$SOURCE"
# Any copy of the app that starts while this process lives keeps fleet changes from starting.
# The installer runs as a child, so the file goes away when the whole update ends.
echo $$ > "$LOCK"
trap 'rm -f "$LOCK"' EXIT
cd "$SOURCE"
[ -d .git ] || git init --quiet
git fetch --quiet --depth 1 "$REPO" main
git checkout --quiet --force --detach FETCH_HEAD
git clean -fdq
echo "Building $(git rev-parse HEAD) in $SOURCE"
sh scripts/install-app.sh
