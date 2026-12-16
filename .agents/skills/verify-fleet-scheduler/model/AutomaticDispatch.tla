---- MODULE AutomaticDispatch ----
EXTENDS Naturals
CONSTANT Bug
\* One request ID with two calls: the first, and a retry that may run beside it or after a crash.
\* Each call decides once: a peer, or here through the ordinary path. A call takes the request's
\* lock, reads the recorded tasks, sends one reserve, and waits for the reply or gives up. The
\* reserve can arrive late and its reply can be lost. Only a `launch` this call heard, and could
\* use, places it on the peer. Staying here sends nothing more, so a lost or unusable grant leaves
\* a slot held with no child. The model names that cost instead of hiding it.
Calls == {1, 2}
\* granted: calls Fleet answered `launch`. placed: calls that recorded a Fleet task. uncertain: a
\* restart between recording a Fleet task and launching it.
VARIABLES pc, lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches,
          granted, placed, crashed, uncertain
vars == <<pc, lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches,
          granted, placed, crashed, uncertain>>
Init ==
    /\ pc = [c \in Calls |-> "idle"] /\ lock = 0
    /\ transit = [c \in Calls |-> FALSE] /\ reply = [c \in Calls |-> "none"]
    /\ ledger = "empty" /\ localTasks = 0 /\ fleetTasks = 0 /\ grant = FALSE /\ launches = 0
    /\ granted = {} /\ placed = {} /\ crashed = FALSE /\ uncertain = FALSE

Start(c) ==
    /\ pc[c] = "idle" /\ (c = 1 \/ pc[1] /= "idle")
    /\ pc' = [pc EXCEPT ![c] = "waitLock"]
    /\ UNCHANGED <<lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain>>
Acquire(c) ==
    /\ pc[c] = "waitLock" /\ lock = 0
    /\ lock' = c /\ pc' = [pc EXCEPT ![c] = "lookup"]
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain>>
\* A recorded task is returned. LockEarly lets the lock go before the task is recorded.
Lookup(c) ==
    /\ pc[c] = "lookup"
    /\ IF localTasks + fleetTasks > 0
       THEN pc' = [pc EXCEPT ![c] = "done"] /\ lock' = 0
       ELSE pc' = [pc EXCEPT ![c] = "send"] /\ lock' = IF Bug = "lockEarly" THEN 0 ELSE lock
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain>>
Send(c) ==
    /\ pc[c] = "send"
    /\ transit' = [transit EXCEPT ![c] = TRUE] /\ pc' = [pc EXCEPT ![c] = "wait"]
    /\ UNCHANGED <<lock, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain>>
\* Fleet commits. Only a key it never saw can be granted. Any later reserve reads the key.
Deliver(c) ==
    /\ transit[c]
    /\ transit' = [transit EXCEPT ![c] = FALSE]
    /\ IF ledger = "empty"
       THEN \/ /\ ledger' = "held" /\ reply' = [reply EXCEPT ![c] = "launch"]
               /\ granted' = granted \union {c}
            \/ /\ ledger' = "ran_locally" /\ reply' = [reply EXCEPT ![c] = "other"]
               /\ UNCHANGED granted
       ELSE /\ ledger' = ledger /\ UNCHANGED granted
            /\ reply' = [reply EXCEPT ![c] = IF ledger = "held" THEN "held" ELSE "other"]
    /\ UNCHANGED <<pc, lock, localTasks, fleetTasks, grant, launches, placed, crashed, uncertain>>
\* A usable launch places the call. A launch it cannot use, and every other reply, stays here.
\* HeldAsGrant takes a held key for a grant. Wait leaves the call waiting for capacity.
Arrive(c) ==
    /\ pc[c] = "wait" /\ reply[c] /= "none"
    /\ IF reply[c] = "launch" \/ (reply[c] = "held" /\ Bug = "heldAsGrant")
       THEN \/ pc' = [pc EXCEPT ![c] = "placed"]
            \/ pc' = [pc EXCEPT ![c] = "here"]
       ELSE pc' = [pc EXCEPT ![c] = IF Bug = "wait" THEN "waiting" ELSE "here"]
    /\ UNCHANGED <<lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain>>
