---- MODULE FleetQuarantine ----
\* Quarantine, trust classes and manual placement in Fleet's workload scheduler
\* (docs/SCHEDULER.md, "When a reservation ends" and "Admission").
\*
\* FleetScheduler.tla models leases, fences and cut-off machines, and treats an assigned and a
\* running job as one state. What a failed cleanup must hold depends on that difference, so this
\* model keeps the two apart and leaves the rest of the protocol to that one.
\*
\* Three machines with 2 units each: m1 (trusted), m2 (disposable) and m3 (trusted, manual
\* placement). Two jobs of 1 unit: j1 needs a trusted machine and j2 a disposable one. A given-up
\* attempt and its retry can be on one machine at once, and nothing may ever run on m3.
\*
\* Each step is one event the scheduler hears, or one thing a worker does before it reports. An
\* attempt may leave something behind when it ends (`left`), such as a process, a file or a booted
\* simulator. The worker looks for it, and reports a failed cleanup when it finds it. Leases have no
\* clock: an assigned or a running job may be given up at any time, which covers a lost machine, a
\* slow preparation and a slow upload. The worker of a given-up attempt still ends and reports it.
\* An observation may leave out any attempt that has started, also one that still runs. A worker
\* keeps to the protocol: it never reports that a command ran when its start was not accepted.
\*
\* `must`, `reported` and `last` are history, written from the event alone. `must` is the set of
\* failed cleanups that no operator has cleared. `reported` is the set of started attempts that an
\* observation left out, so the worker says that nothing of them is left. `last` is the event when it
\* assigned or started an attempt or reported a failed cleanup. No planted bug touches any of them.
\* The properties compare what the scheduler holds with them, and with the configuration in force,
\* which only the operator changes.
\*
\* Bug plants a defect in the scheduler or, for "blind-stop", in the worker. "none" is the design.
\*   "needs-reservation" a failed cleanup opens a quarantine only while the attempt still has a
\*                       reservation, so a cancel or an expiry before it hides it
\*   "no-charge"         a quarantine opens, and does not charge an attempt whose reservation ended
\*   "report-clears"     an observation without the attempt closes its quarantine
\*   "replay-moves"      a restart works out again where each attempt ran, under the configuration of
\*                       that day, so a quarantine follows the job to another machine
\*   "forget-clears"     removing a machine for good drops its quarantines
\*   "place-quarantined" placement ignores open quarantines
\*   "ignore-trust"      placement ignores trust classes
\*   "choose-manual"     placement chooses a machine set to manual
\*   "keeps-forbidden"   a changed configuration leaves a job assigned to a machine that it now forbids
\*   "cancel-abandons"   a cancel leaves the reservation of an attempt that never started
\*   "observe-keeps"     an observation without a started attempt leaves its reservation
\*   "blind-stop"        the worker stops an attempt that the job has moved on from, does not look
\*                       for what is left of it, and reports a clean stop

EXTENDS Naturals, FiniteSets

CONSTANTS
    Bug,          \* see above
    MaxFence,     \* attempts per job
    MaxChanges    \* restarts under a changed configuration, and machines forgotten

ASSUME Bug \in {"none", "needs-reservation", "no-charge", "report-clears", "replay-moves",
                "forget-clears", "place-quarantined", "ignore-trust", "choose-manual",
                "keeps-forbidden", "cancel-abandons", "observe-keeps", "blind-stop"}

Machines == {"m1", "m2", "m3"}
Jobs == {"j1", "j2"}
JobTrust == [j1 |-> "trusted", j2 |-> "disposable"]
\* What the configuration says about a machine. A manual one is trusted too.
Modes == {"trusted", "disposable", "manual", "gone"}
Declared == [m1 |-> "trusted", m2 |-> "disposable", m3 |-> "manual"]
Units == 2
NoMachine == "none"

