# Built into the app, so the installed app decides what runs. Resets the app's own source copy
# to GitHub's main, then runs that revision's installer.
# Env: SOURCE (the copy), REPO (its GitHub URL), LOCK (the process ID file),
# INSTALL_DIR and RELAUNCH for install-app.sh.
set -eu
# Any copy of the app that starts while this process lives keeps fleet changes from starting.
# exec keeps the process ID, so the installer holds it too.
echo $$ > "$LOCK"
mkdir -p "$SOURCE"
cd "$SOURCE"
[ -d .git ] || git init --quiet
git fetch --quiet --depth 1 "$REPO" main
git checkout --quiet --force --detach FETCH_HEAD
git clean -fdq
echo "Building $(git rev-parse HEAD) in $SOURCE"
exec sh scripts/install-app.sh
