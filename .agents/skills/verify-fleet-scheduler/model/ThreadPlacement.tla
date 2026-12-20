---- MODULE ThreadPlacement ----
EXTENDS Naturals, FiniteSets
CONSTANT Bug
Keys == {"a", "b"}
VARIABLES state, launches, ready, unsafe, restarted, ended, fence, nextFence, expiredKeys, staleAccepted
vars == <<state, launches, ready, unsafe, restarted, ended, fence, nextFence, expiredKeys, staleAccepted>>
Held == {k \in Keys : state[k] = "held"}
Init ==
    /\ state = [k \in Keys |-> "waiting"]
    /\ launches = [k \in Keys |-> 0]
    /\ ready = TRUE
    /\ unsafe = FALSE
    /\ restarted = FALSE
    /\ ended = {}
    /\ fence = [k \in Keys |-> 0]
    /\ nextFence = 0
    /\ expiredKeys = {}
    /\ staleAccepted = FALSE
\* One immediate transaction across both callers on a shared host with one slot. A reserve with
\* `local` whose choice is the shared host is this step too. Each grant mints a strictly higher
\* fence unless the planted "nofence" bug reuses fence 1.
Grant(k) ==
    /\ state[k] = "waiting"
       \/ (Bug = "redecide" /\ state[k] = "local")
       \/ (Bug = "revive" /\ state[k] = "expired")
    /\ ready \/ Bug = "stale"
    /\ Held = {} \/ Bug = "split"
    /\ state' = [state EXCEPT ![k] = "held"]
    /\ launches' = [launches EXCEPT ![k] = @ + 1]
    /\ nextFence' = IF Bug = "nofence" THEN 1 ELSE nextFence + 1
    /\ fence' = [fence EXCEPT ![k] = IF Bug = "nofence" THEN 1 ELSE nextFence + 1]
    /\ unsafe' = ~ready
    /\ UNCHANGED <<ready, restarted, ended, expiredKeys, staleAccepted>>
\* A reserve with `local` whose choice is the caller's own machine, or no machine: the key ends in
\* ran_locally and holds nothing. Fleet may choose the caller's machine whatever the capacity, so
\* this step has no capacity guard. A retry on an ended key reads it and stutters.
KeepLocal(k) ==
    /\ state[k] = "waiting" \/ (Bug = "steal" /\ state[k] = "held")
    /\ state' = [state EXCEPT ![k] = "local"]
    /\ ended' = ended \cup {k}
    /\ UNCHANGED <<launches, ready, unsafe, restarted, fence, nextFence, expiredKeys, staleAccepted>>
\* A held slot with no reported child expires once its lifetime elapses. It no longer counts
\* against Held capacity and is never revived.
Expire(k) ==
    /\ state[k] = "held"
    /\ state' = [state EXCEPT ![k] = "expired"]
    /\ expiredKeys' = expiredKeys \cup {k}
    /\ UNCHANGED <<launches, ready, unsafe, restarted, ended, fence, nextFence, staleAccepted>>
\* A trusted caller reports terminal completion carrying fence f. Reports on expired holds or
\* carrying an old/mismatched fence are refused unless Bug = "stale_report".
Finish(k, f) ==
    /\ (state[k] = "held" /\ f = fence[k])
       \/ (Bug = "stale_report" /\ ((state[k] = "expired" /\ f = fence[k]) \/ (state[k] = "held" /\ f # fence[k])))
    /\ state' = [state EXCEPT ![k] = "finished"]
    /\ staleAccepted' = (staleAccepted \/ state[k] = "expired" \/ f # fence[k])
    /\ UNCHANGED <<launches, ready, unsafe, restarted, ended, fence, nextFence, expiredKeys>>
\* A trusted caller returns an unused permit carrying fence f. Expired holds and stale fences are
\* refused unless Bug = "stale_report".
NotStarted(k, f) ==
    /\ (state[k] = "held" /\ f = fence[k])
       \/ (Bug = "stale_report" /\ ((state[k] = "expired" /\ f = fence[k]) \/ (state[k] = "held" /\ f # fence[k])))
    /\ state' = [state EXCEPT ![k] = "withdrawn"]
    /\ staleAccepted' = (staleAccepted \/ state[k] = "expired" \/ f # fence[k])
    /\ UNCHANGED <<launches, ready, unsafe, restarted, ended, fence, nextFence, expiredKeys>>
Restart ==
    /\ ~restarted
    /\ restarted' = TRUE
    /\ state' = IF Bug = "lost" THEN [k \in Keys |-> "waiting"] ELSE state
    /\ UNCHANGED <<launches, ready, unsafe, ended, fence, nextFence, expiredKeys, staleAccepted>>
ChangeCapacity ==
    /\ ready' = ~ready
    /\ UNCHANGED <<state, launches, unsafe, restarted, ended, fence, nextFence, expiredKeys, staleAccepted>>
Next ==
    \/ \E k \in Keys : Grant(k) \/ KeepLocal(k) \/ Expire(k) \/ (\E f \in 0..nextFence : Finish(k, f) \/ NotStarted(k, f))
    \/ ChangeCapacity
    \/ Restart
Spec == Init /\ [][Next]_vars
HostBound == Cardinality(Held) <= 1
FreshOnly == ~unsafe
OneGrant == \A k \in Keys : launches[k] <= 1
\* A key that ended in ran_locally stays there across retries, capacity changes and a restart.
TerminalStays == \A k \in ended : state[k] = "local"
\* No key that ended in ran_locally ever launched, before or after: a held key is never ended.
LocalNeverLaunched == \A k \in ended : launches[k] = 0
\* Once a hold expires it is never revived or transitioned to any other state.
ExpiredNeverRevived == \A k \in expiredKeys : state[k] = "expired"
\* No report for an expired hold or carrying a stale fence is ever accepted.
StaleReportRefused == ~staleAccepted
\* Every granted hold carries a strictly growing, distinct positive fence bounded by nextFence.
FenceMonotonic ==
    /\ \A k \in Keys : (state[k] \in {"held", "expired", "finished", "withdrawn"}) => (fence[k] > 0 /\ fence[k] <= nextFence)
    /\ \A a, b \in Keys : (a # b /\ fence[a] > 0 /\ fence[b] > 0) => fence[a] # fence[b]
====