Fences == 1..MaxFence
Attempt == [j : Jobs, f : Fences, m : Machines]
\* The configurations a restart may bring: m1 as declared, without m1, and m1 in the other modes.
Fleets == {[Declared EXCEPT !["m1"] = mode] : mode \in Modes}

VARIABLES
    jobs,        \* each job's state, machine and newest fence
    pending,     \* reservations of attempts that have not started
    live,        \* reservations of attempts that have started
    quarantines, \* open quarantines
    fleet,       \* each machine's mode in the configuration
    working,     \* attempts a worker has and has not reported yet
    left,        \* attempts that left something on their machine
    changes,
    must, reported, last   \* history, see above

vars == <<jobs, pending, live, quarantines, fleet, working, left, changes, must, reported, last>>

At(j) == [j |-> j, f |-> jobs[j].f, m |-> jobs[j].m]
Is(j, states) == jobs[j].st \in states
\* The job still counts on this attempt.
Counts(a) == Is(a.j, {"assigned", "running"}) /\ At(a.j) = a
Event(t, a) == last' = [t |-> t, a |-> a]
Other == [t |-> "other"]

TypeOK ==
    /\ jobs \in [Jobs -> [st : {"queued", "assigned", "running", "done", "cancelled"},
                          m : Machines \cup {NoMachine}, f : 0..MaxFence]]
    /\ pending \subseteq Attempt /\ live \subseteq Attempt /\ pending \cap live = {}
    /\ quarantines \subseteq Attempt /\ working \subseteq Attempt /\ left \subseteq Attempt
    /\ fleet \in [Machines -> Modes] /\ changes \in 0..MaxChanges
    /\ must \subseteq Attempt /\ reported \subseteq Attempt

Init ==
    /\ jobs = [j \in Jobs |-> [st |-> "queued", m |-> NoMachine, f |-> 0]]
    /\ pending = {} /\ live = {} /\ quarantines = {}
    /\ fleet = Declared
    /\ working = {} /\ left = {}
    /\ changes = 0
    /\ must = {} /\ reported = {} /\ last = Other

\* ---------------------------------------------------------------------------------------------
\* Placement (Event::Tick)

\* The configuration `config` lets job j run on machine m.
Permits(config, j, m) == config[m] = JobTrust[j]

Admits(j, m) ==
    /\ \/ Permits(fleet, j, m)
       \/ Bug = "ignore-trust" /\ fleet[m] \in {"trusted", "disposable"}
       \/ Bug = "choose-manual" /\ fleet[m] = "manual" /\ JobTrust[j] = "trusted"
    /\ Bug = "place-quarantined" \/ ~\E q \in quarantines : q.m = m
    /\ Cardinality({r \in pending \cup live : r.m = m}) < Units

Assign(j, m) ==
    LET a == [j |-> j, f |-> jobs[j].f + 1, m |-> m] IN
    /\ Is(j, {"queued"}) /\ jobs[j].f < MaxFence
    /\ Admits(j, m)
    /\ jobs' = [jobs EXCEPT ![j] = [st |-> "assigned", m |-> m, f |-> a.f]]
    /\ pending' = pending \cup {a}
    /\ working' = working \cup {a}
    /\ Event("assign", a)
    /\ UNCHANGED <<live, quarantines, fleet, left, changes, must, reported>>

\* ---------------------------------------------------------------------------------------------
\* The worker

\* Event::Started. Only the job's current attempt may start.
Start(a) ==
    /\ a \in working /\ a \in pending /\ Counts(a) /\ Is(a.j, {"assigned"})
    /\ jobs' = [jobs EXCEPT ![a.j].st = "running"]
    /\ pending' = pending \ {a} /\ live' = live \cup {a}
    /\ Event("start", a)
    /\ UNCHANGED <<quarantines, fleet, working, left, changes, must, reported>>

