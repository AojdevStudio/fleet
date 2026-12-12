---
name: verify-fleet-scheduler
description: Model-check the Fleet workload scheduler protocol (docs/SCHEDULER.md) with TLA+ - racing submitters, placement and reservations, stale observations, leases and fences, cut-off workers, AtMostOnce jobs and NeedsConfirmation, scheduler restarts, and the age hold against starvation. Use whenever changing the scheduler design, its invariant table, or (once it exists) crates/fleet-sched's Scheduler::apply, place, lease expiry, Resolve or restart reload.
---

# Verify Fleet Scheduler

`model/FleetScheduler.tla` models the scheduler protocol from `docs/SCHEDULER.md`. The model
has submitters, the scheduler and its SQLite ledger, and one worker per machine. It checks the
design's invariants 1, 2 and 4 to 8 over every order of steps in a small fleet.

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
| `FleetScheduler.cfg` | passes | Every safety invariant holds: `NoOvercommit`, `NoAssignToStale`, `AcceptedNeverLost`, `OneAcceptedAttempt`, `LeaseHasReservation`, `AtMostOnceNeverRepeats`. |
| `FleetSchedulerLive.cfg` | passes | Under fairness, every queued job is assigned (`QueuedEventuallyRuns`), including j3 while small jobs keep arriving. |
| `FleetSchedulerSplitReserve.cfg` | fails `NoOvercommit` | Checking free capacity and reserving in two transactions lets two placements share the same free units. |
| `FleetSchedulerStalePlace.cfg` | fails `NoAssignToStale` | Placement that ignores observation age sends work to a cut-off machine. |
| `FleetSchedulerMemQueue.cfg` | fails `AcceptedNeverLost` | A queue kept only in memory loses an acked job on restart. |
| `FleetSchedulerNoFence.cfg` | fails `OneAcceptedAttempt` | Without the fence check, a cut-off worker's old result is accepted while the retry is live. |
| `FleetSchedulerAmoRequeue.cfg` | fails `AtMostOnceNeverRepeats` | Queuing an expired AtMostOnce job again runs it a second time beside the cut-off copy. |
| `FleetSchedulerStarve.cfg` | fails `QueuedEventuallyRuns` | Without the age hold, small jobs keep one unit busy on each machine and j3 never fits. |

The fairness assumption: the scheduler keeps placing and ageing jobs, workers keep receiving,
starting, finishing and reporting that nothing of an attempt is left, a cut link comes back, a connected worker keeps reporting
observations, and someone answers NeedsConfirmation. All of it is weak fairness. Submitters,
cut-offs, crashes and record collection get none. Cut-offs and crashes are bounded, so the
liveness property says "once failures stop".

## Timing assumptions the model relies on

The model has no clock. It assumes the following, and the Rust must make them true:

- A connected worker heartbeats and observes faster than the lease limit and the stale limit.
- The stale limit is shorter than the lease limit, so a retry never goes back to the cut-off
  machine during the same cut-off.
- A worker's copy of a lease runs out no later than the scheduler's, so a cut-off worker never
  starts an attempt the scheduler has already expired.

## What it does not cover

It checks the design, not the Rust: `crates/fleet-sched` does not exist yet. When it lands,
add a coverage table here (files, functions, the synced commit), mirror every change to
`Scheduler::apply`, `place`, lease expiry, Resolve or restart reload in the model by hand, and
rerun it. Property tests on `place` and `apply` must cover what the model leaves out:
compatibility and permission (invariant 3), health, foreign load, disk floors, VM host budgets,
the completion-time estimate, Cancel, priorities other than age, explain replay (invariant 10),
and source state and artifacts (invariant 9). The model treats Leased and Running as one state,
and safety configs leave ageing off, because a hold only ever removes placements.
