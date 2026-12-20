---- MODULE FleetScheduler ----
\* The protocol of Fleet's workload scheduler (docs/SCHEDULER.md): submitters, the scheduler
\* (`fleet serve`) with its SQLite ledger, and one worker (`fleet worker`) per machine.
\*
\* crates/fleet-sched implements it. Its `Scheduler::apply` and `place` must match the steps
\* below, and SKILL.md names the covered files and what the model leaves out.
\*
\* The fleet is fixed and small: two machines with 3 core units each, 1 of them protected, so 2
\* are free for jobs. Three jobs, each named by its idempotency key: j1 (1 unit, Idempotent),
\* j2 (1 unit, AtMostOnce) and j3 (2 units, Idempotent, so it needs a whole machine). Two
\* submitters: s1 submits j1 and j2, s2 submits j2 and j3, so j2 is one key sent by both.
\*
\* Time is not a clock here. Three timing assumptions replace it:
\*   - A worker that can reach the scheduler heartbeats and reports observations faster than
\*     the lease limit and the stale limit. So a lease expires, and an observation goes stale,
\*     only while the machine is cut off.
\*   - The stale limit is shorter than the lease limit. So a lease on a cut-off machine expires
\*     only after that machine went stale, and the retry cannot go back to the same cut-off
\*     machine (Expire requires a stale observation).
\*   - The worker's copy of a lease runs out no later than the scheduler's copy. So when the
\*     scheduler expires a lease, a cut-off worker that had not started the attempt has already
\*     dropped it and never starts it (Expire removes that attempt in the same step).
\*
\* Each scheduler step is one `apply` call in one SQLite write transaction, and the reply goes
\* out after the commit. So each step is atomic, and a restart loses nothing that `apply` wrote.
\* A restart keeps jobs, fences, reservations, holds and the queue order. It loses the last
\* observation of every machine, which lives in memory, so every machine starts out stale.
\*
\* The design's Leased and Running are one state here ("leased"): every rule treats them the
\* same, and Event::Started is just the first heartbeat.
\*
\* Not modelled (property tests on `place` and `apply` cover them): compatibility and
\* permission (invariant 3), the health check, foreign load, disk floors, VM host budgets,
\* the completion-time estimate, Cancel, priorities other than age, artifacts and source state.
\* Placement may pick any queued job that fits. That over-approximates the real queue order, so
\* the age hold is the only ordering rule that liveness relies on.
\*
\* Bug plants a defect. "none" is the design.
\*   "split-reserve"  a placement reads free capacity in one transaction and reserves in a
\*                    later one, so two placements can both use the same free capacity
\*   "stale-place"    placement ignores how old the machine's observation is
\*   "mem-queue"      queued jobs live only in memory, so a restart drops them
\*   "no-fence"       a result is accepted for a job that is still live, whatever its fence
\*   "amo-requeue"    an expired AtMostOnce job is queued again instead of NeedsConfirmation
\*   "no-hold"        a job that has aged past the limit does not hold its machine, so small
\*                    jobs keep jumping ahead of a large one
\*   "stop-is-result" the worker's report that it stopped an Idempotent attempt for a lost
\*                    lease is taken as the job's result
\*   "quarantine-place" placement ignores open quarantines and assigns new work to a quarantined
\*                      machine
\*   "quarantine-auto-release" a worker observation closes a quarantine and drops its reservation
\*                             without an operator event

EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Bug,          \* see above
    MaxCuts,      \* how many times a worker can be cut off from the scheduler
    MaxCrashes,   \* how many times the scheduler can crash and restart
    MaxQuarantines, \* how many times attempt cleanup can fail and open a quarantine
    Recycle,      \* jobs whose finished record is collected, so the key can be submitted again
    Ageing        \* jobs age and hold a machine. A hold only ever stops a placement, so the
                  \* safety configs leave it off: every safety violation with holds is also
                  \* reachable without them.

