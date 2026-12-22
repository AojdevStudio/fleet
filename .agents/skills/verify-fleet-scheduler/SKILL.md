---
name: verify-fleet-scheduler
description: Model-check the Fleet workload scheduler protocol (docs/SCHEDULER.md) with TLA+ - racing submitters, placement and reservations, stale observations, leases and fences, cut-off workers, AtMostOnce jobs and NeedsConfirmation, scheduler restarts, the age hold against starvation, and quarantine after a failed cleanup with trust classes, manual machines and cancels. Use whenever changing the scheduler design, its invariant table, or crates/fleet-sched's Scheduler::apply, place, lease expiry, Resolve, quarantine, restart reload or the worker's lease, stop and cleanup handling.
---

# Verify Fleet Scheduler

`model/FleetScheduler.tla` models the scheduler protocol from `docs/SCHEDULER.md`. The model
has submitters, the scheduler and its SQLite ledger, and one worker per machine. It checks the
design's invariants 1, 2 and 4 to 8, and the failure table's rule that a worker's stop for a lost
lease is not a result, over every order of steps in a small fleet.

- **Harm prevented:** a machine reserved past its protected share, work sent to a machine
  nobody has heard from, an accepted job lost on restart, a stale attempt's result accepted,
  an AtMostOnce job (a deploy, a message, a payment) run twice, and a large job starved by a
  stream of small ones.
- **Bounds:** 2 machines with 3 core units each (1 protected), 3 jobs (j1 1 unit Idempotent,
  j2 1 unit AtMostOnce and sent by both submitters, j3 2 units Idempotent), 2 submitters. The
  safety config allows 2 cut-offs and 1 restart. The liveness config allows 1 of each, and j1
  and j2 come back as new work after they finish, so small jobs never stop.

## Run it

```sh
sh scripts/verify-models.sh
```

That runs every model in the repo with the pinned everystate 0.4.3, in the verify loop and in
CI. To run one config by hand, from `.agents/skills/verify-fleet-scheduler/model/`:
`everystate -config FleetSchedulerLive.cfg FleetScheduler.tla`. Exit 0 passes, 12 is a broken
invariant, 13 a broken liveness property. Read a counterexample with the pstack `/statechart`
skill, which tells the shortest failing path in plain words.

## What each config proves

| Config | Result | Meaning |
| --- | --- | --- |
| `FleetScheduler.cfg` | passes | Every safety invariant holds: `NoOvercommit`, `NoAssignToStale`, `AcceptedNeverLost`, `OneAcceptedAttempt`, `LeaseHasReservation`, `AtMostOnceNeverRepeats`, `LeaseStopIsNoResult`. |
| `FleetSchedulerLive.cfg` | passes | Under fairness, every queued job is assigned (`QueuedEventuallyRuns`), including j3 while small jobs keep arriving. |
| `FleetSchedulerSplitReserve.cfg` | fails `NoOvercommit` | Checking free capacity and reserving in two transactions lets two placements share the same free units. |
| `FleetSchedulerStalePlace.cfg` | fails `NoAssignToStale` | Placement that ignores observation age sends work to a cut-off machine. |
| `FleetSchedulerMemQueue.cfg` | fails `AcceptedNeverLost` | A queue kept only in memory loses an acked job on restart. |
| `FleetSchedulerNoFence.cfg` | fails `OneAcceptedAttempt` | Without the fence check, a cut-off worker's old result is accepted while the retry is live. |
| `FleetSchedulerAmoRequeue.cfg` | fails `AtMostOnceNeverRepeats` | Queuing an expired AtMostOnce job again runs it a second time beside the cut-off copy. |
| `FleetSchedulerStarve.cfg` | fails `QueuedEventuallyRuns` | Without the age hold, small jobs keep one unit busy on each machine and j3 never fits. |
| `FleetSchedulerLeaseStop.cfg` | fails `LeaseStopIsNoResult` | A scheduler that takes the worker's report of a stop for a lost lease as the job's result ends an Idempotent job that should run again. |

The fairness assumption: the scheduler keeps placing and ageing jobs, workers keep receiving,
starting, finishing and reporting that nothing of an attempt is left, a cut link comes back, a connected worker keeps reporting
observations, and someone answers NeedsConfirmation. All of it is weak fairness. Submitters,
cut-offs, crashes and record collection get none. Cut-offs and crashes are bounded, so the
liveness property says "once failures stop".

## Quarantine, trust and manual machines

