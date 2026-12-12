#!/bin/sh
# See the real desktop window: build this checkout's app, open the build, and take voxl screenshots.
# Native looks (window vibrancy, traffic lights, the title bar) exist only here, not in the preview.
#
#   desktop.sh build          build the .app from this checkout
#   desktop.sh open [json]    open the build on demo data (refuses while another Runner Dashboard runs);
#                             json adds settings, such as '{"seeThrough": 0}'. demoMode stays on.
#   desktop.sh open-live <inventory.toml> <json>
#                             open the build on live data from that inventory: desktop notifications
#                             stay off and Fix in T3 Code cannot start a thread. Its reads change
#                             nothing, but Prioritize and confirmed change reviews still write.
#                             Choose only selection, folding and scrolling.
#                             json adds settings and must name the GitHub account, such as
#                             '{"orgs": [{"login": "acme", "kind": "organization", "auth": "ghCli",
#                             "repoScope": {"kind": "recent", "maxRepos": 10}}]}'.
#   desktop.sh shot <file>    wait for the screen to settle, then save a voxl screenshot
#   desktop.sh click <x> <y>  click at screen pixel x,y (as in a shot) through voxl's own input
#   desktop.sh quit           quit the build this checkout opened and close the click session
#
# Environment:
#   CARGO_TARGET_DIR    build folder (default: one per checkout on /Volumes/AgentStorage)
#   VOXL_URL            voxl on this Mac (default http://127.0.0.1:16901)
#   VOXL_PASSWORD_FILE  voxl's password cache (default ~/.config/voxl/password)
set -eu

APP="Runner Dashboard.app"
CONFIG_DIR="Library/Application Support/dev.runnerdashboard.app"
VOXL_URL="${VOXL_URL:-http://127.0.0.1:16901}"
VOXL_PASSWORD_FILE="${VOXL_PASSWORD_FILE:-$HOME/.config/voxl/password}"
SESSION="voxl-desktop-$(id -u)"

die() { echo "desktop.sh: $*" >&2; exit 1; }

[ -f package.json ] && [ -d src-tauri ] || die "run it from the repository root."
CHECKOUT="$(pwd -P)"
if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  [ "$(df -P /Volumes/AgentStorage 2>/dev/null | awk 'NR==2 {print $6}')" = /Volumes/AgentStorage ] ||
    die "/Volumes/AgentStorage is not mounted. Set CARGO_TARGET_DIR to choose a build folder."
  CARGO_TARGET_DIR="/Volumes/AgentStorage/build/cargo-target/fleet-desktop-$(printf %s "$CHECKOUT" | cksum | cut -d' ' -f1)"
fi
export CARGO_TARGET_DIR
BUILT="$CARGO_TARGET_DIR/release/bundle/macos/$APP"
EXE="$BUILT/Contents/MacOS/runner-dashboard"
# The build runs with its own HOME, so its settings, history and cleared findings never touch
# the user's, and it starts on demo data with no live polling.
STATE="$CARGO_TARGET_DIR/desktop-proof"
PID_FILE="$STATE/pid"

running_pids() { pgrep -f "/$APP/Contents/MacOS/" || true; }

# Start the build with its own HOME and the given config.json, and wait for its process.
# $1 is the config, $2 what the build shows. The rest are environment assignments for it.
launch() {
  config="$1"; shows="$2"; shift 2
  [ -x "$EXE" ] || die "no build at $BUILT. Run desktop.sh build first."
  others="$(running_pids)"
  [ -z "$others" ] || die "a Runner Dashboard already runs (pids: $(echo $others)). It may be the user's copy or another checkout's build, so leave it alone or use another Mac."
  rm -rf "$STATE/home"
  mkdir -p "$STATE/home/$CONFIG_DIR"
  printf '%s\n' "$config" >"$STATE/home/$CONFIG_DIR/config.json"
  env HOME="$STATE/home" "$@" nohup "$EXE" >"$STATE/app.log" 2>&1 &
  echo "$!" >"$PID_FILE"
  i=0
  while [ -z "$(own_pid)" ]; do
    i=$((i + 1)); [ "$i" -lt 50 ] || die "the build did not start. See $STATE/app.log."
    sleep 0.2
  done
  echo "opened: $BUILT (pid $(own_pid), $shows)"
}
# The pid open recorded, only while that process still runs this build's executable.
own_pid() {
  [ -r "$PID_FILE" ] || return 0
  pid="$(cat "$PID_FILE")"
  case "$pid" in ''|*[!0-9]*) return 0;; esac
  [ "$(ps -o comm= -p "$pid" 2>/dev/null)" = "$EXE" ] && echo "$pid"
  return 0
}

voxl() {
  [ -r "$VOXL_PASSWORD_FILE" ] || die "no voxl password at $VOXL_PASSWORD_FILE. Set VOXL_PASSWORD_FILE, or install voxl (homelab mac-mini-server/voxl/README.md)."
  # The password goes in a header read from the file, never on the command line.
  printf 'header = "Authorization: Bearer %s"\n' "$(tr -d '\r\n' <"$VOXL_PASSWORD_FILE")" |
    curl -sf -K - "$@"
}

