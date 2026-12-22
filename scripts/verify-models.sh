#!/bin/sh
# Runs the checked-in TLA+ models with the pinned everystate, so a change that breaks a modelled
# property fails the verify loop (no PR description involved). Each model also has a config that
# plants a known bug and must keep failing on its named property, so a model that lost the
# ability to fail fails here too. Models in .agents/skills/verify-runner-dashboard/model:
#   VerifyRuns.cfg                     must pass                      (exit 0)
#   VerifyRunsPortRace.cfg             must violate NoSharedPort      (exit 12)
#   AlertLifecycleOffline.cfg          must pass, safety and liveness (exit 0)
#   AlertLifecycleDisk.cfg             must pass, safety and liveness (exit 0)
#   AlertLifecycleRenotify.cfg         must violate OneNotificationPerIncident (exit 12)
#   AlertLifecycleStaleResolve.cfg     must violate StaleNeverResolves         (exit 12)
#   AlertLifecycleForgetAnnounced.cfg  must violate NoDuplicateAfterRestart    (exit 12)
#   AlertLifecyclePauseDrop.cfg        must violate KeepsFailingIsAnnounced    (exit 13, liveness)
# Models in .agents/skills/verify-fleet-scheduler/model:
#   FleetScheduler.cfg                 must pass, safety              (exit 0)
#   FleetSchedulerLive.cfg             must pass, safety and liveness (exit 0)
#   FleetSchedulerSplitReserve.cfg     must violate NoOvercommit           (exit 12)
#   FleetSchedulerStalePlace.cfg       must violate NoAssignToStale        (exit 12)
#   FleetSchedulerMemQueue.cfg         must violate AcceptedNeverLost      (exit 12)
#   FleetSchedulerNoFence.cfg          must violate OneAcceptedAttempt     (exit 12)
#   FleetSchedulerAmoRequeue.cfg       must violate AtMostOnceNeverRepeats (exit 12)
#   FleetSchedulerStarve.cfg           must violate QueuedEventuallyRuns   (exit 13, liveness)
#   FleetSchedulerLeaseStop.cfg        must violate LeaseStopIsNoResult    (exit 12)
#   FleetQuarantine.cfg                must pass, safety              (exit 0)
#   FleetQuarantineNeedsReservation.cfg  must violate EveryFailureOpens     (exit 12)
#   FleetQuarantineNoCharge.cfg          must violate QuarantineHoldsCharge (exit 12)
#   FleetQuarantineReportClears.cfg      must violate OnlyOperatorCloses    (exit 12)
#   FleetQuarantineReplayMoves.cfg       must violate OnlyOperatorCloses    (exit 12)
#   FleetQuarantineForgetClears.cfg      must violate OnlyOperatorCloses    (exit 12)
#   FleetQuarantinePlaceQuarantined.cfg  must violate NoAssignToQuarantined (exit 12)
#   FleetQuarantineIgnoreTrust.cfg       must violate TrustMatches          (exit 12)
#   FleetQuarantineChooseManual.cfg      must violate ManualNeverChosen     (exit 12)
#   FleetQuarantineKeepsForbidden.cfg    must violate StartsWherePermitted  (exit 12)
#   FleetQuarantineCancelAbandons.cfg    must violate NothingAbandoned      (exit 12)
#   FleetQuarantineObserveKeeps.cfg      must violate SettledIsReleased     (exit 12)
#   FleetQuarantineBlindStop.cfg         must violate NothingLeftUnseen     (exit 12)
#   ThreadPlacementRedecide.cfg        must violate TerminalStays          (exit 12)
#   ThreadPlacementSteal.cfg           must violate LocalNeverLaunched     (exit 12)
#   ThreadPlacementRevive.cfg          must violate ExpiredNeverRevived       (exit 12)
#   ThreadPlacementStaleReport.cfg     must violate StaleReportRefused        (exit 12)
#   ThreadPlacementNoFence.cfg         must violate FenceMonotonic            (exit 12)
#   ThreadPlacementRecomputeClock.cfg  must violate ExpiredNeverRevived       (exit 12)
#   ThreadPlacementRecomputeTtl.cfg    must violate ExpiredNeverRevived       (exit 12)
#   ThreadPlacementPrelockClock.cfg    must violate StaleReportRefused        (exit 12)
#   ThreadPlacementDecreasingFence.cfg must violate FenceMonotonic            (exit 12)
#   ThreadPlacementNoExpiry.cfg        must violate PastDeadlineReclaimed     (exit 12)
# Any tool or config error fails the script.
set -eu
CDPATH='' cd -- "$(dirname "$0")/.."
root=$(pwd)

