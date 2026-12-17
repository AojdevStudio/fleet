---- MODULE AutomaticDispatch ----
EXTENDS Naturals
CONSTANT Bug
\* One request ID with two calls: the first, and a retry that may run beside it or after a crash.
\* Each call decides once: a peer, or here through the ordinary path. A call takes the request's
\* lock, reads the recorded tasks, sends one reserve, and waits for the reply or gives up. The
\* reserve can arrive late and its reply can be lost. Only a `launch` this call heard, and could
\* use, places it on the peer. Staying here sends nothing more, so a lost or unusable grant leaves
\* a slot held with no child. The model names each way that can happen instead of hiding it.
Calls == {1, 2}
\* Every way a slot can stay held with no child, one name per path:
\*   lost       Fleet granted a reserve whose call had already stopped waiting.
\*   unusable   the call heard a launch it could not use and stayed here.
\*   record     the call could not record the Fleet task after a usable launch, and failed.
\*   handshake  the launch handshake failed before the launch was sent. The follower reserved
\*              again, read held, found no prior launch and failed the task.
\*   restart    the parent restarted while a grant was not yet launched.
Causes == {"lost", "unusable", "record", "handshake", "restart"}
\* A Fleet task can also fail with its slot returned, which holds nothing:
\*   refused    the peer refused the launch: it no longer holds the parent's commit.
\* granted: calls Fleet answered `launch`. placed: calls that recorded a Fleet task. uncertain: a
\* restart between recording a Fleet task and launching it. taskFailed: the follower failed the
\* Fleet task without a launch. cause: the named paths taken so far. scanned: the startup scan
\* after the restart has run.
VARIABLES pc, lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches,
          granted, placed, crashed, uncertain, taskFailed, cause, scanned
vars == <<pc, lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches,
          granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
Init ==
    /\ pc = [c \in Calls |-> "idle"] /\ lock = 0
    /\ transit = [c \in Calls |-> FALSE] /\ reply = [c \in Calls |-> "none"]
    /\ ledger = "empty" /\ localTasks = 0 /\ fleetTasks = 0 /\ grant = FALSE /\ launches = 0
    /\ granted = {} /\ placed = {} /\ crashed = FALSE /\ uncertain = FALSE
    /\ taskFailed = FALSE /\ cause = {} /\ scanned = FALSE

Start(c) ==
    /\ pc[c] = "idle" /\ (c = 1 \/ pc[1] /= "idle")
    /\ pc' = [pc EXCEPT ![c] = "waitLock"]
    /\ UNCHANGED <<lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
Acquire(c) ==
    /\ pc[c] = "waitLock" /\ lock = 0
    /\ lock' = c /\ pc' = [pc EXCEPT ![c] = "lookup"]
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
\* A recorded task is returned. LockEarly lets the lock go before the task is recorded.
Lookup(c) ==
    /\ pc[c] = "lookup"
    /\ IF localTasks + fleetTasks > 0
       THEN pc' = [pc EXCEPT ![c] = "done"] /\ lock' = 0
       ELSE pc' = [pc EXCEPT ![c] = "send"] /\ lock' = IF Bug = "lockEarly" THEN 0 ELSE lock
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
Send(c) ==
    /\ pc[c] = "send"
    /\ transit' = [transit EXCEPT ![c] = TRUE] /\ pc' = [pc EXCEPT ![c] = "wait"]
    /\ UNCHANGED <<lock, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
\* Fleet commits. Only a key it never saw can be granted. Any later reserve reads the key. A grant
\* for a call that stopped waiting is a lost reply.
Deliver(c) ==
    /\ transit[c]
    /\ transit' = [transit EXCEPT ![c] = FALSE]
    /\ IF ledger = "empty"
       THEN \/ /\ ledger' = "held" /\ reply' = [reply EXCEPT ![c] = "launch"]
               /\ granted' = granted \union {c}
               /\ cause' = IF pc[c] = "wait" THEN cause ELSE cause \union {"lost"}
            \/ /\ ledger' = "ran_locally" /\ reply' = [reply EXCEPT ![c] = "other"]
               /\ UNCHANGED <<granted, cause>>
       ELSE /\ ledger' = ledger /\ UNCHANGED <<granted, cause>>
            /\ reply' = [reply EXCEPT ![c] = IF ledger = "held" THEN "held" ELSE "other"]
    /\ UNCHANGED <<pc, lock, localTasks, fleetTasks, grant, launches, placed, crashed, uncertain, taskFailed, scanned>>