\* Event::Finished. The worker is done with the attempt, whatever became of the job meanwhile, and
\* `leaves` says whether anything of it is left. A job whose attempt never started runs again.
Finish(a, leaves) ==
    LET failed == leaves /\ ~(Bug = "blind-stop" /\ a \in live /\ ~Counts(a))
        charged == a \in pending \cup live
        opens == failed /\ (Bug = "needs-reservation" => charged)
    IN
    /\ a \in working
    /\ working' = working \ {a}
    /\ left' = IF leaves THEN left \cup {a} ELSE left
    /\ jobs' = IF Counts(a)
               THEN [jobs EXCEPT ![a.j].st = IF Is(a.j, {"running"}) THEN "done" ELSE "queued"]
               ELSE jobs
    /\ quarantines' = IF opens THEN quarantines \cup {a} ELSE quarantines
    /\ pending' = IF opens THEN pending ELSE pending \ {a}
    /\ live' = IF opens /\ ~charged /\ Bug # "no-charge" THEN live \cup {a} ELSE live
    /\ must' = IF failed THEN must \cup {a} ELSE must
    /\ IF failed THEN Event("failed", a) ELSE last' = Other
    /\ UNCHANGED <<fleet, changes, reported>>

\* Event::Observe without this attempt. It ends a started attempt's reservation, unless a quarantine
\* holds it.
Omit(a) ==
    LET ends == (a \notin quarantines /\ Bug # "observe-keeps") \/ Bug = "report-clears" IN
    /\ a \in live /\ fleet[a.m] # "gone"
    /\ live' = IF ends THEN live \ {a} ELSE live
    /\ quarantines' = IF ends THEN quarantines \ {a} ELSE quarantines
    /\ reported' = reported \cup {a}
    /\ last' = Other
    /\ UNCHANGED <<jobs, pending, fleet, working, left, changes, must>>

\* ---------------------------------------------------------------------------------------------
\* The scheduler gives an attempt up

\* Event::Tick, when the start or the lease of the attempt ran out.
Expire(j) ==
    /\ Is(j, {"assigned", "running"})
    /\ pending' = pending \ {At(j)}
    /\ jobs' = [jobs EXCEPT ![j].st = "queued"]
    /\ last' = Other
    /\ UNCHANGED <<live, quarantines, fleet, working, left, changes, must, reported>>

\* Event::Cancel. A job that waits for its retry has no reservation of its own to end.
Cancel(j) ==
    /\ Is(j, {"queued", "assigned", "running"})
    /\ pending' = IF Is(j, {"assigned"}) /\ Bug # "cancel-abandons" THEN pending \ {At(j)} ELSE pending
    /\ jobs' = [jobs EXCEPT ![j].st = "cancelled"]
    /\ last' = Other
    /\ UNCHANGED <<live, quarantines, fleet, working, left, changes, must, reported>>

\* ---------------------------------------------------------------------------------------------
\* The operator

\* Event::ClearQuarantine, after the operator removed what was left.
Clear(q) ==
    /\ q \in quarantines
    /\ quarantines' = quarantines \ {q}
    /\ live' = live \ {q} /\ pending' = pending \ {q}
    /\ left' = left \ {q}
    /\ must' = must \ {q}
    /\ last' = Other
    /\ UNCHANGED <<jobs, fleet, working, changes, reported>>

\* The service restarts under the configuration `now`: Event::Configured, then Event::Restarted.
\* History replays under the configurations it happened under. An assignment that has not started
\* and that placement would not make under `now` is taken back, and its job waits again.
Restart(now) ==
    LET here(m) == now[m] # "gone"
        moved(q) == IF here(q.m) THEN q ELSE [q EXCEPT !.m = CHOOSE m \in Machines : here(m)]
        stays(r) == Permits(now, r.j, r.m) /\ ~\E q \in quarantines : q.m = r.m
        taken == {r \in pending : Counts(r) /\ ~stays(r) /\ Bug # "keeps-forbidden"}
    IN
    /\ changes < MaxChanges /\ changes' = changes + 1
    /\ fleet' = now
    /\ pending' = pending \ (taken \ quarantines)
    /\ jobs' = [j \in Jobs |-> IF Is(j, {"assigned"}) /\ At(j) \in taken
                               THEN [jobs[j] EXCEPT !.st = "queued"] ELSE jobs[j]]
    /\ quarantines' = IF Bug = "replay-moves" THEN {moved(q) : q \in quarantines} ELSE quarantines
    /\ last' = Other
    /\ UNCHANGED <<live, working, left, must, reported>>

\* Event::Forget. The machine leaves for good. Its quarantines stay, with their reservations.
Forget(m) ==
    LET stays(r) == r.m # m \/ (r \in quarantines /\ Bug # "forget-clears") IN
    /\ fleet[m] # "gone"
    /\ changes < MaxChanges /\ changes' = changes + 1
    /\ fleet' = [fleet EXCEPT ![m] = "gone"]
    /\ pending' = {r \in pending : stays(r)} /\ live' = {r \in live : stays(r)}
    /\ quarantines' = {q \in quarantines : stays(q)}
    /\ jobs' = [j \in Jobs |-> IF Is(j, {"assigned", "running"}) /\ jobs[j].m = m
                               THEN [jobs[j] EXCEPT !.st = "queued"] ELSE jobs[j]]
    /\ last' = Other
    /\ UNCHANGED <<working, left, must, reported>>