`model/FleetQuarantine.tla` models what a failed cleanup holds. It keeps assigned and running jobs
apart, which FleetScheduler.tla does not, because a cancel or an expiry ends the reservation of an
attempt that never started and not that of a running one.

- **Harm prevented:** a job sent to a machine where an earlier attempt left something, a
  quarantine that disappears or moves to another machine, and a job that lands on a machine of the
  wrong trust class or on a manual one.
- **Bounds:** 3 machines with 2 units each (m1 trusted, m2 disposable, m3 trusted and manual), 2 jobs
  of 1 unit (j1 trusted, j2 disposable), 2 attempts per job, and 2 changes of the fleet, each a
  restart under a configuration that declares m1 trusted, disposable, manual or not at all, or a
  `Forget`. That is 3,664,019 states. A run with 3 attempts per job and 1 change was stopped
  unfinished after 14 minutes on 2026-12-22, so nothing is claimed beyond these bounds.
- **The properties come from the events.** `must` is the set of failed cleanups that no operator has
  cleared, `reported` is the set of started attempts that an observation left out, and `last` is the
  last assignment, start or failed cleanup. Each step writes them from the event alone. A planted bug
  changes only what the scheduler or the worker does, so it cannot tell the property that something
  went wrong.

| Config | Result | Replayed by |
| --- | --- | --- |
| `FleetQuarantine.cfg` | passes | |
| `FleetQuarantineNeedsReservation.cfg` | fails `EveryFailureOpens`: a cancel or an expiry before the report hides a failed cleanup | `trace_needs_reservation` |
| `FleetQuarantineNoCharge.cfg` | fails `QuarantineHoldsCharge`: a quarantine without its charge | `trace_no_charge` |
| `FleetQuarantineReportClears.cfg` | fails `OnlyOperatorCloses`: an observation closes a quarantine | `trace_report_clears` |
| `FleetQuarantineReplayMoves.cfg` | fails `OnlyOperatorCloses`: a restart under another configuration moves a quarantine | `trace_replay_moves` |
| `FleetQuarantineForgetClears.cfg` | fails `OnlyOperatorCloses`: `Forget` drops a quarantine | `trace_forget_clears` |
| `FleetQuarantinePlaceQuarantined.cfg` | fails `NoAssignToQuarantined` | `trace_place_quarantined` |
| `FleetQuarantineIgnoreTrust.cfg` | fails `TrustMatches` | `trace_ignore_trust` |
| `FleetQuarantineChooseManual.cfg` | fails `ManualNeverChosen` | `trace_choose_manual` |
| `FleetQuarantineKeepsForbidden.cfg` | fails `StartsWherePermitted`: a job assigned before a configuration change starts on a machine that is now forbidden | `trace_keeps_forbidden` |
| `FleetQuarantineCancelAbandons.cfg` | fails `NothingAbandoned`: a cancel leaves a pending reservation | `trace_cancel_abandons` |
| `FleetQuarantineObserveKeeps.cfg` | fails `SettledIsReleased`: a report without a started attempt leaves its live reservation | `trace_observe_keeps` |
| `FleetQuarantineBlindStop.cfg` | fails `NothingLeftUnseen`: the worker does not look again after a stop | `trace_blind_stop` |

The replays are in `crates/fleet-sched/tests/invariants/model_traces.rs`. `trace_blind_stop` runs the
real worker and is in `crates/fleet-sched/tests/quarantine/worker.rs`. When a config's trace
changes, change its replay.

It is a safety check. It does not claim that a quarantine is ever cleared, or that a job on a
quarantined machine finishes. It leaves out freshness, demand sizes other than one unit, VM host
budgets, `NeedsConfirmation`, a report that arrives twice, and a worker that reports a command it
was never allowed to start. Generated event sequences in `tests/invariants` cover the last two and
the sizes. A configuration that makes a machine too small also takes back what has not started there.
Only `tests/quarantine/reports.rs` covers that. The model assumes that the worker's look finds what is
left. "Limits of these guarantees" in `docs/SCHEDULER.md` says what the look misses.

## Timing assumptions the model relies on

The model has no clock. It assumes the following, and the Rust must make them true:

- A connected worker heartbeats and observes faster than the lease limit and the stale limit.
- The stale limit is shorter than the lease limit, so a retry never goes back to the cut-off
  machine during the same cut-off.
- A worker's copy of a lease runs out no later than the scheduler's, so a cut-off worker never
  starts an attempt the scheduler has already expired.

