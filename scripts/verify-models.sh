#!/bin/sh
# Runs the checked-in TLA+ model of the runner dashboard with the pinned everystate, so a change
# that breaks the port-reservation invariant fails the verify loop (no PR description involved).
#   VerifyRuns.cfg          must pass          (exit 0)
#   VerifyRunsPortRace.cfg  must be violated   (exit 12, NoSharedPort): the race is still reachable
# Any tool or config error fails the script.
set -eu
CDPATH='' cd -- "$(dirname "$0")/.."

version=0.4.3
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) platform=darwin-arm64 sha=0e66f2306b6160ca1460a8948db09131a993fa841cdd7e383569e2cbedf5933c ;;
  Darwin-x86_64) platform=darwin-x64 sha=67873728983683c5baf6c092eb71647e25b68b1d6fa8860b7684ba318be1dfcc ;;
  Linux-x86_64) platform=linux-x64 sha=26161aee384d53a5872574161ca1c841bc5609143b5cc676a7b37443fbafa28d ;;
  Linux-aarch64 | Linux-arm64) platform=linux-arm64 sha=563d074b2cc78e8f807742263ddba347a5b2e605d574f48cfd3674aaca6d4d05 ;;
  *) echo "verify-models: no pinned everystate $version for $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

dir="${TMPDIR:-/tmp}/everystate-$version-$platform"
if [ ! -x "$dir/everystate" ]; then
  mkdir -p "$dir"
  asset="everystate-$platform.tar.gz"
  curl -fsSL "https://github.com/mattzcarey/everystate/releases/download/v$version/$asset" -o "$dir/$asset"
  got=$(shasum -a 256 "$dir/$asset" | cut -d' ' -f1)
  [ "$got" = "$sha" ] || { echo "verify-models: sha256 mismatch for $asset ($got)" >&2; exit 1; }
  tar -xzf "$dir/$asset" -C "$dir"
  chmod 755 "$dir/everystate"
fi
bin="$dir/everystate"


cd .agents/skills/verify-runner-dashboard/model
"$bin" -config VerifyRuns.cfg VerifyRuns.tla
status=0
"$bin" -config VerifyRunsPortRace.cfg VerifyRuns.tla || status=$?
if [ "$status" -ne 12 ]; then
  echo "verify-models: VerifyRunsPortRace.cfg exited $status, expected 12 (NoSharedPort violated)" >&2
  exit 1
fi
echo "verify-models: ok"
