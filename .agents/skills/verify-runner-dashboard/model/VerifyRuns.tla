---- MODULE VerifyRuns ----
\* Concurrent `verify.sh launch` runs choosing a port, and their cleanup.
\* Covered code: .agents/skills/verify-runner-dashboard/scripts/verify.sh
\*   port_op (ports/<port> -> <run id>), await_vite, cmd_launch, cmd_cleanup.
\*
\* Pick is one step because port_op holds an exclusive flock on ports/.alloc.lock from its read
\* of the link, through the stale check and reclaim, to the new link. Two launches therefore
\* never interleave inside a reservation, so neither can unlink the other's live claim.
\*
\* Guarded = TRUE is the script: a run reserves the port atomically before it starts Vite,
\* calls itself ready only when the port's one listener is its own Vite, and moves to the next
\* port when another process holds the port. Guarded = FALSE is the first version: a port
\* counted as free when nothing listened on it, and ready meant the URL answered.

EXTENDS Naturals, FiniteSets

CONSTANTS Runs, Ports, Guarded, None, Foreign

VARIABLES phase, port, listener, reserved, foreignBound
vars == <<phase, port, listener, reserved, foreignBound>>

Phases == {"idle", "starting", "bound", "ready", "failed", "done"}

TypeOK ==
    /\ phase \in [Runs -> Phases]
    /\ port \in [Runs -> Ports \cup {None}]
    /\ listener \in [Ports -> Runs \cup {None, Foreign}]
    /\ reserved \in [Ports -> Runs \cup {None}]
    /\ foreignBound \in BOOLEAN

Init ==
    /\ phase = [r \in Runs |-> "idle"]
    /\ port = [r \in Runs |-> None]
    /\ listener = [p \in Ports |-> None]
    /\ reserved = [p \in Ports |-> None]
    /\ foreignBound = FALSE

\* A reservation whose run folder is gone (phase "done") is stale, and port_op reclaims it.
Free(p) ==
    /\ listener[p] = None
    /\ Guarded => IF reserved[p] = None THEN TRUE ELSE phase[reserved[p]] = "done"

Release(r) == [p \in Ports |-> IF reserved[p] = r THEN None ELSE reserved[p]]

\* launch picks a port and starts Vite on it with --strictPort.
Pick(r) ==
    /\ phase[r] = "idle"
    /\ \E p \in Ports :
        /\ Free(p)
        /\ port' = [port EXCEPT ![r] = p]
        /\ reserved' = IF Guarded THEN [reserved EXCEPT ![p] = r] ELSE reserved
    /\ phase' = [phase EXCEPT ![r] = "starting"]
    /\ UNCHANGED <<listener, foreignBound>>

\* No port in the range is free: launch stops and removes its empty run folder.
GiveUp(r) ==
    /\ phase[r] = "idle"
    /\ \A p \in Ports : ~Free(p)
    /\ phase' = [phase EXCEPT ![r] = "done"]
    /\ UNCHANGED <<port, listener, reserved, foreignBound>>

\* Vite binds the port.
Bind(r) ==
    /\ phase[r] = "starting"
    /\ listener[port[r]] = None
    /\ listener' = [listener EXCEPT ![port[r]] = r]
    /\ phase' = [phase EXCEPT ![r] = "bound"]
    /\ UNCHANGED <<port, reserved, foreignBound>>

\* Another process holds the port, so Vite exits. The script stops its Vite and tries the next
\* port. The first version died here, leaving the run to cleanup.
Collide(r) ==
    /\ phase[r] = "starting"
    /\ listener[port[r]] # None
    /\ IF Guarded
         THEN /\ phase' = [phase EXCEPT ![r] = "idle"]
              /\ port' = [port EXCEPT ![r] = None]
              /\ reserved' = Release(r)
         ELSE /\ phase' = [phase EXCEPT ![r] = "failed"]
              /\ UNCHANGED <<port, reserved>>
    /\ UNCHANGED <<listener, foreignBound>>

\* launch prints VRD_RUN. The script needs the port's one listener to be this run's Vite.
\* The first version needed only an answer on the URL, which any listener gives.
Ready(r) ==
    /\ IF Guarded
         THEN phase[r] = "bound" /\ listener[port[r]] = r
         ELSE phase[r] \in {"starting", "bound"} /\ listener[port[r]] # None
    /\ phase' = [phase EXCEPT ![r] = "ready"]
    /\ UNCHANGED <<port, listener, reserved, foreignBound>>

\* cleanup stops only its own Vite and frees only its own reservation.
Cleanup(r) ==
    /\ phase[r] \in {"ready", "failed"}
    /\ listener' = IF port[r] # None /\ listener[port[r]] = r
                     THEN [listener EXCEPT ![port[r]] = None]
                     ELSE listener
    /\ reserved' = Release(r)
    /\ phase' = [phase EXCEPT ![r] = "done"]
    /\ UNCHANGED <<port, foreignBound>>

\* Someone deletes runs/<id> of a ready or failed run without running cleanup. Its port link
\* stays behind and is now stale. Its Vite keeps running, or was stopped by hand.
Abandon(r) ==
    /\ phase[r] \in {"ready", "failed"}
    /\ phase' = [phase EXCEPT ![r] = "done"]
    /\ \/ UNCHANGED listener
       \/ /\ listener[port[r]] = r
          /\ listener' = [listener EXCEPT ![port[r]] = None]
    /\ UNCHANGED <<port, reserved, foreignBound>>

\* A process this skill did not start takes a port that nothing listens on.
ForeignBind ==
    /\ ~foreignBound
    /\ \E p \in Ports :
        /\ listener[p] = None
        /\ listener' = [listener EXCEPT ![p] = Foreign]
    /\ foreignBound' = TRUE
    /\ UNCHANGED <<phase, port, reserved>>

Finished ==
    /\ \A r \in Runs : phase[r] = "done"
    /\ UNCHANGED vars

Next ==
    \/ \E r \in Runs : Pick(r) \/ GiveUp(r) \/ Bind(r) \/ Collide(r) \/ Ready(r) \/ Cleanup(r) \/ Abandon(r)
    \/ ForeignBind
    \/ Finished

Spec == Init /\ [][Next]_vars

\* A run that reports ready drives its own Vite, never another run's or a stranger's.
ReadyOwnsPort == \A r \in Runs : phase[r] = "ready" => listener[port[r]] = r

\* Two ready runs never share a port.
NoSharedPort ==
    \A r1, r2 \in Runs :
        (r1 # r2 /\ phase[r1] = "ready" /\ phase[r2] = "ready") => port[r1] # port[r2]

====
