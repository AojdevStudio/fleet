#!/bin/sh
# See the real desktop window: build this checkout's app, open the build, and take voxl screenshots.
# Native looks (window vibrancy, traffic lights, the title bar) exist only here, not in the preview.
#
#   desktop.sh build          build the .app from this checkout
#   desktop.sh open           open the build (refuses while another Runner Dashboard runs)
#   desktop.sh shot <file>    wait for the screen to settle, then save a voxl screenshot
#   desktop.sh click <x> <y>  click at screen pixel x,y (as in a shot) through voxl's own input
#   desktop.sh quit           quit the build this script opened and close the click session
#
# Environment:
#   CARGO_TARGET_DIR    build folder (default: AgentStorage when mounted, else ./target)
#   VOXL_URL            voxl on this Mac (default http://127.0.0.1:16901)
#   VOXL_PASSWORD_FILE  voxl's password cache (default ~/.config/voxl/password)
set -eu

APP="Runner Dashboard.app"
VOXL_URL="${VOXL_URL:-http://127.0.0.1:16901}"
VOXL_PASSWORD_FILE="${VOXL_PASSWORD_FILE:-$HOME/.config/voxl/password}"
SESSION="voxl-desktop-$(id -u)"

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  if [ "$(df -P /Volumes/AgentStorage 2>/dev/null | awk 'NR==2 {print $6}')" = /Volumes/AgentStorage ]; then
    CARGO_TARGET_DIR=/Volumes/AgentStorage/build/cargo-target/fleet
  else
    CARGO_TARGET_DIR="$(pwd)/target"
  fi
fi
export CARGO_TARGET_DIR
BUILT="$CARGO_TARGET_DIR/release/bundle/macos/$APP"
EXE="$BUILT/Contents/MacOS"

die() { echo "desktop.sh: $*" >&2; exit 1; }

running_pids() { pgrep -f "/$APP/Contents/MacOS/" || true; }
build_pids() { pgrep -f "$EXE/" || true; }

voxl() {
  [ -r "$VOXL_PASSWORD_FILE" ] || die "no voxl password at $VOXL_PASSWORD_FILE. Set VOXL_PASSWORD_FILE, or install voxl (homelab mac-mini-server/voxl/README.md)."
  # The password goes in a header read from the file, never on the command line.
  printf 'header = "Authorization: Bearer %s"\n' "$(tr -d '\r\n' <"$VOXL_PASSWORD_FILE")" |
    curl -sf -K - "$@"
}

case "${1:-}" in
  build)
    [ -f package.json ] && [ -d src-tauri ] || die "run it from the repository root."
    pnpm tauri build
    [ -d "$BUILT" ] || die "the build finished without $BUILT."
    echo "built: $BUILT"
    ;;
  open)
    [ -d "$BUILT" ] || die "no build at $BUILT. Run desktop.sh build first."
    others="$(running_pids)"
    [ -z "$others" ] || die "a Runner Dashboard already runs (pids: $(echo $others)). It may be the user's copy, so quit it yourself or use another Mac."
    open -n "$BUILT"
    i=0
    while [ -z "$(build_pids)" ]; do
      i=$((i + 1)); [ "$i" -lt 50 ] || die "the build did not start."
      sleep 0.2
    done
    echo "opened: $BUILT (pid $(build_pids | head -1))"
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
    case "$x$y" in ''|*[!0-9]*) die "usage: desktop.sh click <x> <y> (whole screen pixels)";; esac
    command -v agent-browser >/dev/null || die "agent-browser is missing (agent-browser install)."
    case "$(agent-browser --session "$SESSION" get url 2>/dev/null)" in
      "$VOXL_URL"/*) ;;
      *)
        shot="$(mktemp -t voxl-size).png"
        voxl -o "$shot" "$VOXL_URL/screenshot" || die "voxl refused the screenshot. Check the password file."
        w="$(sips -g pixelWidth "$shot" | awk '/pixelWidth/ {print $2}')"
        h="$(sips -g pixelHeight "$shot" | awk '/pixelHeight/ {print $2}')"
        rm -f "$shot"
        agent-browser --session "$SESSION" set viewport "$w" "$h" >/dev/null
        # voxl signs a page in from ?token=. Any process of this user can read the cache anyway.
        agent-browser --session "$SESSION" open "$VOXL_URL/?token=$(tr -d '\r\n' <"$VOXL_PASSWORD_FILE")" >/dev/null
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
    pids="$(build_pids)"
    [ -n "$pids" ] || { echo "the build is not running."; exit 0; }
    # Signal only processes whose executable sits inside this build, never the user's copy.
    kill $pids
    i=0
    while [ -n "$(build_pids)" ]; do
      i=$((i + 1)); [ "$i" -lt 50 ] || die "the build did not quit (pids: $(echo $(build_pids)))."
      sleep 0.2
    done
    echo "quit: $BUILT"
    ;;
  *)
    sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