ASSUME Bug \in {"none", "split-reserve", "stale-place", "mem-queue", "no-fence", "amo-requeue",
                "no-hold", "stop-is-result", "quarantine-place", "quarantine-auto-release"}
ASSUME MaxCuts \in Nat /\ MaxCrashes \in Nat /\ MaxQuarantines \in Nat /\ Ageing \in BOOLEAN

Machines == {"m1", "m2"}
Jobs == {"j1", "j2", "j3"}
Submitters == {"s1", "s2"}
Keys == [s1 |-> {"j1", "j2"}, s2 |-> {"j2", "j3"}]
Demand == [j1 |-> 1, j2 |-> 1, j3 |-> 2]
Retry == [j1 |-> "Idempotent", j2 |-> "AtMostOnce", j3 |-> "Idempotent"]
Capacity == [m1 |-> 3, m2 |-> 3]
Protected == [m1 |-> 1, m2 |-> 1]
Usable(m) == Capacity[m] - Protected[m]

ASSUME Recycle \subseteq Jobs
ASSUME \A j \in Jobs : \E m \in Machines : Demand[j] <= Usable(m)

\* Each expiry needs a cut, and a job expires at most once per cut (the cut-off machine is stale
\* until it reconnects, so it gets no retry), so a job has at most MaxCuts + 1 attempts. The
\* fence bound never stops a placement: the deadlock check would catch a job stuck on it.
MaxFence == MaxCuts + 1
Fences == 1..MaxFence
NoMachine == "none"

JobStates == {"absent", "queued", "leased", "needsconf", "done"}
Job == [st : JobStates, m : Machines \cup {NoMachine}, f : 0..MaxFence]
Res == [j : Jobs, f : Fences, m : Machines]
\* A worker's attempt: "leased" (received, not started), "running", "stopped" (the worker
\* stopped it because its own copy of the lease ran out, and has not reported that yet),
\* "draining" (the result is reported or the worker was told to stop, and children may still
\* run). It ends when the worker's observation no longer lists the attempt (the Release step).
\* A process that exits while its worker is cut off counts as running until it reports.
Phases == {"leased", "running", "stopped", "draining"}
Attempt == [j : Jobs, f : Fences, m : Machines, ph : Phases]

VARIABLES
    jobs,     \* the ledger: one record per idempotency key
    order,    \* queued jobs in the order they started waiting
    hold,     \* the machine an aged job holds, or NoMachine
    res,      \* reservations, held from assignment until the Release step
    quarantines, \* open quarantines keyed by machine and attempt (subset of Res)
    att,      \* attempts the workers know about
    link,     \* "up" or "cut": can the worker on this machine reach the scheduler
    obs,      \* the scheduler's view of each machine's last observation: "fresh" or "stale"
    acked,    \* keys some submitter got an accepted reply for
    pending,  \* split-reserve only: placements that passed the capacity check, not reserved yet
    cuts, crashes, qCount,
    \* history, read only by the properties
    started,     \* <<job, fence>> of every AtMostOnce attempt that started its process
    staleResult, \* the scheduler accepted a result whose fence was not the job's current one
    staleAssign, \* the scheduler assigned a job to a machine with a stale observation
    quarantineAssign, \* the scheduler assigned a job to a machine with an open quarantine
    unauthClear, \* a quarantine was closed without the operator ClearQuarantine action
    leaseStops   \* <<job, fence>> of every attempt a worker stopped because its lease ran out

vars == <<jobs, order, hold, res, quarantines, att, link, obs, acked, pending, cuts, crashes,
          qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear, leaseStops>>

Range(s) == {s[i] : i \in DOMAIN s}

RECURSIVE SumDemand(_)
SumDemand(S) == IF S = {} THEN 0
                ELSE LET r == CHOOSE x \in S : TRUE IN Demand[r.j] + SumDemand(S \ {r})

Reserved(m) == SumDemand({r \in res : r.m = m})
IsQuarantined(m) == \E q \in quarantines : q.m = m