case "${1:-}" in
  build)
    pnpm tauri build
    [ -x "$EXE" ] || die "the build finished without $EXE."
    echo "built: $BUILT"
    ;;
  open)
    extra="${2:-}"; [ -n "$extra" ] || extra='{}'
    command -v jq >/dev/null || die "jq is not installed."
    config="$(jq -n --argjson extra "$extra" '$extra + {demoMode: true}')" ||
      die "settings must be a JSON object, such as '{\"seeThrough\": 0}'."
    launch "$config" "demo data"
    ;;
  open-live)
    # Live data. The build polls the inventory's machines over SSH, Tailscale, GitHub through the
    # user's gh login, runner-up and Slopalytics, all reads. Notifications are off, and
    # RUNNER_DASHBOARD_T3 names no program, so Fix in T3 Code fails before it starts a thread and
    # Copy brief shows the brief it would have sent. The app's own write controls stay live and
    # this script can't turn them off: Prioritize changes a pull request's label on GitHub, and
    # confirming Restart or any other change review can change a machine. Never choose them.
    inventory="${2:-}"; extra="${3:-}"
    [ -f "$inventory" ] || die "usage: desktop.sh open-live <inventory.toml> <json with orgs>"
    command -v jq >/dev/null || die "jq is not installed."
    config="$(jq -n --argjson extra "$extra" --arg inv "$(CDPATH='' cd -- "$(dirname "$inventory")" && pwd -P)/$(basename "$inventory")" \
      --arg now "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
      '$extra + {demoMode: false, desktopNotifications: false, inventoryPath: $inv}
       | .orgs = [(.orgs // [])[] | {addedAt: $now} + .]
       | if (.orgs | length) == 0 then error("name the GitHub account in orgs") else . end')" ||
      die "settings must be a JSON object that names the GitHub account in orgs (see the usage above)."
    # gh keeps its login under the real HOME, which the build doesn't see.
    launch "$config" "live data from $inventory, notifications and T3 sends off" \
      GH_CONFIG_DIR="${GH_CONFIG_DIR:-$HOME/.config/gh}" RUNNER_DASHBOARD_T3=/nonexistent/t3
    ;;
  shot)
    out="${2:-}"; [ -n "$out" ] || die "usage: desktop.sh shot <file.png>"
    curl -sf "$VOXL_URL/healthz" >/dev/null || die "voxl does not answer at $VOXL_URL/healthz."
    voxl -o /dev/null "$VOXL_URL/wait?idle=600&timeout=10000" || true
    voxl -o "$out" "$VOXL_URL/screenshot" || die "voxl refused the screenshot. Check the password file."
    echo "saved: $out"
    ;;
  click)
    # Input goes through voxl, which holds the Accessibility grant. Never use osascript or
    # System Events from an agent shell: macOS then asks a permission question on the Mac's
    # screen that nobody answers. voxl's web client is driven in a private agent-browser session
    # sized to the screen, so page pixels are screen pixels.
    x="${2:-}"; y="${3:-}"
    for n in "$x" "$y"; do
      case "$n" in ''|*[!0-9]*) die "usage: desktop.sh click <x> <y> (whole screen pixels)";; esac
    done
    command -v agent-browser >/dev/null || die "agent-browser is missing (agent-browser install)."
    case "$(agent-browser --session "$SESSION" get url 2>/dev/null)" in
      "$VOXL_URL"/*) ;;
      *)
        mkdir -p "$STATE"
        size="$STATE/screen-size.png"
        voxl -o "$size" "$VOXL_URL/screenshot" || die "voxl refused the screenshot. Check the password file."
        w="$(sips -g pixelWidth "$size" | awk '/pixelWidth/ {print $2}')"
        h="$(sips -g pixelHeight "$size" | awk '/pixelHeight/ {print $2}')"
        rm -f "$size"
        # voxl signs a page in from ?token=. jq reads the password file and the batch goes in
        # on stdin, so the password never appears in a process's arguments.
        jq -cn --rawfile p "$VOXL_PASSWORD_FILE" --arg u "$VOXL_URL" --arg w "$w" --arg h "$h" \
          '[["set", "viewport", $w, $h], ["open", ($u + "/?token=" + ($p | gsub("[\r\n]"; "") | @uri))]]' |
          agent-browser --session "$SESSION" batch --bail >/dev/null || die "the voxl page did not open."
        voxl -o /dev/null "$VOXL_URL/wait?idle=600&timeout=10000" || true
        ;;
    esac
    agent-browser --session "$SESSION" mouse move "$x" "$y" >/dev/null
    agent-browser --session "$SESSION" mouse down >/dev/null
    agent-browser --session "$SESSION" mouse up >/dev/null
    echo "clicked: $x,$y"
    ;;
  quit)
    agent-browser --session "$SESSION" close >/dev/null 2>&1 || true
    pid="$(own_pid)"
    if [ -z "$pid" ]; then
      rm -f "$PID_FILE"
      echo "this checkout's build is not running."
      exit 0
    fi
    kill "$pid"
    i=0
    while [ -n "$(own_pid)" ]; do
      i=$((i + 1)); [ "$i" -lt 50 ] || die "the build did not quit (pid $pid)."
      sleep 0.2
    done
    rm -f "$PID_FILE"
    echo "quit: $BUILT"
    ;;
  *)
    sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
