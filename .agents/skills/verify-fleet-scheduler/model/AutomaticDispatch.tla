---- MODULE AutomaticDispatch ----
EXTENDS Naturals
CONSTANT Bug
\* One durable T3 task. A grant permits a single launch until a crash loses the reply.
VARIABLES phase, ledger, launches, live, restarted, available
vars == <<phase, ledger, launches, live, restarted, available>>
Init ==
    /\ phase = "queued" /\ ledger = "empty" /\ launches = 0
    /\ live = FALSE /\ restarted = FALSE /\ available = FALSE
ReturnCapacity ==
    /\ ~available /\ available' = TRUE
    /\ UNCHANGED <<phase, ledger, launches, live, restarted>>
Grant ==
    /\ phase = "queued" /\ available /\ ledger = "empty"
    /\ phase' = "permit" /\ ledger' = "held"
    /\ UNCHANGED <<launches, live, restarted, available>>
Send ==
    /\ phase = "permit"
    /\ phase' = "sent" /\ live' = TRUE /\ launches' = launches + 1
    /\ UNCHANGED <<ledger, restarted, available>>
Bind ==
    /\ phase = "sent" /\ phase' = "following"
    /\ UNCHANGED <<ledger, launches, live, restarted, available>>
Terminal ==
    /\ live /\ live' = FALSE
    /\ UNCHANGED <<phase, ledger, launches, restarted, available>>
Finish ==
    /\ phase = "following" /\ (~live \/ Bug = "early")
    /\ phase' = "done" /\ ledger' = "finished"
    /\ UNCHANGED <<launches, live, restarted, available>>
Cancel ==
    /\ phase \in {"queued", "permit", "sent"} /\ phase' = "cancelled"
    /\ ledger' = IF phase = "permit" THEN "withdrawn" ELSE ledger
    /\ UNCHANGED <<launches, live, restarted, available>>
Recover ==
    /\ phase = "uncertain" /\ launches = 1
    /\ phase' = "following"
    /\ UNCHANGED <<ledger, launches, live, restarted, available>>
Restart ==
    /\ ~restarted /\ restarted' = TRUE
    /\ phase' = IF phase \in {"permit", "sent"}
                THEN IF Bug = "duplicate" THEN "permit" ELSE "uncertain"
                ELSE IF phase = "queued" /\ Bug = "drop" THEN "lost" ELSE phase
    /\ UNCHANGED <<ledger, launches, live, available>>
Next == ReturnCapacity \/ Grant \/ Send \/ Bind \/ Terminal \/ Finish \/ Cancel \/ Restart \/ Recover
Spec == Init /\ [][Next]_vars /\ WF_vars(ReturnCapacity) /\ WF_vars(Grant) /\ WF_vars(Send)
Once == launches <= 1
NoEarlyRelease == live => ledger = "held"
Progress == <> (launches > 0 \/ phase \in {"uncertain", "cancelled"})
====