\* A usable launch places the call. A launch it cannot use, and every other reply, stays here.
\* HeldAsGrant takes a held key for a grant. Wait leaves the call waiting for capacity.
Arrive(c) ==
    /\ pc[c] = "wait" /\ reply[c] /= "none"
    /\ IF reply[c] = "launch" \/ (reply[c] = "held" /\ Bug = "heldAsGrant")
       THEN \/ pc' = [pc EXCEPT ![c] = "placed"] /\ UNCHANGED cause
            \/ /\ pc' = [pc EXCEPT ![c] = "here"]
               /\ cause' = IF reply[c] = "launch" THEN cause \union {"unusable"} ELSE cause
       ELSE /\ pc' = [pc EXCEPT ![c] = IF Bug = "wait" THEN "waiting" ELSE "here"]
            /\ UNCHANGED cause
    /\ UNCHANGED <<lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, scanned>>
\* No answer inside the deadline: stay here. Fleet may still commit the reserve later.
GiveUp(c) ==
    /\ pc[c] = "wait" /\ reply[c] = "none"
    /\ pc' = [pc EXCEPT ![c] = "here"]
    /\ UNCHANGED <<lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
\* T3's ordinary local path, with nothing more sent to Fleet.
Here(c) ==
    /\ pc[c] = "here"
    /\ localTasks' = localTasks + 1 /\ pc' = [pc EXCEPT ![c] = "done"] /\ lock' = 0
    /\ UNCHANGED <<transit, reply, ledger, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
\* A usable launch: the grant is published to the followers, then the Fleet task is recorded.
\* PublishLate records first and publishes after, which the startup scan can see in between.
Publish(c) ==
    /\ \/ pc[c] = "placed" /\ Bug /= "publishLate"
       \/ pc[c] = "publish" /\ Bug = "publishLate"
    /\ grant' = TRUE
    /\ IF Bug = "publishLate"
       THEN pc' = [pc EXCEPT ![c] = "done"] /\ lock' = 0
       ELSE pc' = [pc EXCEPT ![c] = "record"] /\ UNCHANGED lock
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
Record(c) ==
    /\ \/ pc[c] = "record" /\ Bug /= "publishLate"
       \/ pc[c] = "placed" /\ Bug = "publishLate"
    /\ fleetTasks' = fleetTasks + 1 /\ placed' = placed \union {c}
    /\ IF Bug = "publishLate"
       THEN pc' = [pc EXCEPT ![c] = "publish"] /\ UNCHANGED lock
       ELSE pc' = [pc EXCEPT ![c] = "done"] /\ lock' = 0
    /\ UNCHANGED <<transit, reply, ledger, localTasks, grant, launches, granted, crashed, uncertain, taskFailed, cause, scanned>>
\* The Fleet task cannot be recorded after a usable launch. The call takes its grant back, fails
\* and sends nothing more.
RecordFails(c) ==
    /\ pc[c] = IF Bug = "publishLate" THEN "placed" ELSE "record"
    /\ grant' = FALSE
    /\ pc' = [pc EXCEPT ![c] = "failed"] /\ lock' = 0 /\ cause' = cause \union {"record"}
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, launches, granted, placed, crashed, uncertain, taskFailed, scanned>>
\* DropGrant: a call that heard a launch returns with no task and no named path.
DropGrant(c) ==
    /\ Bug = "dropGrant" /\ pc[c] = "wait" /\ reply[c] = "launch"
    /\ pc' = [pc EXCEPT ![c] = "done"] /\ lock' = 0
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
\* The rejected design: a Fleet task that cannot proceed starts locally.
Fallback ==
    /\ Bug = "fallback" /\ fleetTasks > 0 /\ launches = 0 /\ localTasks = 0
    /\ localTasks' = 1
    /\ UNCHANGED <<pc, lock, transit, reply, ledger, fleetTasks, grant, launches, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
\* Only the follower launches, once per grant. A follower exists only for a recorded task.
Launch ==
    /\ grant /\ fleetTasks > 0 /\ launches = 0
    /\ launches' = 1 /\ grant' = FALSE
    /\ UNCHANGED <<pc, lock, transit, reply, ledger, localTasks, fleetTasks, granted, placed, crashed, uncertain, taskFailed, cause, scanned>>
\* The launch handshake fails before the launch is sent, and the link recovers. The follower
\* reserves again, reads held, finds no prior launch on the peer and fails the task. As on main.
HandshakeFails ==
    /\ grant /\ fleetTasks > 0 /\ launches = 0
    /\ grant' = FALSE /\ taskFailed' = TRUE /\ cause' = cause \union {"handshake"}
    /\ UNCHANGED <<pc, lock, transit, reply, ledger, localTasks, fleetTasks, launches, granted, placed, crashed, uncertain, scanned>>