version=0.4.3
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) platform=darwin-arm64 sha=0e66f2306b6160ca1460a8948db09131a993fa841cdd7e383569e2cbedf5933c ;;
  Darwin-x86_64) platform=darwin-x64 sha=67873728983683c5baf6c092eb71647e25b68b1d6fa8860b7684ba318be1dfcc ;;
  Linux-x86_64) platform=linux-x64 sha=26161aee384d53a5872574161ca1c841bc5609143b5cc676a7b37443fbafa28d ;;
  Linux-aarch64 | Linux-arm64) platform=linux-arm64 sha=563d074b2cc78e8f807742263ddba347a5b2e605d574f48cfd3674aaca6d4d05 ;;
  *) echo "verify-models: no pinned everystate $version for $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

# Download, verify and unpack into a fresh private directory every run: a shared cache path could
# let another local user swap the binary after the checksum.
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT INT TERM
asset="everystate-$platform.tar.gz"
curl -fsSL "https://github.com/mattzcarey/everystate/releases/download/v$version/$asset" -o "$dir/$asset"
got=$(shasum -a 256 "$dir/$asset" | cut -d' ' -f1)
[ "$got" = "$sha" ] || { echo "verify-models: sha256 mismatch for $asset ($got)" >&2; exit 1; }
tar -xzf "$dir/$asset" -C "$dir"
chmod 755 "$dir/everystate"
bin="$dir/everystate"

cd .agents/skills/verify-runner-dashboard/model
fail() { echo "verify-models: $*" >&2; exit 1; }

# The search must pass: exit 0, status ok, at least one state, nothing left on the queue.
pass() {
  status=0
  "$bin" -json -config "$1" "$2" >"$dir/out.json" || status=$?
  out=$(tail -n 1 "$dir/out.json")
  [ "$status" -eq 0 ] || fail "$1 exited $status, expected 0"
  printf '%s' "$out" | grep -q '"status":"ok"' || fail "$1 did not finish ok: $out"
  printf '%s' "$out" | grep -Eq '"distinct":[1-9][0-9]*,' || fail "$1 searched no states: $out"
  printf '%s' "$out" | grep -q '"queue":0,' || fail "$1 left states on the queue: $out"
  echo "verify-models: $1 ok, $(printf '%s' "$out" | sed -E 's/.*"distinct":([0-9]+).*/\1/') states"
}

# The planted bug must still be found: the exact exit code and property (not TypeOK or another).
# $3 is 12 for an invariant, 13 for a temporal property.
fails() {
  kind=invariant
  [ "$3" -eq 13 ] && kind=liveness
  status=0
  "$bin" -json -config "$1" "$2" >"$dir/out.json" || status=$?
  out=$(tail -n 1 "$dir/out.json")
  [ "$status" -eq "$3" ] || fail "$1 exited $status, expected $3"
  printf '%s' "$out" | grep -q "\"status\":\"$kind\",\"name\":\"$4\"" ||
    fail "$1 violated something other than $4: $(printf '%s' "$out" | cut -c1-200)"
  echo "verify-models: $1 violates $4, as planted"
}

pass VerifyRuns.cfg VerifyRuns.tla
fails VerifyRunsPortRace.cfg VerifyRuns.tla 12 NoSharedPort
pass AlertLifecycleOffline.cfg AlertLifecycle.tla
pass AlertLifecycleDisk.cfg AlertLifecycle.tla
fails AlertLifecycleRenotify.cfg AlertLifecycle.tla 12 OneNotificationPerIncident
fails AlertLifecycleStaleResolve.cfg AlertLifecycle.tla 12 StaleNeverResolves
fails AlertLifecycleForgetAnnounced.cfg AlertLifecycle.tla 12 NoDuplicateAfterRestart
fails AlertLifecyclePauseDrop.cfg AlertLifecycle.tla 13 KeepsFailingIsAnnounced