\* No answer inside the deadline: stay here. Fleet may still commit the reserve later.
GiveUp(c) ==
    /\ pc[c] = "wait" /\ reply[c] = "none"
    /\ pc' = [pc EXCEPT ![c] = "here"]
    /\ UNCHANGED <<lock, transit, reply, ledger, localTasks, fleetTasks, grant, launches, granted, placed, crashed, uncertain>>
\* T3's ordinary local path, with nothing more sent to Fleet.
Here(c) ==
    /\ pc[c] = "here"
    /\ localTasks' = localTasks + 1 /\ pc' = [pc EXCEPT ![c] = "done"] /\ lock' = 0
    /\ UNCHANGED <<transit, reply, ledger, fleetTasks, grant, launches, granted, placed, crashed, uncertain>>
Placed(c) ==
    /\ pc[c] = "placed"
    /\ fleetTasks' = fleetTasks + 1 /\ placed' = placed \union {c} /\ grant' = TRUE
    /\ pc' = [pc EXCEPT ![c] = "done"] /\ lock' = 0
    /\ UNCHANGED <<transit, reply, ledger, localTasks, launches, granted, crashed, uncertain>>
\* The rejected design: a Fleet task that cannot proceed starts locally.
Fallback ==
    /\ Bug = "fallback" /\ fleetTasks > 0 /\ launches = 0 /\ localTasks = 0
    /\ localTasks' = 1
    /\ UNCHANGED <<pc, lock, transit, reply, ledger, fleetTasks, grant, launches, granted, placed, crashed, uncertain>>
\* Only the follower launches, once per grant.
Launch ==
    /\ grant /\ launches = 0
    /\ launches' = 1 /\ grant' = FALSE
    /\ UNCHANGED <<pc, lock, transit, reply, ledger, localTasks, fleetTasks, granted, placed, crashed, uncertain>>
\* The parent restarts once: calls in flight die, the lock and the in-memory grant go. A reserve
\* in transit stays and may still be committed.
Crash ==
    /\ ~crashed /\ crashed' = TRUE
    /\ pc' = [c \in Calls |-> IF pc[c] \in {"idle", "done"} THEN pc[c] ELSE "dead"]
    /\ lock' = 0 /\ grant' = FALSE
    /\ uncertain' = (fleetTasks > 0 /\ launches = 0)
    /\ UNCHANGED <<transit, reply, ledger, localTasks, fleetTasks, launches, granted, placed>>

Next == (\E c \in Calls : Start(c) \/ Acquire(c) \/ Lookup(c) \/ Send(c) \/ Deliver(c) \/ Arrive(c)
                          \/ GiveUp(c) \/ Here(c) \/ Placed(c))
    \/ Fallback \/ Launch \/ Crash
Fair == \A c \in Calls : WF_vars(Acquire(c)) /\ WF_vars(Lookup(c)) /\ WF_vars(Send(c))
          /\ WF_vars(Arrive(c)) /\ WF_vars(GiveUp(c)) /\ WF_vars(Here(c)) /\ WF_vars(Placed(c))
Spec == Init /\ [][Next]_vars /\ Fair /\ WF_vars(Launch)

\* At most one child per request: here or on a peer, never both, never twice.
OneChild == localTasks + launches <= 1
\* A Fleet-recorded task never starts locally.
FleetNeverLocal == fleetTasks > 0 => localTasks = 0
\* A call is placed only on a launch it heard itself. A held key never authorizes a launch.
OwnGrantOnly == placed \subseteq granted
\* The cost: a slot held with no child, which no call or Fleet task can still use.
HeldNoChild == /\ ledger = "held" /\ launches = 0 /\ ~grant
               /\ (fleetTasks = 0 \/ uncertain)
               /\ \A c \in Calls : pc[c] \notin {"wait", "placed"}
\* It comes only from a grant its call did not use: a lost reply, an unusable launch, a crash.
CostExplained == HeldNoChild => granted \ placed /= {} \/ uncertain
\* Its witness: the cost is reachable, so this must fail.
NoCost == ~HeldNoChild
\* Every call that starts ends, and a delegate starts: a child here, or a launch on the peer.
Starts == <>[](/\ \A c \in Calls : pc[c] \in {"idle", "done", "dead"}
               /\ (\E c \in Calls : pc[c] = "done") => (localTasks + launches > 0 \/ uncertain))
====
