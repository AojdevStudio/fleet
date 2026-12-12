---- MODULE AlertLifecycle ----
\* The alert lifecycle of one monitored machine: raise, dedupe, resolve, re-raise, maintenance,
\* the saved notification outbox, native delivery and app restarts.
\*
\* Covered code (synced with the pause fix, #48):
\*   crates/fleet/src/monitoring/state.rs
\*     MachineState::observe, observe_network (offline alert), observe_disks (low-disk alert),
\*     record_announcement and announces_open_alert (which queued request announces the alert)
\*   crates/fleet/src/monitoring/store.rs
\*     MonitorStore::record (outbox, retry throttle, save before dispatch, a paused machine's
\*     queue), acknowledge_notifications, maintenance, load (a restart reads the saved journal)
\*   src-tauri/src/poller.rs
\*     the 5 s tick: record_monitoring, then deliver_notifications (send, then acknowledge)
\*   src-tauri/src/notifications.rs
\*     send_alerts: success means the native API accepted the request
\*
\* One machine and one alert kind per check (Kind). The two kinds keep separate state and share
\* only the pause and the outbox, so a config per kind covers both. One Round is one
\* MonitorStore::record call. Time is abstract: each fresh read with no gap moves the pending
\* clock one tick, and Delay ticks raise the alert (3 minutes for offline, 60 s for low disk).
\* A stale or missing read, or a gap between reads, resets the clock where the code does.
\*
\* The environment owns the truth (is the machine offline, is the disk low) and counts failure
\* episodes in `epoch`. An incident is one epoch. Fresh reads report the truth. Stale or missing
\* reads report nothing.
\*
\* MachineState::online is left out: an open offline alert implies the last fresh read was
\* "offline", because only offline reads raise it and an online read clears it, so the Online
\* event's "was offline" test always holds when an alert is open.
\*
\* The model checks the design the code implements. It does not read the Rust: a change to
\* covered code must be mirrored here by hand (see SKILL.md, Model), and the Rust tests in
\* crates/fleet/src/monitoring/tests.rs pin the implementation.
\*
\* "Accepted" means the native notification API took the request (send_alerts returned Ok). The OS
\* may still not display it. Every delivery property here is about acceptance.
\*
\* Not modelled: journals written before the pause fix (#48), whose open alerts carry no
\* announcement id. A request such a journal still holds is dropped by a pause, as before #48.
\* Also not modelled: the desktop-notification preference (turning it off discards the outbox on
\* purpose), SSH-unavailable events (history only, they never notify), target changes (they
\* reset every baseline), 30-day retention, the 256-request outbox cap, and grouping a batch
\* into one native notification (notifications.rs), which changes no count here.
\*
\* Bug plants a defect. "none" is the code.
\*   "renotify"         a fresh failing read while the alert is open queues "still offline" or
\*                      "still low" again every round
\*   "stale-resolve"    a round with no fresh read clears the alert
\*   "forget-announced" the journal does not keep `announced` (as if it were #[serde(skip)]), so
\*                      a restart announces again an alert the user was already told about
\*   "drop-on-pause"    the code before the fix: Pause drops every queued request of the machine,
\*                      including the one announcement of an open alert that was not accepted yet

EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Kind, Delay, MaxEpoch, MaxRestarts, MaxFaults, MaxPauses, Bug

ASSUME Kind \in {"offline", "disk"}
ASSUME Delay \in Nat \ {0}
ASSUME Bug \in {"none", "renotify", "stale-resolve", "forget-announced", "drop-on-pause"}

\* What a fresh read can report. "mid" is 10 to 12% free: neither low nor recovered.
Truths == IF Kind = "offline" THEN {"ok", "fail"} ELSE {"ok", "mid", "fail"}

\* Raise-type requests tell the user about an incident. "recovered" tells them it ended.
RaiseTypes == {"raise", "resumed"}
Types == RaiseTypes \cup {"recovered"}

\* The pending clock: 0 is no clock (offline_since or pending_since is None), 1 is the first
\* failing read (0 elapsed), Due is Delay ticks elapsed.
Due == Delay + 1
Clock == 0..Due

Req == [id : Nat, type : Types, epoch : 0..MaxEpoch]

\* MonitorStore's Journal for this machine. `muted` is maintenance_until in the future, `retry`
\* is notification_retry_at set, `since`/`active`/`announced` are the alert's fields
\* (offline_since/offline_alert/offline_announced, or pending_since/active_since/announced).
\* `ann` is the id of the request that announces the open alert, 0 for none
\* (offline_announcement, or the disk's announcement).
Journal == [since : Clock, active : BOOLEAN, announced : BOOLEAN, ann : Nat, muted : BOOLEAN,
            outbox : Seq(Req), retry : BOOLEAN, nextId : Nat]

EmptyJournal == [since |-> 0, active |-> FALSE, announced |-> FALSE, ann |-> 0, muted |-> FALSE,
                 outbox |-> << >>, retry |-> FALSE, nextId |-> 1]

\* While the machine is paused, its queue holds only the announcement of its open alert, which
\* is sent once the pause ends. Everything else is dropped. "drop-on-pause" drops that too.
Held(j) == IF Bug = "drop-on-pause" THEN << >>
           ELSE SelectSeq(j.outbox, LAMBDA r : j.active /\ r.id = j.ann)

NotYet == MaxEpoch + 1

VARIABLES
    truth,      \* the machine's real state, in Truths
    epoch,      \* failure episodes so far
    mem,        \* the journal in memory
    disk,       \* the journal on disk (monitoring.json)
    storageErr, \* MonitorStore::storage_error is set, so the next record saves again
    phase,      \* deliver_notifications: "idle", "sending" (send_alerts), "accepted" (acknowledge)
    inflight,   \* the batch the last record returned for delivery
    restarts, faults, pauses,   \* bounds on the environment
    \* history, read only by the properties
    accepted,   \* every request the native API accepted
    lostAcks,   \* ids the OS accepted whose acknowledgement was not saved
    badReplay,  \* the API accepted again a request whose acceptance was saved
    durable,    \* every raise-type request that reached monitoring.json
    renotified, \* a raise-type request was queued for an incident that had already resolved
    mutedQueue, \* a request was queued or dispatched while the machine was paused
    staleClear, \* an alert was cleared by a round with no fresh read
    resolvedAt, \* the epoch in which the alert last cleared, NotYet before any clear
    savedResolvedAt, \* resolvedAt as of the last save. A restart undoes a clear never saved.
    lastFresh   \* the last round read the condition fresh, with no gap

vars == <<truth, epoch, mem, disk, storageErr, phase, inflight, restarts, faults, pauses, accepted,
          lostAcks, badReplay, durable, renotified, mutedQueue, staleClear, resolvedAt,
          savedResolvedAt, lastFresh>>

Range(s) == {s[i] : i \in DOMAIN s}
Ids(s) == {r.id : r \in Range(s)}
Raises(s) == {r \in Range(s) : r.type \in RaiseTypes}

TypeOK ==
    /\ truth \in Truths
    /\ epoch \in 0..MaxEpoch
    /\ mem \in Journal
    /\ disk \in Journal
    /\ storageErr \in BOOLEAN
    /\ phase \in {"idle", "sending", "accepted"}
    /\ inflight \in Seq(Req)
    /\ restarts \in 0..MaxRestarts /\ faults \in 0..MaxFaults /\ pauses \in 0..MaxPauses
    /\ accepted \subseteq Req
    /\ lostAcks \subseteq Nat
    /\ durable \subseteq Req
    /\ badReplay \in BOOLEAN /\ renotified \in BOOLEAN /\ mutedQueue \in BOOLEAN
    /\ staleClear \in BOOLEAN
    /\ resolvedAt \in 0..NotYet /\ savedResolvedAt \in 0..NotYet
    /\ lastFresh \in BOOLEAN

Init ==
    /\ truth = "ok"
    /\ epoch = 0
    /\ mem = EmptyJournal
    /\ disk = EmptyJournal
    /\ storageErr = FALSE
    /\ phase = "idle"
    /\ inflight = << >>
    /\ restarts = 0 /\ faults = 0 /\ pauses = 0
    /\ accepted = {} /\ lostAcks = {} /\ badReplay = FALSE /\ durable = {}
    /\ renotified = FALSE /\ mutedQueue = FALSE /\ staleClear = FALSE
    /\ resolvedAt = NotYet /\ savedResolvedAt = NotYet
    /\ lastFresh = FALSE

Tick(c) == IF c = 0 THEN 1 ELSE IF c = Due THEN Due ELSE c + 1

\* ---------------------------------------------------------------------------------------------
\* One alert step. `read` is "none" for a round with no fresh read (offline: fresh_network is
\* None, from stale data, a Tailscale error or this Mac offline; disk: no new non-stale health
\* read), "same" for a round whose data is still current but not newer than the last round's
\* (the 5 s poller runs between 15 s Tailscale and 60 s machine reads), else the truth. `gap`: the previous fresh read is too old (offline: OBSERVATION_GAP
\* 60 s; disk: 3 minutes) or missing. Returns the alert fields, the notifications, and whether
\* this step cleared the alert ("fresh" or "stale").

Alert(j) == [since |-> j.since, active |-> j.active, announced |-> j.announced]

\* observe_network
NetStep(a, read, gap, muted) ==
    IF read = "same"
    THEN \* fresh_network is Some, but not newer than network_at: observe_network does nothing
         [a |-> a, notes |-> << >>, cleared |-> "none"]
    ELSE IF read = "none"
    THEN \* `else if network_at.is_none() { offline_since = None }`
         IF Bug = "stale-resolve" /\ a.active
         THEN [a |-> [since |-> 0, active |-> FALSE, announced |-> FALSE], notes |-> << >>,
               cleared |-> "stale"]
         ELSE [a |-> [a EXCEPT !.since = 0], notes |-> << >>, cleared |-> "none"]
    ELSE IF read = "ok"
    THEN \* back online: the Online event notifies only for an alert announced outside maintenance
         [a |-> [since |-> 0, active |-> FALSE, announced |-> FALSE],
          notes |-> IF a.active /\ a.announced /\ ~muted THEN << "recovered" >> ELSE << >>,
          cleared |-> IF a.active THEN "fresh" ELSE "none"]
    ELSE LET since == Tick(IF gap /\ ~a.active THEN 0 ELSE a.since)
         IN IF since = Due /\ ~a.active
            THEN \* OfflineAlert: notify = !muted, offline_announced = !muted
                 [a |-> [since |-> since, active |-> TRUE, announced |-> ~muted],
                  notes |-> IF muted THEN << >> ELSE << "raise" >>, cleared |-> "none"]
            ELSE IF a.active /\ ~muted /\ (~a.announced \/ Bug = "renotify")
            THEN \* AlertsResumed: "still offline after maintenance"
                 [a |-> [since |-> since, active |-> TRUE, announced |-> TRUE],
                  notes |-> << "resumed" >>, cleared |-> "none"]
            ELSE [a |-> [a EXCEPT !.since = since], notes |-> << >>, cleared |-> "none"]

\* observe_disks for one mount
DiskStep(a, read, gap, muted) ==
    IF read = "same"
    THEN \* no newer health read: observe_disks is skipped
         [a |-> a, notes |-> << >>, cleared |-> "none"]
    ELSE IF read = "none"
    THEN IF Bug = "stale-resolve" /\ a.active
         THEN [a |-> [since |-> 0, active |-> FALSE, announced |-> FALSE], notes |-> << >>,
               cleared |-> "stale"]
         ELSE [a |-> a, notes |-> << >>, cleared |-> "none"]
    ELSE LET since0 == IF gap THEN 0 ELSE a.since
             r == IF read = "fail"
                  THEN LET since == Tick(since0)
                           raise == since = Due /\ ~a.active
                       IN [a |-> [since |-> since, active |-> a.active \/ raise,
                                  announced |-> IF raise THEN ~muted ELSE a.announced],
                           notes |-> IF raise /\ ~muted THEN << "raise" >> ELSE << >>,
                           cleared |-> "none"]
                  ELSE LET recover == read = "ok" /\ a.active
                       IN [a |-> [since |-> 0, active |-> a.active /\ ~recover,
                                  announced |-> a.announced /\ ~recover],
                           notes |-> IF recover /\ a.announced /\ ~muted
                                     THEN << "recovered" >> ELSE << >>,
                           cleared |-> IF recover THEN "fresh" ELSE "none"]
             b == r.a
         IN \* AlertsResumed runs after both branches: still low (or 10 to 12%) after maintenance
            IF b.active /\ ~muted /\ (~b.announced \/ (Bug = "renotify" /\ read = "fail"))
            THEN [a |-> [b EXCEPT !.announced = TRUE], notes |-> r.notes \o << "resumed" >>,
                  cleared |-> r.cleared]
            ELSE r

Step(a, read, gap, muted) ==
    IF Kind = "offline" THEN NetStep(a, read, gap, muted) ELSE DiskStep(a, read, gap, muted)

\* Save `j` to monitoring.json. `resolved` is resolvedAt after this step.
Persist(j, resolved) ==
    /\ disk' = j
    /\ durable' = durable \cup Raises(j.outbox)
    /\ savedResolvedAt' = resolved

\* ---------------------------------------------------------------------------------------------
\* One MonitorStore::record. The poller runs it only after the previous delivery finished.
\*   src: "fresh" (a newer read), "same" (current data, no newer read) or "none" (no current
\*   data). gap: the newer read comes after a gap. expire: maintenance_until has passed.
\*   due: notification_retry_at has passed. saveOk: the atomic write works.
\*   checkpoint: the once-a-minute save is due.
Round(src, gap, expire, due, saveOk, checkpoint) ==
    LET muted == mem.muted /\ ~expire
        read == IF src = "fresh" THEN truth ELSE src
        s == Step(Alert(mem), read, gap, muted)
        new == [i \in 1..Len(s.notes) |->
                  [id |-> mem.nextId + i - 1, type |-> s.notes[i], epoch |-> epoch]]
        \* record_announcement: a new raise-type request becomes the open alert's announcement
        ann == IF ~s.a.active THEN 0
               ELSE IF Raises(new) = {} THEN mem.ann ELSE (CHOOSE r \in Raises(new) : TRUE).id
        j0 == [since |-> s.a.since, active |-> s.a.active, announced |-> s.a.announced,
               ann |-> ann, muted |-> muted, outbox |-> mem.outbox \o new, retry |-> mem.retry,
               nextId |-> mem.nextId + Len(new)]
        \* a paused machine keeps only its open alert's announcement, so a clear drops it
        outbox == IF muted THEN Held(j0) ELSE j0.outbox
        \* MaintenanceEnded, a raise, a clear, or a queue change is an event, so the round saves
        events == (mem.muted /\ expire) \/ new # << >> \/ s.a.active # mem.active
                  \/ outbox # mem.outbox
        \* requests of a paused machine wait
        dispatch == ~muted /\ outbox # << >> /\ (~mem.retry \/ due)
        j == [j0 EXCEPT !.outbox = outbox,
                        !.retry = IF outbox = << >> THEN FALSE ELSE mem.retry \/ dispatch]
        resolved == IF s.cleared = "none" THEN resolvedAt ELSE epoch
    IN
    /\ phase = "idle"
    /\ gap => src = "fresh"
    /\ expire => mem.muted
    /\ due => mem.retry
    /\ ~saveOk => faults < MaxFaults
    /\ renotified' = (renotified \/ (Raises(new) # {} /\ resolvedAt = epoch))
    /\ mutedQueue' = (mutedQueue \/ (muted /\ (new # << >> \/ dispatch)))
    \* only a fresh "ok" read may clear an alert
    /\ staleClear' = (staleClear \/ (s.cleared # "none" /\ read # "ok"))
    /\ resolvedAt' = resolved
    /\ lastFresh' = IF src = "same" THEN lastFresh ELSE src = "fresh" /\ ~gap
    /\ IF events \/ dispatch \/ storageErr \/ checkpoint
       THEN IF saveOk
            THEN /\ mem' = j
                 /\ Persist(j, resolved)
                 /\ storageErr' = FALSE
                 /\ faults' = faults
                 /\ phase' = IF dispatch THEN "sending" ELSE "idle"
                 /\ inflight' = IF dispatch THEN outbox ELSE << >>
            ELSE \* a failed save restores notification_retry_at and returns nothing
                 /\ mem' = [j EXCEPT !.retry = mem.retry]
                 /\ storageErr' = TRUE
                 /\ faults' = faults + 1
                 /\ UNCHANGED <<disk, durable, savedResolvedAt, phase, inflight>>
       ELSE /\ mem' = j
            /\ UNCHANGED <<disk, durable, savedResolvedAt, storageErr, faults, phase, inflight>>
    /\ UNCHANGED <<truth, epoch, restarts, pauses, accepted, lostAcks, badReplay>>

Observe == \E src \in {"fresh", "same", "none"}, gap, expire, due, saveOk, checkpoint \in BOOLEAN :
               Round(src, gap, expire, due, saveOk, checkpoint)

\* A round with a fresh read and no gap, a working disk, an ended pause and a due retry.
GoodRound == Round("fresh", FALSE, mem.muted, mem.retry, TRUE, TRUE)

Ghosts == <<truth, epoch, renotified, mutedQueue, staleClear, resolvedAt, lastFresh>>

\* send_alerts: the native API accepts the batch. The OS may or may not display it.
SendAccepted ==
    /\ phase = "sending"
    /\ accepted' = accepted \cup Range(inflight)
    /\ badReplay' = (badReplay \/ \E r \in Range(inflight) : r \in accepted /\ r.id \notin lostAcks)
    \* each lost acknowledgement allows one replay
    /\ lostAcks' = lostAcks \ Ids(inflight)
    /\ phase' = "accepted"
    /\ UNCHANGED <<mem, disk, durable, savedResolvedAt, storageErr, inflight, restarts, faults,
                   pauses>>
    /\ UNCHANGED Ghosts

\* send_alerts fails and nothing shows. The requests stay queued, and the retry throttle set
\* before dispatch lets a later round send them again.
SendRejected ==
    /\ phase = "sending"
    /\ phase' = "idle"
    /\ inflight' = << >>
    /\ UNCHANGED <<mem, disk, durable, savedResolvedAt, storageErr, restarts, faults, pauses,
                   accepted, lostAcks, badReplay>>
    /\ UNCHANGED Ghosts

\* acknowledge_notifications: drop the accepted requests and save. A failed save restores the
\* journal, so the requests stay queued and a later round sends them again.
Ack ==
    /\ phase = "accepted"
    /\ LET ids == Ids(inflight)
           kept == SelectSeq(mem.outbox, LAMBDA r : r.id \notin ids)
           j == [mem EXCEPT !.outbox = kept, !.retry = IF kept = << >> THEN FALSE ELSE mem.retry]
       IN \/ /\ mem' = j
             /\ Persist(j, resolvedAt)
             /\ storageErr' = FALSE
             /\ UNCHANGED <<faults, lostAcks>>
          \/ /\ faults < MaxFaults
             /\ faults' = faults + 1
             /\ storageErr' = TRUE
             /\ lostAcks' = lostAcks \cup ids
             /\ UNCHANGED <<mem, disk, durable, savedResolvedAt>>
    /\ phase' = "idle"
    /\ inflight' = << >>
    /\ UNCHANGED <<restarts, pauses, accepted, badReplay>>
    /\ UNCHANGED Ghosts

\* The app quits or crashes at any point and starts again: MonitorStore::load reads the saved
\* journal. A batch the OS accepted whose acknowledgement was not saved is still queued.
Restart ==
    /\ restarts < MaxRestarts
    /\ restarts' = restarts + 1
    /\ mem' = IF Bug = "forget-announced" THEN [disk EXCEPT !.announced = FALSE] ELSE disk
    /\ storageErr' = FALSE
    /\ phase' = "idle"
    /\ inflight' = << >>
    /\ lostAcks' = IF phase = "accepted" THEN lostAcks \cup Ids(inflight) ELSE lostAcks
    /\ resolvedAt' = savedResolvedAt
    /\ UNCHANGED <<disk, durable, savedResolvedAt, faults, pauses, accepted, badReplay>>
    /\ UNCHANGED <<truth, epoch, renotified, mutedQueue, staleClear, lastFresh>>

\* MonitorStore::maintenance from the user's Pause or Resume, while the poller may be anywhere
\* in a delivery. Pausing drops this machine's queued requests except the announcement of its
\* open alert, which waits for the pause to end. A failed save changes nothing.
SetMaintenance(on) ==
    /\ mem.muted # on
    /\ on => pauses < MaxPauses
    /\ pauses' = IF on THEN pauses + 1 ELSE pauses
    /\ LET j == IF on THEN [mem EXCEPT !.muted = TRUE, !.outbox = Held(mem),
                                   !.retry = Held(mem) # << >> /\ mem.retry]
                      ELSE [mem EXCEPT !.muted = FALSE]
       IN \/ /\ mem' = j
             /\ Persist(j, resolvedAt)
             /\ storageErr' = FALSE
             /\ faults' = faults
          \/ /\ faults < MaxFaults
             /\ faults' = faults + 1
             /\ storageErr' = TRUE
             /\ UNCHANGED <<mem, disk, durable, savedResolvedAt>>
    /\ UNCHANGED <<phase, inflight, restarts, accepted, lostAcks, badReplay>>
    /\ UNCHANGED Ghosts

\* The world changes. Entering "fail" starts a new incident.
Flip ==
    \E v \in Truths \ {truth} :
        /\ v = "fail" => epoch < MaxEpoch
        /\ truth' = v
        /\ epoch' = IF v = "fail" THEN epoch + 1 ELSE epoch
        /\ UNCHANGED <<mem, disk, storageErr, phase, inflight, restarts, faults, pauses, accepted,
                       lostAcks, badReplay, durable, renotified, mutedQueue, staleClear,
                       resolvedAt, savedResolvedAt, lastFresh>>

Next ==
    \/ Observe
    \/ SendAccepted \/ SendRejected \/ Ack
    \/ Restart
    \/ SetMaintenance(TRUE) \/ SetMaintenance(FALSE)
    \/ Flip

Spec == Init /\ [][Next]_vars

\* Good rounds keep coming, and a delivery in progress finishes.
FairSpec == Spec /\ SF_vars(GoodRound) /\ SF_vars(SendAccepted) /\ WF_vars(Ack)

\* ---------------------------------------------------------------------------------------------
\* Safety

\* One incident, one notification: the notification API never accepts two different "this is
\* wrong" requests for one incident. A raise outside maintenance or one "still ... after maintenance", never both.
OneNotificationPerIncident ==
    \A e \in 1..MaxEpoch : Cardinality({r.id : r \in {x \in accepted : x.epoch = e /\ x.type \in RaiseTypes}}) <= 1

\* After an alert resolves, nothing raises it again until the condition fails again.
NoRenotifyWithoutNewFailure == ~renotified

\* Only a fresh "online" or fresh "12% or more free" read clears an alert. A stale or missing
\* read, a round with no newer read, or a reading between 10 and 12% never does.
StaleNeverResolves == ~staleClear

\* Maintenance silences delivery: nothing is queued or dispatched while the machine is paused ...
MaintenanceSuppressesDelivery == ~mutedQueue

\* ... but not the alert: a clock that reached the threshold has raised its alert, paused or not.
MaintenanceKeepsAlert == mem.since = Due => mem.active

\* A restart works from the saved journal, so it never queues a second request for an incident
\* whose request already reached disk.
NoDuplicateAfterRestart ==
    \A e \in 1..MaxEpoch : Cardinality({r \in durable : r.epoch = e}) <= 1

\* Delivery is at least once: the API accepts a request it already accepted again only once per
\* lost acknowledgement (a restart, or a failed save, after it accepted the request). Calls the
\* API refuses in between are not counted: the app keeps asking until one is accepted.
ReplayOnlyAfterLostAck == ~badReplay

\* ---------------------------------------------------------------------------------------------
\* Liveness

\* A condition that keeps failing, read fresh with no gaps (rounds that find no newer read in
\* between keep the reads fresh), raises its alert and keeps it raised.
KeepsFailingRaises == (<>[](truth = "fail" /\ lastFresh)) => <>[](mem.active)

\* ... and the user is told about it, once the machine is not paused: from some point on, the API
\* has accepted a raise-type request made after the alert last cleared. (One open alert can span several failures when no
\* fresh read saw the recovery between them, so the epoch alone does not name it.)
KeepsFailingIsAnnounced ==
    (<>[](truth = "fail" /\ lastFresh /\ ~mem.muted))
        => <>[](\E r \in accepted : r.type \in RaiseTypes /\ (resolvedAt = NotYet \/ r.epoch > resolvedAt))

====