`Lease` in `crates/fleet-sched/src/worker/attempt.rs` makes the first one true for the whole
attempt. Its task renews the lease from the accepted start until the finish report is answered, also
while the worker uploads artifacts or cleans up. The worker's own deadline (the third one) stops a
command that runs. After the command has ended it stops nothing, so an outage in between ends in a
renewal or a refusal, and not in a second run. `begin` makes the third one true at the start: it never starts the command after its local deadline, and reports `NotStarted` instead.
`config::check_timing` refuses timing values that break the first two.

## What the Rust must match

The models were last synced with `crates/fleet-sched` on the branch `feat/m4-trust-quarantine`.
Mirror every change to these by hand, then rerun the models.

| Model step | Rust |
| --- | --- |
| `Submit` | `Scheduler::submit` in `src/core/scheduler.rs` |
| `Place`, `Admits`, `Assign` | `Scheduler::place_queue` and `place` in `src/core/place.rs` |
| `Age` (fits on the machine when empty) | the hold in `place_queue`, placed with `FleetView::without_fleet_work`, which drops the claims and gives back the CPU and memory Fleet's own processes use |
| `Start` | `start` and `begin` in `src/worker/attempt.rs`, after `Scheduler::start` |
| `Finish`, fence check | `Scheduler::finish` |
| `LeaseRunsOut`, `ReportLeaseLost` | `Lease::halted` and `supervise` in `src/worker/attempt.rs` (reports `ExitStatus::LeaseLost`) and `Scheduler::finish` |
| `Refused` | the heartbeat answer in `renew` |
| `Release`, `Reconcile` | `Scheduler::observe`, with `live` from `observe_loop` in `src/worker/mod.rs` |
| `Expire` | `Scheduler::expire_pending` and `Scheduler::expire_leases` |
| `Resolve` | `Scheduler::resolve`, and `Scheduler::finish` with `NotStarted` from the worker |
| `Restart` | `Owner::start` in `src/service/owner.rs` and `Scheduler::restart` |
| FleetQuarantine: `Finish` | `stop`, `nothing_left` and `clean_up` in `src/worker/attempt.rs`, then `Scheduler::open_quarantine` and `Scheduler::finish` |
| FleetQuarantine: `Omit`, `Clear`, `Forget`, `Cancel`, `Expire` | `Scheduler::observe`, `clear_quarantine`, `forget`, `cancel`, `expire_pending` and `expire_leases`, with `release` |
| FleetQuarantine: `Restart` | `Event::Configured`, logged by `Owner::start` when the configuration changed, then `Scheduler::withdraw_unstarted` |
| FleetQuarantine: `Admits` | `permitted` and the quarantine check in `src/core/place.rs` |

## What it does not cover

It checks the design and the steps above, not every line of the Rust. Property tests in
`crates/fleet-sched/tests/invariants` must cover what the models leave out: compatibility and the
allowed classes and projects (invariant 3), health, foreign load, memory and disk readings, VM host
budgets, the completion-time estimate, priorities other than age, explain replay (invariant 10), and
source state and artifacts (invariant 9), and stop orders, which `Scheduler::stops` derives
from the reservations and which `stops_follow_state` checks. FleetScheduler.tla treats Leased and Running as one state, so it
leaves out `start_within`, `requeue_margin` and the `POST /started` handshake. Safety configs
leave ageing off, because a hold only ever removes placements.

## T3 delegate reservations

ThreadPlacement.tla tracks two distinct keys (`"a"`, `"b"`) racing for one host slot in
`core/threads.rs` and `service/threads.rs`. Bounds: 2 keys, 1 shared slot, wall clock
`0..2` (stepping forward and backward), lifetime setting `{1, 2}` (changeable between steps),
at most 1 restart, 1 pending lock-contended `Finish` slot, and at most 3 grants per trace.
`Grant` is the SQLite `BEGIN IMMEDIATE` transaction; it reads the clock after taking the lock,
advances the persisted `highWater` mark, stamps each hold's fixed `deadline = now + ttl`, and
durably expires any past-deadline holds in the same write. `Expire` models a repeated reserve
on a key past its deadline durably marking it expired. `StartFinish` and
`CompletePendingFinish` model a `Finish` that captures wall clock before the lock and checks
against the lock's clock (or, under `Bug = "prelock_clock"`, the pre-lock clock). `KeepLocal`
is a reserve with `local` that ends the key in `ran_locally`, holding nothing, and also
reclaims any past-deadline holds as a write step.