\* The peer refuses the launch because it no longer holds the commit. The follower returns the
\* slot and fails the task. RefuseKeeps fails the task and keeps the slot held.
Refused ==
    /\ grant /\ fleetTasks > 0 /\ launches = 0
    /\ grant' = FALSE /\ taskFailed' = TRUE /\ cause' = cause \union {"refused"}
    /\ ledger' = IF Bug = "refuseKeeps" THEN ledger ELSE "withdrawn"
    /\ UNCHANGED <<pc, lock, transit, reply, localTasks, fleetTasks, launches, granted, placed, crashed, uncertain, scanned>>
\* The startup scan after the restart follows every recorded Fleet task. A task with no grant in
\* memory and no launch reserves again, reads held, finds no launch and is failed.
Scan ==
    /\ crashed /\ ~scanned /\ fleetTasks > 0 /\ ~grant /\ launches = 0 /\ ~taskFailed
    /\ scanned' = TRUE /\ taskFailed' = TRUE
    /\ UNCHANGED <<pc, lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain, cause>>
\* The parent restarts once: calls in flight die, the lock and the in-memory grant go. A reserve
\* in transit stays and may still be committed.
Crash ==
    /\ ~crashed /\ crashed' = TRUE
    /\ pc' = [c \in Calls |-> IF pc[c] \in {"idle", "done", "failed"} THEN pc[c] ELSE "dead"]
    /\ lock' = 0 /\ grant' = FALSE
    /\ uncertain' = (fleetTasks > 0 /\ launches = 0 /\ ~taskFailed)
    /\ cause' = IF ledger = "held" /\ launches = 0
                   /\ (grant \/ \E c \in Calls : pc[c] \in {"wait", "placed", "record", "publish"})
                THEN cause \union {"restart"} ELSE cause
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, launches, granted, placed, taskFailed, scanned>>

Next == (\E c \in Calls : Start(c) \/ Acquire(c) \/ Lookup(c) \/ Send(c) \/ Deliver(c) \/ Arrive(c)
                          \/ GiveUp(c) \/ Here(c) \/ Publish(c) \/ Record(c) \/ RecordFails(c)
                          \/ DropGrant(c))
    \/ Fallback \/ Launch \/ HandshakeFails \/ Refused \/ Scan \/ Crash
Fair == \A c \in Calls : WF_vars(Acquire(c)) /\ WF_vars(Lookup(c)) /\ WF_vars(Send(c))
          /\ WF_vars(Arrive(c)) /\ WF_vars(GiveUp(c)) /\ WF_vars(Here(c))
          /\ WF_vars(Publish(c)) /\ WF_vars(Record(c))
Spec == Init /\ [][Next]_vars /\ Fair /\ WF_vars(Launch)

\* At most one child per request: here or on a peer, never both, never twice.
OneChild == localTasks + launches <= 1
\* A Fleet-recorded task never starts locally.
FleetNeverLocal == fleetTasks > 0 => localTasks = 0
\* A call is placed only on a launch it heard itself. A held key never authorizes a launch.
OwnGrantOnly == placed \subseteq granted
\* A slot held with no child, which no call or Fleet task can still use.
HeldNoChild == /\ ledger = "held" /\ launches = 0 /\ ~grant
               /\ (fleetTasks = 0 \/ uncertain \/ taskFailed)
               /\ \A c \in Calls : pc[c] \notin {"wait", "placed", "record", "publish"}
\* A Fleet task fails only through a named path: a failed launch handshake, a restart before its
\* launch, or a refused launch. Placement off would have run any other.
FailsOnlyNamed == taskFailed => cause \cap {"handshake", "restart", "refused"} /= {}
\* It is reached only through a named path that holds a slot.
CostExplained == HeldNoChild => cause \cap Causes /= {}
\* Witnesses that each new path reaches it on its own: each of these must fail.
NoCost == ~HeldNoChild
NoCostByRecord == ~(HeldNoChild /\ cause = {"record"})
NoCostByHandshake == ~(HeldNoChild /\ cause = {"handshake"})
\* Every call that starts ends. A call that returned a task has a delegate: a child here, a launch
\* on the peer, or a visible failure (a restart before the launch, or a failed launch handshake).
Starts == <>[](/\ \A c \in Calls : pc[c] \in {"idle", "done", "dead", "failed"}
               /\ (\E c \in Calls : pc[c] = "done") => (localTasks + launches > 0 \/ uncertain \/ taskFailed))
====