At(j, f, m, p) == [j |-> j, f |-> f, m |-> m, ph |-> p]
HasAttempt(j, f, m) == \E p \in Phases : At(j, f, m, p) \in att
Move(j, f, m, from, to) == att' = (att \ {At(j, f, m, from)}) \cup {At(j, f, m, to)}

\* The scheduler's lease (or the attempt awaiting confirmation) is this attempt.
Holds(j, m, f) ==
    /\ jobs[j].st \in {"leased", "needsconf"}
    /\ jobs[j].m = m
    /\ jobs[j].f = f

Without(s, j) == SelectSeq(s, LAMBDA x : x # j)

TypeOK ==
    /\ jobs \in [Jobs -> Job]
    /\ order \in Seq(Jobs)
    /\ Range(order) = {j \in Jobs : jobs[j].st = "queued"}
    /\ Len(order) = Cardinality(Range(order))
    /\ hold \in [Jobs -> Machines \cup {NoMachine}]
    /\ res \subseteq Res
    /\ quarantines \subseteq Res
    /\ att \subseteq Attempt
    /\ link \in [Machines -> {"up", "cut"}]
    /\ obs \in [Machines -> {"fresh", "stale"}]
    /\ acked \subseteq Jobs
    /\ pending \subseteq [j : Jobs, m : Machines]
    /\ cuts \in 0..MaxCuts /\ crashes \in 0..MaxCrashes /\ qCount \in 0..MaxQuarantines
    /\ started \subseteq Jobs \X Fences
    /\ staleResult \in BOOLEAN /\ staleAssign \in BOOLEAN
    /\ quarantineAssign \in BOOLEAN /\ unauthClear \in BOOLEAN
    /\ leaseStops \subseteq Jobs \X Fences

Init ==
    /\ jobs = [j \in Jobs |-> [st |-> "absent", m |-> NoMachine, f |-> 0]]
    /\ order = << >>
    /\ hold = [j \in Jobs |-> NoMachine]
    /\ res = {}
    /\ quarantines = {}
    /\ att = {}
    /\ link = [m \in Machines |-> "up"]
    /\ obs = [m \in Machines |-> "fresh"]
    /\ acked = {}
    /\ pending = {}
    /\ cuts = 0 /\ crashes = 0 /\ qCount = 0
    /\ started = {}
    /\ staleResult = FALSE /\ staleAssign = FALSE
    /\ quarantineAssign = FALSE /\ unauthClear = FALSE
    /\ leaseStops = {}

\* ---------------------------------------------------------------------------------------------
\* Submitters

\* Event::Submit. A key the ledger already has returns the existing job, so a second send of j2,
\* from either submitter, changes nothing. A reply lost after the commit is left out: it only
\* means a key is acked later, which can break no property that an early ack keeps.
Submit(s, k) ==
    /\ k \in Keys[s]
    /\ IF jobs[k].st = "absent"
       THEN /\ jobs' = [jobs EXCEPT ![k] = [st |-> "queued", m |-> NoMachine, f |-> jobs[k].f]]
            /\ order' = Append(order, k)
       ELSE UNCHANGED <<jobs, order, leaseStops>>
    /\ acked' = acked \cup {k}
    /\ UNCHANGED <<hold, res, quarantines, att, link, obs, pending, cuts, crashes, qCount, started,
                   staleResult, staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* ---------------------------------------------------------------------------------------------
\* Scheduler: placement (Event::Tick, and the placement a submission triggers)

\* Admission rules 3 (NotQuarantined), 4 (Fresh) and 6 (Fits), and the age hold from Queue order.
Fits(j, m) == Reserved(m) + Demand[j] <= Usable(m)
HoldAllows(j, m) == Bug = "no-hold" \/ \A k \in Jobs \ {j} : hold[k] # m
Admits(j, m) ==
    /\ jobs[j].st = "queued"
    /\ jobs[j].f < MaxFence
    /\ Bug = "quarantine-place" \/ ~IsQuarantined(m)
    /\ Bug = "stale-place" \/ obs[m] = "fresh"
    /\ Fits(j, m)
    /\ HoldAllows(j, m)

\* Assignment reserves the demand in the same step, with the next fence.
Assign(j, m) ==
    LET f == jobs[j].f + 1 IN
    /\ jobs' = [jobs EXCEPT ![j] = [st |-> "leased", m |-> m, f |-> f]]
    /\ res' = res \cup {[j |-> j, f |-> f, m |-> m]}
    /\ hold' = [hold EXCEPT ![j] = NoMachine]
    /\ order' = Without(order, j)
    /\ staleAssign' = (staleAssign \/ obs[m] = "stale")
    /\ quarantineAssign' = (quarantineAssign \/ IsQuarantined(m))

Place(j, m) ==
    /\ Bug # "split-reserve"
    /\ Admits(j, m)
    /\ Assign(j, m)
    /\ UNCHANGED <<quarantines, att, link, obs, acked, pending, cuts, crashes, qCount, started,
                   staleResult, unauthClear, leaseStops>>

\* split-reserve: one transaction checks, a later one reserves without checking again.
CheckFree(j, m) ==
    /\ Bug = "split-reserve"
    /\ Admits(j, m)
    /\ ~\E p \in pending : p.j = j
    /\ pending' = pending \cup {[j |-> j, m |-> m]}
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, att, link, obs, acked, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear,
                   leaseStops>>

Reserve(j, m) ==
    /\ [j |-> j, m |-> m] \in pending
    /\ jobs[j].st = "queued"
    /\ pending' = pending \ {[j |-> j, m |-> m]}
    /\ Assign(j, m)
    /\ UNCHANGED <<quarantines, att, link, obs, acked, cuts, crashes, qCount, started,
                   staleResult, unauthClear, leaseStops>>

\* A job waits past the age limit. Every job ages at the same rate, so the oldest waiting job
\* that holds no machine passes the limit first. It then holds a machine it fits on when empty,
\* that is not quarantined, and that no other aged job holds.
Age(j, m) ==
    /\ Ageing
    /\ jobs[j].st = "queued"
    /\ hold[j] = NoMachine
    /\ \A i \in 1..Len(order) : order[i] = j => \A k \in 1..(i - 1) : hold[order[k]] # NoMachine
    /\ ~IsQuarantined(m)
    /\ Demand[j] <= Usable(m)
    /\ \A k \in Jobs : hold[k] # m
    /\ hold' = [hold EXCEPT ![j] = m]
    /\ UNCHANGED <<jobs, order, res, quarantines, att, link, obs, acked, pending, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear,
                   leaseStops>>

\* ---------------------------------------------------------------------------------------------
\* Worker

\* The worker asks for work and gets the lease the scheduler assigned to its machine.
Receive(j, f, m) ==
    /\ link[m] = "up"
    /\ jobs[j].st = "leased" /\ jobs[j].m = m /\ jobs[j].f = f
    /\ ~HasAttempt(j, f, m)
    /\ att' = att \cup {At(j, f, m, "leased")}
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, link, obs, acked, pending, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear,
                   leaseStops>>

\* The worker starts the job's process. This is local: it needs no link, only a local lease
\* that has not run out.
Start(j, f, m) ==
    /\ At(j, f, m, "leased") \in att
    /\ Move(j, f, m, "leased", "running")
    /\ started' = IF Retry[j] = "AtMostOnce" THEN started \cup {<<j, f>>} ELSE started
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, link, obs, acked, pending, cuts, crashes,
                   qCount, staleResult, staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* A heartbeat with an old fence is refused. The worker stops an Idempotent attempt. An
\* AtMostOnce attempt keeps running and reports what happened.
Refused(j, f, m) ==
    /\ link[m] = "up"
    /\ At(j, f, m, "running") \in att
    /\ ~Holds(j, m, f)
    /\ Retry[j] = "Idempotent"
    /\ Move(j, f, m, "running", "draining")
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, link, obs, acked, pending, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear,
                   leaseStops>>

\* The worker's own copy of the lease runs out while it cannot reach the scheduler. It stops an
\* Idempotent attempt. An AtMostOnce attempt runs on, so it never takes this step.
LeaseRunsOut(j, f, m) ==
    /\ link[m] = "cut"
    /\ Retry[j] = "Idempotent"
    /\ At(j, f, m, "running") \in att
    /\ Move(j, f, m, "running", "stopped")
    /\ leaseStops' = leaseStops \cup {<<j, f>>}
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, link, obs, acked, pending, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear>>

\* Back in touch, the worker reports ExitStatus::LeaseLost. If the scheduler still holds the
\* attempt (its own lease had not run out yet, or a restart gave it one more period), the job is
\* queued again: the stop is not the job's result.
ReportLeaseLost(j, f, m) ==
    /\ link[m] = "up"
    /\ At(j, f, m, "stopped") \in att
    /\ Move(j, f, m, "stopped", "draining")
    /\ IF Holds(j, m, f)
       THEN IF Bug = "stop-is-result"
            THEN /\ jobs' = [jobs EXCEPT ![j].st = "done"]
                 /\ order' = order
            ELSE /\ jobs' = [jobs EXCEPT ![j].st = "queued", ![j].m = NoMachine]
                 /\ order' = Append(order, j)
       ELSE UNCHANGED <<jobs, order>>
    /\ UNCHANGED <<hold, res, quarantines, link, obs, acked, pending, cuts, crashes, qCount,
                   started, staleResult, staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* The job's main process exits and the worker reports Event::Finished with clean cleanup.
\* The scheduler accepts the result only from the attempt it holds: same machine, same fence.
\* Children may still run, so the reservation stays until the Release step.
Finish(j, f, m) ==
    LET accept == IF Bug = "no-fence" THEN jobs[j].st \in {"leased", "needsconf"}
                  ELSE Holds(j, m, f)
    IN
    /\ link[m] = "up"
    /\ At(j, f, m, "running") \in att
    /\ Move(j, f, m, "running", "draining")
    /\ IF accept
       THEN /\ jobs' = [jobs EXCEPT ![j].st = "done"]
            /\ staleResult' = (staleResult \/ f # jobs[j].f)
       ELSE UNCHANGED <<jobs, staleResult, leaseStops>>
    /\ UNCHANGED <<order, hold, res, quarantines, link, obs, acked, pending, cuts, crashes,
                   qCount, started, staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* Event::Finished with CleanupOutcome::Failed. Same fence rule for the job result, and a
\* quarantine opens on machine m for this attempt while its reservation stays charged.
FinishCleanupFailed(j, f, m) ==
    LET accept == IF Bug = "no-fence" THEN jobs[j].st \in {"leased", "needsconf"}
                  ELSE Holds(j, m, f)
        entry == [j |-> j, f |-> f, m |-> m]
    IN
    /\ link[m] = "up"
    /\ At(j, f, m, "running") \in att
    /\ qCount < MaxQuarantines
    /\ entry \notin quarantines
    /\ Move(j, f, m, "running", "draining")
    /\ IF accept
       THEN /\ jobs' = [jobs EXCEPT ![j].st = "done"]
            /\ staleResult' = (staleResult \/ f # jobs[j].f)
       ELSE UNCHANGED <<jobs, staleResult>>
    /\ quarantines' = quarantines \cup {entry}
    /\ qCount' = qCount + 1
    /\ UNCHANGED <<order, hold, res, link, obs, acked, pending, cuts, crashes, started,
                   staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* The worker's next observation no longer lists the attempt: nothing of it is left, so its
\* reservation goes — unless an open quarantine holds that reservation charged.
Release(j, f, m) ==
    LET entry == [j |-> j, f |-> f, m |-> m] IN
    /\ link[m] = "up"
    /\ At(j, f, m, "draining") \in att
    /\ att' = att \ {At(j, f, m, "draining")}
    /\ IF entry \in quarantines
       THEN IF Bug = "quarantine-auto-release"
            THEN /\ quarantines' = quarantines \ {entry}
                 /\ res' = res \ {entry}
                 /\ unauthClear' = TRUE
            ELSE UNCHANGED <<quarantines, res, unauthClear>>
       ELSE /\ res' = res \ {entry}
            /\ UNCHANGED <<quarantines, unauthClear>>
    /\ UNCHANGED <<jobs, order, hold, link, obs, acked, pending, cuts, crashes, qCount, started,
                   staleResult, staleAssign, quarantineAssign, leaseStops>>

\* A worker back from a cut reports the attempts it has. A reservation for an attempt the
\* worker does not have, and that the scheduler no longer holds, goes — unless quarantined.
Reconcile(j, f, m) ==
    LET entry == [j |-> j, f |-> f, m |-> m] IN
    /\ link[m] = "up"
    /\ entry \in res
    /\ entry \notin quarantines
    /\ ~HasAttempt(j, f, m)
    /\ ~Holds(j, m, f)
    /\ res' = res \ {entry}
    /\ UNCHANGED <<jobs, order, hold, quarantines, att, link, obs, acked, pending, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear,
                   leaseStops>>

\* Event::ClearQuarantine, from an operator. Closes the open quarantine and releases the
\* attempt's reservation once nothing of the attempt is live.
ClearQuarantine(j, f, m) ==
    LET entry == [j |-> j, f |-> f, m |-> m] IN
    /\ entry \in quarantines
    /\ quarantines' = quarantines \ {entry}
    /\ res' = IF ~HasAttempt(j, f, m) THEN res \ {entry} ELSE res
    /\ UNCHANGED <<jobs, order, hold, att, link, obs, acked, pending, cuts, crashes, qCount,
                   started, staleResult, staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* The worker reports a fresh observation.
Observe(m) ==
    /\ link[m] = "up"
    /\ obs[m] = "stale"
    /\ obs' = [obs EXCEPT ![m] = "fresh"]
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, att, link, acked, pending, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear,
                   leaseStops>>

\* ---------------------------------------------------------------------------------------------
\* Scheduler: failures

\* The lease expires: the worker missed heartbeats past the lease limit. An Idempotent job is
\* queued again (the next placement takes a higher fence). An AtMostOnce job waits for
\* Resolve. The old reservation stays until its worker releases it or reconciles.
Expire(j) ==
    LET m == jobs[j].m
        f == jobs[j].f
    IN
    /\ jobs[j].st = "leased"
    /\ link[m] = "cut"
    /\ obs[m] = "stale"
    /\ att' = att \ {At(j, f, m, "leased")}
    /\ IF Retry[j] = "AtMostOnce" /\ Bug # "amo-requeue"
       THEN /\ jobs' = [jobs EXCEPT ![j].st = "needsconf"]
            /\ order' = order
       ELSE /\ jobs' = [jobs EXCEPT ![j].st = "queued", ![j].m = NoMachine]
            /\ order' = Append(order, j)
    /\ UNCHANGED <<hold, res, quarantines, link, obs, acked, pending, cuts, crashes, qCount,
                   started, staleResult, staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* Event::Resolve, from the worker or a person, who report truthfully whether the attempt ran.
Resolve(j) ==
    /\ jobs[j].st = "needsconf"
    /\ IF <<j, jobs[j].f>> \in started
       THEN /\ jobs' = [jobs EXCEPT ![j].st = "done"]
            /\ order' = order
       ELSE /\ jobs' = [jobs EXCEPT ![j].st = "queued", ![j].m = NoMachine]
            /\ order' = Append(order, j)
    /\ UNCHANGED <<hold, res, quarantines, att, link, obs, acked, pending, cuts, crashes, qCount,
                   started, staleResult, staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* The scheduler crashes and starts again from SQLite. Open quarantines live in the event log
\* and survive the restart unchanged.
Restart ==
    /\ crashes < MaxCrashes
    /\ crashes' = crashes + 1
    /\ obs' = [m \in Machines |-> "stale"]
    /\ pending' = {}
    /\ IF Bug = "mem-queue"
       THEN /\ jobs' = [j \in Jobs |-> IF jobs[j].st = "queued"
                                       THEN [jobs[j] EXCEPT !.st = "absent"] ELSE jobs[j]]
            /\ order' = << >>
            /\ hold' = [j \in Jobs |-> NoMachine]
       ELSE UNCHANGED <<jobs, order, hold, leaseStops>>
    /\ UNCHANGED <<res, quarantines, att, link, acked, cuts, qCount, started, staleResult,
                   staleAssign, quarantineAssign, unauthClear, leaseStops>>

