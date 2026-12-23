#!/bin/bash
# Runs inside the Cell as its `agent` user. No code under test ever runs as `agent`.
#   cell.sh prepare                        install the tester's tools
#   cell.sh build <name>                   unpack a source archive from stdin and build it
#   cell.sh start <name> <session> <port>  start a build with its own identity and empty data folder
#
# Each build has its own user while it builds. After that its files belong to root, so no running app can change
# itself or the other version. Each running app gets a throwaway identity and one writable folder.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
HERE=/home/agent/fleet-verify

case "$1" in
  prepare)
    sudo apt-get update -qq
    sudo -E apt-get install -y -qq poppler-utils >/dev/null
    chmod 700 /home/agent
    mkdir -p "$HERE/sessions"
    cd "$HERE/tester"
    bun install --silent # one exact, dependency-free package
    node node_modules/playwright-core/cli.js install ffmpeg >/dev/null
    sudo install -D -m 755 "$HERE/tester/recipe/app.sh" /opt/recipe/app.sh
    # Only the tester may open a connection to an app. One app cannot reach another one.
    for ipt in iptables ip6tables; do
      sudo "$ipt" -I OUTPUT -o lo -p tcp --dport 3000:3099 -m conntrack --ctstate NEW -m owner ! --uid-owner agent -j REJECT
    done
    ;;
  build)
    user="build-$2"
    dir="/srv/app/$2"
    cat >"$HERE/$2.tar.gz"
    # git puts the commit id in the archive, so the Cell can say which commit it really unpacked.
    git get-tar-commit-id < <(gunzip -c "$HERE/$2.tar.gz" 2>/dev/null)
    sudo useradd --no-create-home --home-dir "$dir/home" --shell /bin/bash "$user"
    sudo install -d -m 755 /srv/app
    sudo install -d -o "$user" -g "$user" -m 700 "$dir"
    sudo -u "$user" mkdir "$dir/home" "$dir/source"
    sudo -u "$user" tar -xzf - --strip-components=1 -C "$dir/source" <"$HERE/$2.tar.gz"
    rm "$HERE/$2.tar.gz"
    sudo -u "$user" env -i HOME="$dir/home" PATH=/usr/local/bin:/usr/bin:/bin \
      /opt/recipe/app.sh build "$dir/source" >"$HERE/$2-build.log" 2>&1 || { tail -30 "$HERE/$2-build.log" >&2; exit 1; }
    sudo pkill -KILL -u "$user" || true
    sudo chown -R root:root "$dir"
    sudo chmod -R u=rwX,go=rX "$dir"
    ;;
  start)
    unit="app-$3-$2"
    sudo systemd-run --quiet --unit "$unit" -p DynamicUser=yes -p StateDirectory="$unit" -p ProtectSystem=strict \
      -p ProtectHome=yes -p PrivateTmp=yes -p NoNewPrivileges=yes -p MemoryMax=1G \
      --setenv=HOME="/srv/app/$2/home" \
      /opt/recipe/app.sh start "/srv/app/$2/source" "$4" "/var/lib/$unit"
    for _ in $(seq 60); do
      if curl -fsS -o /dev/null "http://localhost:$4/" 2>/dev/null; then
        # The answer must come from this app, not from another one that took the port first.
        pid=$(sudo ss -Hltnp "sport = :$4" | sed -n 's/.*pid=\([0-9]*\).*/\1/p' | head -1)
        grep -q "/$unit.service" "/proc/$pid/cgroup" && exit 0
        echo "Another process holds port $4." >&2
        exit 1
      fi
      sleep 1
    done
    sudo journalctl -u "$unit" -n 30 --no-pager >&2
    exit 1
    ;;
esac
