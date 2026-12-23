#!/bin/bash
# Runs inside the Cell as its `agent` user. The app under test runs as `app`, which has no sudo and
# cannot read the tester's files.
#   cell.sh prepare                      install the tester's tools
#   cell.sh build <name>                 unpack a source archive from stdin and build it
#   cell.sh start <name> <session> <port>  start a build with its own empty data folder
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
HERE=/home/agent/fleet-verify

case "$1" in
  prepare)
    sudo apt-get update -qq
    sudo -E apt-get install -y -qq poppler-utils >/dev/null
    id app >/dev/null 2>&1 || sudo useradd -m -s /bin/bash app
    sudo install -d -o app -g app -m 750 /srv/app
    chmod 700 /home/agent
    mkdir -p "$HERE/sessions"
    cd "$HERE/tester"
    bun install --silent # one exact, dependency-free package
    node node_modules/playwright-core/cli.js install ffmpeg >/dev/null
    sudo install -D -m 755 "$HERE/tester/recipe/app.sh" /opt/recipe/app.sh
    ;;
  build)
    dir="/srv/app/$2"
    cat >"$HERE/$2.tar.gz"
    # git puts the commit id in the archive, so the Cell can say which commit it really unpacked.
    git get-tar-commit-id < <(gunzip -c "$HERE/$2.tar.gz" 2>/dev/null)
    sudo -u app mkdir "$dir"
    sudo -u app tar -xzf - --strip-components=1 -C "$dir" <"$HERE/$2.tar.gz"
    sudo -iu app /opt/recipe/app.sh build "$dir" >"$HERE/$2-build.log" 2>&1 || { tail -30 "$HERE/$2-build.log" >&2; exit 1; }
    ;;
  start)
    data="/srv/app/data-$3-$2"
    sudo -u app mkdir "$data"
    sudo systemd-run --quiet --unit "app-$3-$2" --uid app --gid app -p MemoryMax=1G \
      /opt/recipe/app.sh start "/srv/app/$2" "$4" "$data"
    for _ in $(seq 60); do
      curl -fsS -o /dev/null "http://localhost:$4/" 2>/dev/null && exit 0
      sleep 1
    done
    sudo journalctl -u "app-$3-$2" -n 30 --no-pager >&2
    exit 1
    ;;
esac