\* ---------------------------------------------------------------------------------------------
\* Environment

Cut(m) ==
    /\ link[m] = "up"
    /\ cuts < MaxCuts
    /\ cuts' = cuts + 1
    /\ link' = [link EXCEPT ![m] = "cut"]
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, att, obs, acked, pending, crashes, qCount,
                   started, staleResult, staleAssign, quarantineAssign, unauthClear, leaseStops>>

Reconnect(m) ==
    /\ link[m] = "cut"
    /\ link' = [link EXCEPT ![m] = "up"]
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, att, obs, acked, pending, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear,
                   leaseStops>>

\* A cut-off machine's observation passes the stale limit.
GoStale(m) ==
    /\ link[m] = "cut"
    /\ obs[m] = "fresh"
    /\ obs' = [obs EXCEPT ![m] = "stale"]
    /\ UNCHANGED <<jobs, order, hold, res, quarantines, att, link, acked, pending, cuts, crashes,
                   qCount, started, staleResult, staleAssign, quarantineAssign, unauthClear,
                   leaseStops>>

\* A finished job's record is collected and its key may be submitted again as new work. Only
\* once no attempt and no reservation of it is left, so its fence can start again at 1.
Collect(j) ==
    /\ j \in Recycle
    /\ jobs[j].st = "done"
    /\ ~\E a \in att : a.j = j
    /\ ~\E r \in res : r.j = j
    /\ ~\E q \in quarantines : q.j = j
    /\ jobs' = [jobs EXCEPT ![j] = [st |-> "absent", m |-> NoMachine, f |-> 0]]
    /\ acked' = acked \ {j}
    /\ started' = {p \in started : p[1] # j}
    /\ leaseStops' = {p \in leaseStops : p[1] # j}
    /\ UNCHANGED <<order, hold, res, quarantines, att, link, obs, pending, cuts, crashes, qCount,
                   staleResult, staleAssign, quarantineAssign, unauthClear>>

