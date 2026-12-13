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
    /\ phase \in {"following", "stopping"} /\ (~live \/ Bug = "early")
    /\ phase' = "done" /\ ledger' = "finished"
    /\ UNCHANGED <<launches, live, restarted, available>>
Cancel ==
    /\ phase \in {"queued", "permit", "sent", "following", "stopping"}
    /\ phase' = CASE phase = "queued" -> "cancelled"
                  [] phase = "permit" -> "returning"
                  [] phase = "stopping" /\ Bug = "forgetStop" -> "cancelled"
                  [] OTHER -> "stopping"
    /\ UNCHANGED <<ledger, launches, live, restarted, available>>
Withdraw ==
    /\ phase = "returning" /\ phase' = "cancelled" /\ ledger' = "withdrawn"
    /\ UNCHANGED <<launches, live, restarted, available>>
TransientFailure ==
    /\ phase = "returning"
    /\ phase' = IF Bug = "forgetReturn" THEN "cancelled" ELSE "returning"
    /\ UNCHANGED <<ledger, launches, live, restarted, available>>
Recover ==
    /\ phase = "uncertain" /\ launches = 1
    /\ phase' = "following"
    /\ UNCHANGED <<ledger, launches, live, restarted, available>>
Restart ==
    /\ ~restarted /\ restarted' = TRUE
    /\ phase' = IF phase \in {"permit", "sent"}
                THEN IF Bug = "duplicate" THEN "permit" ELSE "uncertain"
                ELSE IF phase = "returning" THEN "uncertain"
                ELSE IF phase = "queued" /\ Bug = "drop" THEN "lost" ELSE phase
    /\ UNCHANGED <<ledger, launches, live, available>>
Next == ReturnCapacity \/ Grant \/ Send \/ Bind \/ Terminal \/ Finish \/ Cancel \/ Withdraw \/ TransientFailure \/ Restart \/ Recover
Spec == Init /\ [][Next]_vars /\ WF_vars(ReturnCapacity) /\ WF_vars(Grant) /\ WF_vars(Send) /\ WF_vars(Withdraw)
Once == launches <= 1
NoEarlyRelease == live => ledger = "held"
ReleaseRemembered == phase = "cancelled" => ledger /= "held"
Progress == <> (launches > 0 \/ phase \in {"uncertain", "cancelled"})
====
