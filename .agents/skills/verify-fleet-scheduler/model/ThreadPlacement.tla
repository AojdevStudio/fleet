---- MODULE ThreadPlacement ----
\* Bounded safety model for the Fleet thread broker (crates/fleet-sched/src/core/threads.rs and
\* crates/fleet-sched/src/service/threads.rs).
\*
\* Bounds:
\*   - Keys / holds: 2 distinct keys ({"a", "b"})
\*   - Host capacity: 1 shared slot (HostBound: at most 1 live hold)
\*   - Wall clock: 0..2 (may step forward or backward between any steps)
\*   - Policy hold lifetime (ttl): {1, 2} (may change between any steps)
\*   - Restarts: at most 1 restart
\*   - Pending lock-contended finish: 1 in-flight Finish that captures wallClock before lock
\*   - Total grants per trace: at most 3 (at most 2 under Bug = "none")
\*
\* What these bounds do not cover:
\*   - More than 2 concurrent keys, multi-slot hosts, or multiple providers
\*   - SQLite file corruption, disk full errors, or partial crash recovery mid-transaction
\*   - Whether a remote T3 child process is still running after its hold expires
EXTENDS Naturals, FiniteSets, Sequences
CONSTANT Bug

Keys == {"a", "b"}
ClockRange == 0..2
TtlRange == {1, 2}

VARIABLES
    storedState,
    grantedAt,
    deadline,
    wallClock,
    highWater,
    ttl,
    launches,
    ready,
    readyAtGrant,
    restarted,
    ended,
    fence,
    nextFence,
    grantFences,
    expiredByWrite,
    completedFence,
    completedAt,
    pendingKey,
    pendingClock,
    slotCharge

vars == <<
    storedState, grantedAt, deadline, wallClock, highWater, ttl,
    launches, ready, readyAtGrant, restarted, ended,
    fence, nextFence, grantFences, expiredByWrite,
    completedFence, completedAt, pendingKey, pendingClock, slotCharge
>>

Max(x, y) == IF x >= y THEN x ELSE y

EffNow == IF Bug = "recompute_clock" THEN wallClock ELSE Max(wallClock, highWater)

IsPastDeadline(k, now) ==
    IF Bug = "no_expiry" THEN FALSE
    ELSE IF Bug = "recompute_ttl" THEN storedState[k] = "held" /\ now >= grantedAt[k] + ttl
    ELSE storedState[k] = "held" /\ now >= deadline[k]

EffectiveHeld ==
    IF Bug = "recompute_clock" THEN
        {k \in Keys : storedState[k] = "held" /\ wallClock < deadline[k]}
    ELSE IF Bug = "recompute_ttl" THEN
        {k \in Keys : storedState[k] = "held" /\ EffNow < grantedAt[k] + ttl}
    ELSE
        {k \in Keys : storedState[k] = "held"}

Init ==
    /\ storedState = [k \in Keys |-> "waiting"]
    /\ grantedAt = [k \in Keys |-> 0]
    /\ deadline = [k \in Keys |-> 0]
    /\ wallClock = 0
    /\ highWater = 0
    /\ ttl = 1
    /\ launches = [k \in Keys |-> 0]
    /\ ready = TRUE
    /\ readyAtGrant = [k \in Keys |-> TRUE]
    /\ restarted = FALSE
    /\ ended = {}
    /\ fence = [k \in Keys |-> 0]
    /\ nextFence = 0
    /\ grantFences = <<>>
    /\ expiredByWrite = {}
    /\ completedFence = [k \in Keys |-> 0]
    /\ completedAt = [k \in Keys |-> 0]
    /\ pendingKey = "none"
    /\ pendingClock = 0
    /\ slotCharge = 0