Every invariant is derived from trace events and never from a flag set by a planted bug:
`HostBound`, `FreshOnly`, `OneGrant`, `TerminalStays`, `LocalNeverLaunched`,
`ExpiredNeverRevived` (a hold expired by a write step never returns to live holds under clock
rollbacks, TTL changes, or restarts), `StaleReportRefused` (any accepted `Finish` or
`NotStarted` targets a non-expired hold with matching fence before its deadline using the
post-lock clock), `FenceMonotonic` (every grant's fence in `grantFences` is positive and
strictly greater than every earlier grant's fence), `CapacityCountedOnce` (broker slot charge
equals live holds and non-held states never count), and `PastDeadlineReclaimed` (no hold with
`deadline <= highWater` remains held).

Planted failing configs (all checked by `scripts/verify-models.sh` and replayed as Rust tests
in `crates/fleet-sched/src/service/threads_tests.rs`): `Split` (`HostBound`), `Stale`
(`FreshOnly`), `Lost` (`OneGrant`), `Redecide` (`TerminalStays`), `Steal`
(`LocalNeverLaunched`), `Revive` (`ExpiredNeverRevived`), `StaleReport`
(`StaleReportRefused`), `NoFence` (`FenceMonotonic`), `RecomputeClock` (`ExpiredNeverRevived`),
`RecomputeTtl` (`ExpiredNeverRevived`), `PrelockClock` (`StaleReportRefused`),
`DecreasingFence` (`FenceMonotonic`), and `NoExpiry` (`PastDeadlineReclaimed`). Run the same
verify-models command above.
This is a bounded safety check. It does not cover more than two keys, multi-slot hosts,
multiple providers, SQLite corruption, or whether a remote T3 child still runs after its hold
expires. Property tests in `crates/fleet-sched/src/core/threads_props.rs` check numerical
admission and longer random sequences against an independent oracle.

AutomaticDispatch.tla models one request ID in integrations/t3/automatic.patch:
the first call and a retry, which can run beside it or after a restart. Each
call takes the request's lock, reads the recorded tasks, sends one reserve and
waits for the reply or gives up. Sending, Fleet's commit and the reply are
separate steps, so a reserve can be committed after its call gave up, and a
reply can be lost. Only a `launch` the call heard and could use places it on
the peer, where only the follower launches. Staying here sends nothing more.

A usable launch first publishes the grant to the followers (Publish), then
records the Fleet task (Record). A follower exists only for a recorded task.
After the restart, the startup scan (Scan) follows each recorded task, and one
with no grant in memory and no launch reserves again, reads held and is failed.
Two failures keep a granted slot held with no child: the Fleet task cannot be
recorded after a usable launch (RecordFails, the call takes its grant back and
fails), and the launch handshake fails before the launch is sent
(HandshakeFails, the follower then reads held, finds no prior launch and fails
the task, as on main). One failure returns the slot: the peer refuses the
launch because it no longer holds the parent's commit (Refused, the follower
sends `not_started` and fails the task).

Invariants: OneChild (at most one child per request), FleetNeverLocal (a
Fleet-recorded task never starts locally), OwnGrantOnly (a call is placed only
on a launch it heard itself, so a held key never authorizes a launch) and
FailsOnlyNamed (a Fleet task fails only after a failed handshake, a restart
before its launch or a refused launch) and CostExplained (a slot held with no child, HeldNoChild, is reached only through
a named path: a lost reply, an unusable launch, a failed record, a failed
handshake or a restart before the launch). Temporal: Starts (every call that
starts ends, and a call that returned a task has a child here, a launch on the
peer or a visible failure). The cost is real: AutomaticCost.cfg must fail
NoCost, and AutomaticCostRecord.cfg and AutomaticCostHandshake.cfg must fail
NoCostByRecord and NoCostByHandshake, which show each new path reaching
HeldNoChild on its own. Planted bugs, each failing the named property:
LockEarly (OneChild), HeldAsGrant (OwnGrantOnly), Fallback (FleetNeverLocal),
DropGrant (CostExplained), PublishLate (FailsOnlyNamed, the record before the
publish), RefuseKeeps (CostExplained, a refusal that keeps the slot held) and
Wait (Starts). It does not model Git, timers, peer access or
whether a launched child is still running. The request lock is one variable
that a call takes and gives back in one step, so the model does not cover an
interrupt while a call takes or gives back its request's turn. It does not
model T3's database writer, so it does not show how long a link write that has
begun delays a delegate. The linked peer
proof exercises the adapters.