cd "$root/.agents/skills/verify-fleet-scheduler/model"
pass FleetScheduler.cfg FleetScheduler.tla
pass FleetSchedulerLive.cfg FleetScheduler.tla
fails FleetSchedulerSplitReserve.cfg FleetScheduler.tla 12 NoOvercommit
fails FleetSchedulerStalePlace.cfg FleetScheduler.tla 12 NoAssignToStale
fails FleetSchedulerMemQueue.cfg FleetScheduler.tla 12 AcceptedNeverLost
fails FleetSchedulerNoFence.cfg FleetScheduler.tla 12 OneAcceptedAttempt
fails FleetSchedulerAmoRequeue.cfg FleetScheduler.tla 12 AtMostOnceNeverRepeats
fails FleetSchedulerStarve.cfg FleetScheduler.tla 13 QueuedEventuallyRuns
fails FleetSchedulerLeaseStop.cfg FleetScheduler.tla 12 LeaseStopIsNoResult
pass FleetQuarantine.cfg FleetQuarantine.tla
fails FleetQuarantineNeedsReservation.cfg FleetQuarantine.tla 12 EveryFailureOpens
fails FleetQuarantineNoCharge.cfg FleetQuarantine.tla 12 QuarantineHoldsCharge
fails FleetQuarantineReportClears.cfg FleetQuarantine.tla 12 OnlyOperatorCloses
fails FleetQuarantineReplayMoves.cfg FleetQuarantine.tla 12 OnlyOperatorCloses
fails FleetQuarantineForgetClears.cfg FleetQuarantine.tla 12 OnlyOperatorCloses
fails FleetQuarantinePlaceQuarantined.cfg FleetQuarantine.tla 12 NoAssignToQuarantined
fails FleetQuarantineIgnoreTrust.cfg FleetQuarantine.tla 12 TrustMatches
fails FleetQuarantineChooseManual.cfg FleetQuarantine.tla 12 ManualNeverChosen
fails FleetQuarantineKeepsForbidden.cfg FleetQuarantine.tla 12 StartsWherePermitted
fails FleetQuarantineCancelAbandons.cfg FleetQuarantine.tla 12 NothingAbandoned
fails FleetQuarantineObserveKeeps.cfg FleetQuarantine.tla 12 SettledIsReleased
fails FleetQuarantineBlindStop.cfg FleetQuarantine.tla 12 NothingLeftUnseen
pass ThreadPlacement.cfg ThreadPlacement.tla
fails ThreadPlacementSplit.cfg ThreadPlacement.tla 12 HostBound
fails ThreadPlacementStale.cfg ThreadPlacement.tla 12 FreshOnly
fails ThreadPlacementLost.cfg ThreadPlacement.tla 12 OneGrant
fails ThreadPlacementRedecide.cfg ThreadPlacement.tla 12 TerminalStays
fails ThreadPlacementSteal.cfg ThreadPlacement.tla 12 LocalNeverLaunched
fails ThreadPlacementRevive.cfg ThreadPlacement.tla 12 ExpiredNeverRevived
fails ThreadPlacementStaleReport.cfg ThreadPlacement.tla 12 StaleReportRefused
fails ThreadPlacementNoFence.cfg ThreadPlacement.tla 12 FenceMonotonic
fails ThreadPlacementRecomputeClock.cfg ThreadPlacement.tla 12 ExpiredNeverRevived
fails ThreadPlacementRecomputeTtl.cfg ThreadPlacement.tla 12 ExpiredNeverRevived
fails ThreadPlacementPrelockClock.cfg ThreadPlacement.tla 12 StaleReportRefused
fails ThreadPlacementDecreasingFence.cfg ThreadPlacement.tla 12 FenceMonotonic
fails ThreadPlacementNoExpiry.cfg ThreadPlacement.tla 12 PastDeadlineReclaimed
pass AutomaticDispatch.cfg AutomaticDispatch.tla
# Not planted bugs: a slot held with no child is reachable, which is the stated cost, and each of
# the two paths below reaches it on its own.
fails AutomaticCost.cfg AutomaticDispatch.tla 12 NoCost
fails AutomaticCostRecord.cfg AutomaticDispatch.tla 12 NoCostByRecord
fails AutomaticCostHandshake.cfg AutomaticDispatch.tla 12 NoCostByHandshake
fails AutomaticDropGrant.cfg AutomaticDispatch.tla 12 CostExplained
fails AutomaticLockEarly.cfg AutomaticDispatch.tla 12 OneChild
fails AutomaticHeldAsGrant.cfg AutomaticDispatch.tla 12 OwnGrantOnly
fails AutomaticFallback.cfg AutomaticDispatch.tla 12 FleetNeverLocal
fails AutomaticWait.cfg AutomaticDispatch.tla 13 Starts
fails AutomaticPublishLate.cfg AutomaticDispatch.tla 12 FailsOnlyNamed
fails AutomaticRefuseKeeps.cfg AutomaticDispatch.tla 12 CostExplained
echo "verify-models: ok"