\* Every job finished and every process exited: the run is over, not stuck.
Done ==
    /\ \A j \in Jobs : jobs[j].st = "done"
    /\ att = {} /\ res = {} /\ quarantines = {}
    /\ UNCHANGED vars

\* ---------------------------------------------------------------------------------------------

Next ==
    \/ \E s \in Submitters, k \in Jobs : Submit(s, k)
    \/ \E j \in Jobs, m \in Machines :
          Place(j, m) \/ CheckFree(j, m) \/ Reserve(j, m) \/ Age(j, m)
    \/ \E j \in Jobs, f \in Fences, m \in Machines :
          \/ Receive(j, f, m) \/ Start(j, f, m) \/ Refused(j, f, m)
          \/ Finish(j, f, m) \/ FinishCleanupFailed(j, f, m)
          \/ Release(j, f, m) \/ Reconcile(j, f, m) \/ ClearQuarantine(j, f, m)
          \/ LeaseRunsOut(j, f, m) \/ ReportLeaseLost(j, f, m)
    \/ \E j \in Jobs : Expire(j) \/ Resolve(j) \/ Collect(j)
    \/ \E m \in Machines : Observe(m) \/ Cut(m) \/ Reconnect(m) \/ GoStale(m)
    \/ Restart
    \/ Done

