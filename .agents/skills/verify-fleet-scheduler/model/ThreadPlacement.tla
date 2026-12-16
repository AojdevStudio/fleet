---- MODULE ThreadPlacement ----
EXTENDS Naturals, FiniteSets
CONSTANT Bug
Keys == {"a", "b"}
VARIABLES state, launches, ready, unsafe, restarted, ended
vars == <<state, launches, ready, unsafe, restarted, ended>>
Held == {k \in Keys : state[k] = "held"}
Init ==
    /\ state = [k \in Keys |-> "waiting"]
    /\ launches = [k \in Keys |-> 0]
    /\ ready = TRUE
    /\ unsafe = FALSE
    /\ restarted = FALSE
    /\ ended = {}
\* One immediate transaction across both callers on a shared host with one slot. A reserve with
\* `local` whose choice is the shared host is this step too.
Grant(k) ==
    /\ state[k] = "waiting" \/ (Bug = "redecide" /\ state[k] = "local")
    /\ ready \/ Bug = "stale"
    /\ Held = {} \/ Bug = "split"
    /\ state' = [state EXCEPT ![k] = "held"]
    /\ launches' = [launches EXCEPT ![k] = @ + 1]
    /\ unsafe' = ~ready
    /\ UNCHANGED <<ready, restarted, ended>>
\* A reserve with `local` whose choice is the caller's own machine, or no machine: the key ends in
\* ran_locally and holds nothing. Fleet may choose the caller's machine whatever the capacity, so
\* this step has no capacity guard. A retry on an ended key reads it and stutters.
KeepLocal(k) ==
    /\ state[k] = "waiting" \/ (Bug = "steal" /\ state[k] = "held")
    /\ state' = [state EXCEPT ![k] = "local"]
    /\ ended' = ended \cup {k}
    /\ UNCHANGED <<launches, ready, unsafe, restarted>>
Finish(k) ==
    /\ state[k] = "held"
    /\ state' = [state EXCEPT ![k] = "finished"]
    /\ UNCHANGED <<launches, ready, unsafe, restarted, ended>>
Restart ==
    /\ ~restarted
    /\ restarted' = TRUE
    /\ state' = IF Bug = "lost" THEN [k \in Keys |-> "waiting"] ELSE state
    /\ UNCHANGED <<launches, ready, unsafe, ended>>
ChangeCapacity ==
    /\ ready' = ~ready
    /\ UNCHANGED <<state, launches, unsafe, restarted, ended>>
Next == (\E k \in Keys : Grant(k) \/ KeepLocal(k) \/ Finish(k)) \/ ChangeCapacity \/ Restart
Spec == Init /\ [][Next]_vars
HostBound == Cardinality(Held) <= 1
FreshOnly == ~unsafe
OneGrant == \A k \in Keys : launches[k] <= 1
\* A key that ended in ran_locally stays there across retries, capacity changes and a restart.
TerminalStays == \A k \in ended : state[k] = "local"
\* No key that ended in ran_locally ever launched, before or after: a held key is never ended.
LocalNeverLaunched == \A k \in ended : launches[k] = 0
====