\* ---------------------------------------------------------------------------------------------

Next ==
    \/ \E j \in Jobs, m \in Machines : Assign(j, m)
    \/ \E a \in Attempt : Start(a) \/ Finish(a, TRUE) \/ Finish(a, FALSE) \/ Omit(a) \/ Clear(a)
    \/ \E j \in Jobs : Expire(j) \/ Cancel(j)
    \/ \E now \in Fleets : Restart(now)
    \/ \E m \in Machines : Forget(m)
    \/ UNCHANGED vars   \* the run may end anywhere

Spec == Init /\ [][Next]_vars

\* ---------------------------------------------------------------------------------------------
\* Safety

\* B4: the report of a failed cleanup opens the attempt's quarantine on its machine, whatever
\* became of the job and the reservation before it.
EveryFailureOpens == last.t = "failed" => last.a \in quarantines

\* B4: an open quarantine has its attempt's reservation, so the charge stays.
QuarantineHoldsCharge == quarantines \subseteq pending \cup live

\* B5: once open, only an operator's clear closes a quarantine or moves it.
OnlyOperatorCloses == last.t # "failed" => must \subseteq quarantines
NothingElseOpens == quarantines \subseteq must

\* B4: no job is assigned to a quarantined machine.
NoAssignToQuarantined == last.t = "assign" => ~\E q \in must : q.m = last.a.m

\* B1 and B2: a job is only ever assigned to a machine of its trust class, and never to a machine
\* set to manual.
TrustMatches ==
    last.t = "assign" => JobTrust[last.a.j] = IF fleet[last.a.m] = "manual" THEN "trusted" ELSE fleet[last.a.m]
ManualNeverChosen == last.t = "assign" => fleet[last.a.m] # "manual"

\* B1 and B2 when the configuration changes in between: an attempt starts only on a machine that
\* the configuration in force lets its job run on. One that runs goes on after a later change.
StartsWherePermitted == last.t = "start" => fleet[last.a.m] = JobTrust[last.a.j]

\* B6: the reservation of an attempt that has not started is the job's current attempt, or is held
\* by a quarantine. That of a started one ends with the first observation without the attempt,
\* unless its cleanup failed and no operator has cleared it. None is abandoned.
NothingAbandoned == \A r \in pending : Counts(r) \/ r \in quarantines
SettledIsReleased == live \cap reported \subseteq must

\* A job that is assigned has its reservation until it starts.
AssignedHasReservation == \A j \in Jobs : Is(j, {"assigned"}) => At(j) \in pending

\* What an attempt left is known: its worker has not reported it yet, or a quarantine holds the
\* machine until an operator has cleaned up.
NothingLeftUnseen == left \subseteq must

====