Spec == Init /\ [][Next]_vars

\* Fairness: the scheduler keeps placing and ageing, workers keep working, a cut link comes
\* back, a connected worker keeps reporting, someone answers NeedsConfirmation, and an operator
\* clears open quarantines. Each is weak: an action that stays possible happens. Submitters,
\* cuts, crashes, cleanup failures and collection get no fairness, so they may act or not.
FairSpec ==
    /\ Spec
    /\ \A j \in Jobs :
          /\ WF_vars(\E m \in Machines : Place(j, m))
          /\ WF_vars(\E m \in Machines : Age(j, m))
          /\ WF_vars(Resolve(j))
    /\ \A j \in Jobs, f \in Fences, m \in Machines :
          /\ WF_vars(Receive(j, f, m)) /\ WF_vars(Start(j, f, m))
          /\ WF_vars(Refused(j, f, m)) /\ WF_vars(Finish(j, f, m))
          /\ WF_vars(Release(j, f, m)) /\ WF_vars(Reconcile(j, f, m))
          /\ WF_vars(ClearQuarantine(j, f, m))
          /\ WF_vars(ReportLeaseLost(j, f, m))
    /\ \A m \in Machines : WF_vars(Reconnect(m)) /\ WF_vars(Observe(m))

\* ---------------------------------------------------------------------------------------------
\* Safety (numbers from the invariant table in docs/SCHEDULER.md)