\* One SQLite IMMEDIATE transaction granting a slot to key k.
\* Past-deadline holds are reclaimed and durably marked expired in the same write transaction
\* unless a planted expiry bug leaves them unpersisted or disabled.
Grant(k) ==
    /\ Len(grantFences) < 3
    /\ storedState[k] = "waiting"
       \/ (Bug = "redecide" /\ storedState[k] = "local")
       \/ (Bug = "revive" /\ storedState[k] = "expired")
    /\ ready \/ Bug = "stale"
    /\ LET now == EffNow
           reclaimed == {x \in Keys : x # k /\ IsPastDeadline(x, now)}
           liveRemaining == {x \in Keys : x # k /\ storedState[x] = "held"} \ reclaimed
           newFence ==
               IF Bug = "nofence" THEN 1
               ELSE IF Bug = "decreasing_fence" THEN (IF nextFence = 0 THEN 2 ELSE 1)
               ELSE nextFence + 1
           newNextFence ==
               IF Bug = "nofence" THEN 1
               ELSE IF Bug = "decreasing_fence" THEN nextFence + 2
               ELSE nextFence + 1
       IN
       /\ liveRemaining = {} \/ Bug = "split"
       /\ storedState' = [x \in Keys |->
            IF x = k THEN "held"
            ELSE IF x \in reclaimed /\ Bug \notin {"recompute_clock", "recompute_ttl"} THEN "expired"
            ELSE storedState[x]]
       /\ grantedAt' = [grantedAt EXCEPT ![k] = now]
       /\ deadline' = [deadline EXCEPT ![k] = now + ttl]
       /\ highWater' = IF Bug = "recompute_clock" THEN highWater ELSE now
       /\ launches' = [launches EXCEPT ![k] = @ + 1]
       /\ readyAtGrant' = [readyAtGrant EXCEPT ![k] = ready]
       /\ fence' = [fence EXCEPT ![k] = newFence]
       /\ nextFence' = newNextFence
       /\ grantFences' = Append(grantFences, newFence)
       /\ expiredByWrite' = expiredByWrite \cup reclaimed
       /\ slotCharge' = Cardinality(liveRemaining) + 1
       /\ UNCHANGED <<wallClock, ttl, ready, restarted, ended, completedFence, completedAt, pendingKey, pendingClock>>

\* A reserve with `local` whose choice is the caller's own machine, or no machine.
\* Commits a write, so it also durably expires any past-deadline holds and advances highWater.
KeepLocal(k) ==
    /\ storedState[k] = "waiting" \/ (Bug = "steal" /\ storedState[k] = "held")
    /\ LET now == EffNow
           reclaimed == {x \in Keys : x # k /\ IsPastDeadline(x, now)}
           liveRemaining == {x \in Keys : x # k /\ storedState[x] = "held"} \ reclaimed
       IN
       /\ storedState' = [x \in Keys |->
            IF x = k THEN "local"
            ELSE IF x \in reclaimed /\ Bug \notin {"recompute_clock", "recompute_ttl"} THEN "expired"
            ELSE storedState[x]]
       /\ highWater' = IF Bug = "recompute_clock" THEN highWater ELSE now
       /\ ended' = ended \cup {k}
       /\ expiredByWrite' = expiredByWrite \cup reclaimed
       /\ slotCharge' = Cardinality(liveRemaining)
       /\ UNCHANGED <<grantedAt, deadline, wallClock, ttl, launches, ready, readyAtGrant, restarted, fence, nextFence, grantFences, completedFence, completedAt, pendingKey, pendingClock>>

\* A repeated reserve on a key whose own hold reached its deadline durably marks it expired.
Expire(k) ==
    /\ IsPastDeadline(k, EffNow)
    /\ LET now == EffNow
           reclaimed == {x \in Keys : IsPastDeadline(x, now)}
           liveRemaining == {x \in Keys : storedState[x] = "held"} \ reclaimed
       IN
       /\ storedState' = [x \in Keys |->
            IF x \in reclaimed /\ Bug \notin {"recompute_clock", "recompute_ttl"} THEN "expired"
            ELSE storedState[x]]
       /\ highWater' = IF Bug = "recompute_clock" THEN highWater ELSE now
       /\ expiredByWrite' = expiredByWrite \cup reclaimed
       /\ slotCharge' = Cardinality(liveRemaining)
       /\ UNCHANGED <<grantedAt, deadline, wallClock, ttl, launches, ready, readyAtGrant, restarted, ended, fence, nextFence, grantFences, completedFence, completedAt, pendingKey, pendingClock>>

\* Captures wallClock BEFORE acquiring the SQLite IMMEDIATE lock, modelling lock contention.
StartFinish(k) ==
    /\ pendingKey = "none"
    /\ storedState[k] = "held"
    /\ pendingKey' = k
    /\ pendingClock' = wallClock
    /\ UNCHANGED <<storedState, grantedAt, deadline, wallClock, highWater, ttl, launches, ready, readyAtGrant, restarted, ended, fence, nextFence, grantFences, expiredByWrite, completedFence, completedAt, slotCharge>>

\* Completes a pending Finish after acquiring the lock. Under Bug = "prelock_clock", the handler
\* wrongly checks pendingClock (captured before the lock) instead of EffNow (read after the lock).
CompletePendingFinish(f) ==
    /\ pendingKey # "none"
    /\ LET k == pendingKey
           now == EffNow
           checkTime == IF Bug = "prelock_clock" THEN pendingClock ELSE now
           reclaimed == {x \in Keys : x # k /\ IsPastDeadline(x, now)}
           liveRemaining == {x \in Keys : x # k /\ storedState[x] = "held"} \ reclaimed
       IN
       /\ storedState[k] = "held"
       /\ f = fence[k]
       /\ ~IsPastDeadline(k, checkTime)
       /\ storedState' = [x \in Keys |->
            IF x = k THEN "finished"
            ELSE IF x \in reclaimed /\ Bug \notin {"recompute_clock", "recompute_ttl"} THEN "expired"
            ELSE storedState[x]]
       /\ highWater' = IF Bug = "recompute_clock" THEN highWater ELSE now
       /\ expiredByWrite' = expiredByWrite \cup reclaimed
       /\ completedFence' = [completedFence EXCEPT ![k] = f]
       /\ completedAt' = [completedAt EXCEPT ![k] = now]
       /\ pendingKey' = "none"
       /\ pendingClock' = 0
       /\ slotCharge' = Cardinality(liveRemaining)
       /\ UNCHANGED <<grantedAt, deadline, wallClock, ttl, launches, ready, readyAtGrant, restarted, ended, fence, nextFence, grantFences>>

DropPendingFinish ==
    /\ pendingKey # "none"
    /\ pendingKey' = "none"
    /\ pendingClock' = 0
    /\ UNCHANGED <<storedState, grantedAt, deadline, wallClock, highWater, ttl, launches, ready, readyAtGrant, restarted, ended, fence, nextFence, grantFences, expiredByWrite, completedFence, completedAt, slotCharge>>

\* Direct Finish carrying fence f. Expired holds and stale fences are refused unless Bug = "stale_report".
Finish(k, f) ==
    /\ LET now == EffNow
           reclaimed == {x \in Keys : x # k /\ IsPastDeadline(x, now)}
           liveRemaining == {x \in Keys : x # k /\ storedState[x] = "held"} \ reclaimed
       IN
       /\ (storedState[k] = "held" /\ ~IsPastDeadline(k, now) /\ f = fence[k])
          \/ (Bug = "stale_report" /\ ((storedState[k] = "expired" /\ f = fence[k]) \/ (storedState[k] = "held" /\ f # fence[k])))
       /\ storedState' = [x \in Keys |->
            IF x = k THEN "finished"
            ELSE IF x \in reclaimed /\ Bug \notin {"recompute_clock", "recompute_ttl"} THEN "expired"
            ELSE storedState[x]]
       /\ highWater' = IF Bug = "recompute_clock" THEN highWater ELSE now
       /\ expiredByWrite' = expiredByWrite \cup reclaimed
       /\ completedFence' = [completedFence EXCEPT ![k] = f]
       /\ completedAt' = [completedAt EXCEPT ![k] = now]
       /\ slotCharge' = Cardinality(liveRemaining)
       /\ UNCHANGED <<grantedAt, deadline, wallClock, ttl, launches, ready, readyAtGrant, restarted, ended, fence, nextFence, grantFences, pendingKey, pendingClock>>

\* Direct NotStarted carrying fence f. Expired holds and stale fences are refused unless Bug = "stale_report".
NotStarted(k, f) ==
    /\ LET now == EffNow
           reclaimed == {x \in Keys : x # k /\ IsPastDeadline(x, now)}
           liveRemaining == {x \in Keys : x # k /\ storedState[x] = "held"} \ reclaimed
       IN
       /\ (storedState[k] = "held" /\ ~IsPastDeadline(k, now) /\ f = fence[k])
          \/ (Bug = "stale_report" /\ ((storedState[k] = "expired" /\ f = fence[k]) \/ (storedState[k] = "held" /\ f # fence[k])))
       /\ storedState' = [x \in Keys |->
            IF x = k THEN "withdrawn"
            ELSE IF x \in reclaimed /\ Bug \notin {"recompute_clock", "recompute_ttl"} THEN "expired"
            ELSE storedState[x]]
       /\ highWater' = IF Bug = "recompute_clock" THEN highWater ELSE now
       /\ expiredByWrite' = expiredByWrite \cup reclaimed
       /\ completedFence' = [completedFence EXCEPT ![k] = f]
       /\ completedAt' = [completedAt EXCEPT ![k] = now]
       /\ slotCharge' = Cardinality(liveRemaining)
       /\ UNCHANGED <<grantedAt, deadline, wallClock, ttl, launches, ready, readyAtGrant, restarted, ended, fence, nextFence, grantFences, pendingKey, pendingClock>>

StepClock(t) ==
    /\ t # wallClock
    /\ wallClock' = t
    /\ UNCHANGED <<storedState, grantedAt, deadline, highWater, ttl, launches, ready, readyAtGrant, restarted, ended, fence, nextFence, grantFences, expiredByWrite, completedFence, completedAt, pendingKey, pendingClock, slotCharge>>

ChangeTtl(t) ==
    /\ t # ttl
    /\ ttl' = t
    /\ UNCHANGED <<storedState, grantedAt, deadline, wallClock, highWater, launches, ready, readyAtGrant, restarted, ended, fence, nextFence, grantFences, expiredByWrite, completedFence, completedAt, pendingKey, pendingClock, slotCharge>>

Restart ==
    /\ ~restarted
    /\ restarted' = TRUE
    /\ storedState' = IF Bug = "lost" THEN [k \in Keys |-> "waiting"] ELSE storedState
    /\ slotCharge' = IF Bug = "lost" THEN 0 ELSE slotCharge
    /\ pendingKey' = "none"
    /\ pendingClock' = 0
    /\ UNCHANGED <<grantedAt, deadline, wallClock, highWater, ttl, launches, ready, readyAtGrant, ended, fence, nextFence, grantFences, expiredByWrite, completedFence, completedAt>>

ChangeCapacity ==
    /\ ready' = ~ready
    /\ UNCHANGED <<storedState, grantedAt, deadline, wallClock, highWater, ttl, launches, readyAtGrant, restarted, ended, fence, nextFence, grantFences, expiredByWrite, completedFence, completedAt, pendingKey, pendingClock, slotCharge>>

Next ==
    \/ \E k \in Keys :
        \/ Grant(k)
        \/ KeepLocal(k)
        \/ Expire(k)
        \/ StartFinish(k)
        \/ (\E f \in 0..nextFence : Finish(k, f) \/ NotStarted(k, f))
    \/ (\E f \in 0..nextFence : CompletePendingFinish(f))
    \/ DropPendingFinish
    \/ (\E t \in ClockRange : StepClock(t))
    \/ (\E t \in TtlRange : ChangeTtl(t))
    \/ ChangeCapacity
    \/ Restart

Spec == Init /\ [][Next]_vars

\* --- Trace-derived safety invariants (none rely on a flag set by a planted bug) ---

HostBound == Cardinality(EffectiveHeld) <= 1

FreshOnly == \A k \in Keys : readyAtGrant[k]

OneGrant == \A k \in Keys : launches[k] <= 1

TerminalStays == \A k \in ended : storedState[k] = "local"

LocalNeverLaunched == \A k \in ended : launches[k] = 0

\* Once a write step has expired a hold, it is never live again under any clock, TTL, or restart.
ExpiredNeverRevived ==
    \A k \in expiredByWrite :
        /\ k \notin EffectiveHeld
        /\ storedState[k] \notin {"finished", "withdrawn"}

\* Every accepted Finish or NotStarted must target a non-expired hold with matching fence before deadline.
StaleReportRefused ==
    \A k \in Keys :
        storedState[k] \in {"finished", "withdrawn"} =>
            /\ k \notin expiredByWrite
            /\ completedFence[k] = fence[k]
            /\ completedAt[k] < deadline[k]

\* Every grant's fence is positive and strictly greater than every fence granted before it.
FenceMonotonic ==
    /\ \A i \in 1..Len(grantFences) : grantFences[i] > 0
    /\ \A i, j \in 1..Len(grantFences) : i < j => grantFences[i] < grantFences[j]

\* Capacity is never counted twice, and non-held states never contribute to live holds.
CapacityCountedOnce ==
    /\ slotCharge = Cardinality(EffectiveHeld)
    /\ \A k \in Keys : (storedState[k] \in {"waiting", "expired", "finished", "withdrawn", "local"}) => k \notin EffectiveHeld

\* No hold whose fixed deadline is at or before the broker's committed high-water mark remains held.
PastDeadlineReclaimed ==
    \A k \in Keys : (storedState[k] = "held" /\ deadline[k] > 0) => highWater < deadline[k]
====
