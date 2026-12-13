---- MODULE ThreadPlacement ----
EXTENDS Naturals, FiniteSets
CONSTANT Bug
Keys == {"a", "b"}
VARIABLES state, launches, ready, unsafe, restarted
vars == <<state, launches, ready, unsafe, restarted>>
Held == {k \in Keys : state[k] = "held"}
Init ==
    /\ state = [k \in Keys |-> "waiting"]
    /\ launches = [k \in Keys |-> 0]
    /\ ready = TRUE
    /\ unsafe = FALSE
    /\ restarted = FALSE
\* One immediate transaction across both callers on a shared host with one slot.
Grant(k) ==
    /\ state[k] = "waiting"
    /\ ready \/ Bug = "stale"
    /\ Held = {} \/ Bug = "split"
    /\ state' = [state EXCEPT ![k] = "held"]
    /\ launches' = [launches EXCEPT ![k] = @ + 1]
    /\ unsafe' = ~ready
    /\ UNCHANGED <<ready, restarted>>
Finish(k) ==
    /\ state[k] = "held"
    /\ state' = [state EXCEPT ![k] = "finished"]
    /\ UNCHANGED <<launches, ready, unsafe, restarted>>
Restart ==
    /\ ~restarted
    /\ restarted' = TRUE
    /\ state' = IF Bug = "lost" THEN [k \in Keys |-> "waiting"] ELSE state
    /\ UNCHANGED <<launches, ready, unsafe>>
ChangeCapacity ==
    /\ ready' = ~ready
    /\ UNCHANGED <<state, launches, unsafe, restarted>>
Next == (\E k \in Keys : Grant(k) \/ Finish(k)) \/ ChangeCapacity \/ Restart
Spec == Init /\ [][Next]_vars
HostBound == Cardinality(Held) <= 1
FreshOnly == ~unsafe
OneGrant == \A k \in Keys : launches[k] <= 1
====