\* 1 and 4: reservations on a machine never exceed its capacity minus its protected share, even
\* when two placements run at the same time.
NoOvercommit == \A m \in Machines : Reserved(m) <= Usable(m)

\* 2: no job is assigned to a machine whose last observation is stale.
NoAssignToStale == ~staleAssign

\* 5: a job a submitter was told was accepted stays in the ledger, across restarts, until its
\* record is collected.
AcceptedNeverLost == \A k \in acked : jobs[k].st # "absent"

\* 6: the scheduler accepts a result only from the current fence. A job is done after its first
\* accepted result, so this also means at most one accepted result per job.
OneAcceptedAttempt == ~staleResult

\* 6: a lease the scheduler holds always has its reservation.
LeaseHasReservation ==
    \A j \in Jobs : jobs[j].st \in {"leased", "needsconf"} =>
        [j |-> j, f |-> jobs[j].f, m |-> jobs[j].m] \in res

\* 7: an AtMostOnce job starts its process at most once, whatever fails.
AtMostOnceNeverRepeats ==
    \A j \in Jobs : Retry[j] = "AtMostOnce" => Cardinality({p \in started : p[1] = j}) <= 1

\* Failure table: a worker's stop for a lost lease is never the job's result. The job runs again.
LeaseStopIsNoResult == \A j \in Jobs : jobs[j].st = "done" => <<j, jobs[j].f>> \notin leaseStops

\* Quarantine (B4/B5): a quarantined machine receives no new placement, its attempt's
\* reservation stays charged while quarantined, and only an operator event clears it.
NoAssignToQuarantined == ~quarantineAssign
QuarantineHoldsReservation == \A q \in quarantines : q \in res
QuarantineOnlyOperatorClears == ~unauthClear

\* ---------------------------------------------------------------------------------------------
\* Liveness

\* 8: a queued job is assigned, once cuts and crashes stop (both are bounded here). Written with
\* [] and <> rather than ~> under \A: everystate splits a quantified ~> into parts and then
\* reports a violation with no property name, which verify-models.sh needs.
QueuedEventuallyRuns == [](\A j \in Jobs : jobs[j].st = "queued" => <>(jobs[j].st = "leased"))

====
