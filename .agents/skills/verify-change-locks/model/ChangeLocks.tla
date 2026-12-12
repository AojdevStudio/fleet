---- MODULE ChangeLocks ----
\* Formal model of fleet-change and app-update serialization for one macOS user account
\* on one machine, including worker-side mutation locking when a local SSH supervisor
\* disconnects or times out while the remote worker mutation keeps running.
\*
\* Covered code:
\*   - crates/fleet/src/engine_desired.rs:
\*       ChangeLock, Engine::desired_execute, Engine::hold_changes_for_update,
\*       Engine::take_change_lock, Engine::take_review, Engine::spawn_change
\*   - crates/fleet/src/desired/mod.rs:
\*       real_boundaries_with_lock
\*   - crates/fleet/src/desired/process.rs:
\*       LockedSubprocessRunner::run (Perl supervisor in process_group(0) holds inherited
\*       change.lock fd >= 3 and marks it CLOEXEC before fork/exec so neither ssh nor any
\*       background descendant can retain it past supervisor exit; reports exec failures
\*       over an O_CLOEXEC pipe; enforces the command deadline internally via
\*       `kill("KILL", -$$)` — verified by runtime tests in process.rs, not TLA+ liveness)
\*   - crates/fleet/src/desired/remote/scripts.rs &
\*     crates/fleet/scripts/{run-as-root,worker-install,worker-retire}.sh:
\*       POSIX_MUTATION_LOCK_SH / WINDOWS_MUTATION_LOCK_PS1 (one host-managed worker
\*       mutation.lock: `/run/lock/runner-fleet-mutation.lock` or `/run/...` on Linux —
\*       not polyinstantiated by pam_namespace, provisioned via administrator-controlled
\*       `/etc/tmpfiles.d/runner-fleet.conf` and `run_as_root systemd-tmpfiles --create` (never `/bin/sh`, `touch`, or `chmod`) — and `/tmp/runner-fleet-mutation.lock` on macOS, created atomically
\*       with mode 0644 and opened read-only across users; `$env:ProgramData\runner-fleet\mutation.lock`
\*       on Windows; traps HUP so SSH hangup keeps fd 9 held until the foreground mutation
\*       finishes; `_rf_run` clears `_rf_pending_sig` before enabling deferral across child
\*       launch + PID capture and stops child groups before releasing fd 9; `_rf_run_elevated`
\*       runs sudo in the foreground with TERM/INT deferred so Bash waits until sudo exits
\*       (without SIGKILL, `kill -0`, or `wait` spin) before replaying cancellation)
\*   - src-tauri/src/commands.rs:
\*       commands::desired_execute, commands::install_app_update
\*   - src-tauri/src/app_update.rs:
\*       app_update::install (lock.share() on stdin, process_group(0))
\*   - src-tauri/src/app_update.sh:
\*       git fetch/checkout/clean -> exec sh scripts/install-app.sh (keeps stdin fd 0)
\*   - src-tauri/src/lib.rs:
\*       Tauri app lifecycle (macOS quit cannot be vetoed by tao 0.37)
\*   - scripts/install-app.sh:
\*       Single /bin/sh process holds canonical change.lock on fd 8 (reusing verified stdin
\*       fd 0 or locking canonical path) and per-DEST_DIR .$APP.install-lock on fd 9 directly
\*       for the entire install body; `run_unlocked` / `run_unlocked_capture` wrap foreground
\*       steps in `_run_step_perl` keeping fd 8 & fd 9 open with FD_CLOEXEC set before
\*       fork/exec (so SIGKILL to `/bin/sh` mid-staging keeps locks until the foreground
\*       command exits, while detached helpers never inherit either lock), clear `deferred_sig`
\*       before enabling `defer_sig=1`, clean up the foreground process group if the supervisor
\*       exits abnormally (`rc > 128`) before releasing locks, and stop descendants across
\*       process-tree BFS, marker stdin/fd 7 (`lsof`), and env token (`ps eww`); defers signals
\*       across the two swap renames while `run_swap_cmd` ignores INT/TERM/HUP and preserves
\*       `.previous` when the destination bundle is missing.

EXTENDS Naturals, FiniteSets

CONSTANTS
    Apps,           \* e.g. {"app1", "app2"} — app copies / restarted instances on this machine
    SshSlots,       \* e.g. {"s1", "s2"} — local LockedSubprocessRunner Perl+ssh + remote worker slots
    UpdSlots,       \* e.g. {"u1", "u2"} — in-app update child processes (app_update.sh -> install-app.sh)
    TermSlots,      \* e.g. {"t1", "t2"} — direct Terminal runs of scripts/install-app.sh
    InstallDirs,    \* e.g. {"d1", "d2"} — target INSTALL_DIR folders on this machine
    AppDir          \* Function [Apps -> InstallDirs] — folder each app copy runs from

ASSUME
    /\ IsFiniteSet(Apps) /\ Apps /= {}
    /\ IsFiniteSet(SshSlots) /\ SshSlots /= {}
    /\ IsFiniteSet(UpdSlots) /\ UpdSlots /= {}
    /\ IsFiniteSet(TermSlots)
    /\ IsFiniteSet(InstallDirs) /\ InstallDirs /= {}

VARIABLES
    appState,           \* [Apps -> {"stopped", "idle", "rechecking", "change_running",
                        \*           "change_finishing", "update_pre_spawn", "update_waiting"}]
    sshState,           \* [SshSlots -> {"none", "running"}] — local Perl supervisor + ssh transport
    sshParent,          \* [SshSlots -> Apps \cup {"detached"}]
    workerState,        \* [SshSlots -> {"none", "running"}] — remote worker mutation holding mutation.lock
    updState,           \* [UpdSlots -> {"none", "fetching", "installing", "relaunching"}]
    updDir,             \* [UpdSlots -> InstallDirs]
    updParent,          \* [UpdSlots -> Apps \cup {"detached"}]
    termState,          \* [TermSlots -> {"idle", "locking_dir", "installing"}]
    termDir,            \* [TermSlots -> InstallDirs]
    changeLockHolders,  \* SUBSET (({"app"} \X Apps) \cup ({"ssh"} \X SshSlots)
                        \*         \cup ({"upd"} \X UpdSlots) \cup ({"term"} \X TermSlots))
                        \*   Models flock(2) open-file-description refcount on canonical change.lock.
    installLockHolders, \* [InstallDirs -> SUBSET (({"upd"} \X UpdSlots) \cup ({"term"} \X TermSlots))]
                        \*   Models per-DEST_DIR .$APP.install-lock.
    workerLockHolders   \* SUBSET ({"worker"} \X SshSlots)
                        \*   Models worker-side mutation.lock held by the remote worker process.

vars == <<appState, sshState, sshParent, workerState, updState, updDir, updParent,
          termState, termDir, changeLockHolders, installLockHolders, workerLockHolders>>

\* ---------------------------------------------------------------------------
\* Helpers
\* ---------------------------------------------------------------------------

ChangeLockFree == changeLockHolders = {}
InstallLockFree(d) == installLockHolders[d] = {}
WorkerLockFree == workerLockHolders = {}

\* Active remote fleet-change mutations currently executing on the worker machine.
ActiveWorkerMutations ==
    Cardinality({s \in SshSlots : workerState[s] = "running"})

\* Active local SSH supervisors currently running a fleet change from this machine.
ActiveLocalChanges ==
    Cardinality({s \in SshSlots : sshState[s] = "running"})

\* Active app installs (scripts/install-app.sh after acquiring both change.lock and its
\* folder install-lock: building, staging, quitting the app, swapping the bundle, relaunching).
ActiveAppUpdates ==
    Cardinality({u \in UpdSlots : updState[u] \in {"installing", "relaunching"}})
    + Cardinality({t \in TermSlots : termState[t] = "installing"})

\* Active app installs targeting a specific DEST_DIR.
ActiveAppUpdatesInDir(d) ==
    Cardinality({u \in UpdSlots : updState[u] \in {"installing", "relaunching"} /\ updDir[u] = d})
    + Cardinality({t \in TermSlots : termState[t] = "installing" /\ termDir[t] = d})

\* Active in-app updates (from hold_changes_for_update until install-app.sh exits).
ActiveInAppUpdates ==
    Cardinality({a \in Apps : appState[a] = "update_pre_spawn"})
    + Cardinality({u \in UpdSlots : updState[u] /= "none"})

\* ---------------------------------------------------------------------------
\* Initial State
\* ---------------------------------------------------------------------------

Init ==
    /\ appState = [a \in Apps |-> IF a = CHOOSE x \in Apps : TRUE THEN "idle" ELSE "stopped"]
    /\ sshState = [s \in SshSlots |-> "none"]
    /\ sshParent = [s \in SshSlots |-> "detached"]
    /\ workerState = [s \in SshSlots |-> "none"]
    /\ updState = [u \in UpdSlots |-> "none"]
    /\ updDir = [u \in UpdSlots |-> CHOOSE d \in InstallDirs : TRUE]
    /\ updParent = [u \in UpdSlots |-> "detached"]
    /\ termState = [t \in TermSlots |-> "idle"]
    /\ termDir = [t \in TermSlots |-> CHOOSE d \in InstallDirs : TRUE]
    /\ changeLockHolders = {}
    /\ installLockHolders = [d \in InstallDirs |-> {}]
    /\ workerLockHolders = {}

\* ---------------------------------------------------------------------------
\* App Lifecycle (Launch / Restart / Quit)
\* ---------------------------------------------------------------------------

\* A stopped copy of Runner Dashboard starts (user launch, second copy, or relaunch).
AppStart(a) ==
    /\ appState[a] = "stopped"
    /\ appState' = [appState EXCEPT ![a] = "idle"]
    /\ UNCHANGED <<sshState, sshParent, workerState, updState, updDir, updParent,
                   termState, termDir, changeLockHolders, installLockHolders, workerLockHolders>>

\* An app quits (user Cmd+Q, crash, or osascript quit from scripts/install-app.sh).
\* - OS closes the app's fd to change.lock, removing <<"app", a>> from changeLockHolders.
\* - If a fleet change was running ("change_running"), LockedSubprocessRunner's Perl
\*   supervisor holds its own inherited fd >= 3 (<<"ssh", s>>) in changeLockHolders and keeps
\*   running detached until ssh finishes or its monotonic deadline fires.
\* - If an in-app update child was spawned ("update_waiting"), that child holds its own
\*   inherited fd 0 (<<"upd", u>>) in changeLockHolders and keeps running detached.
AppQuit(a) ==
    /\ appState[a] /= "stopped"
    /\ appState' = [appState EXCEPT ![a] = "stopped"]
    /\ changeLockHolders' = changeLockHolders \ {<<"app", a>>}
    /\ sshParent' = [s \in SshSlots |-> IF sshParent[s] = a THEN "detached" ELSE sshParent[s]]
    /\ updParent' = [u \in UpdSlots |-> IF updParent[u] = a THEN "detached" ELSE updParent[u]]
    /\ UNCHANGED <<sshState, workerState, updState, updDir, termState, termDir,
                   installLockHolders, workerLockHolders>>

\* A detached LockedSubprocessRunner Perl supervisor finishes cleanly along with its worker:
\* both local change.lock and remote worker mutation.lock are released.
DetachedSshAndWorkerFinish(s) ==
    /\ sshState[s] = "running"
    /\ sshParent[s] = "detached"
    /\ workerState[s] = "running"
    /\ sshState' = [sshState EXCEPT ![s] = "none"]
    /\ workerState' = [workerState EXCEPT ![s] = "none"]
    /\ changeLockHolders' = changeLockHolders \ {<<"ssh", s>>}
    /\ workerLockHolders' = workerLockHolders \ {<<"worker", s>>}
    /\ UNCHANGED <<appState, sshParent, updState, updDir, updParent,
                   termState, termDir, installLockHolders>>

\* Local SSH supervisor times out or disconnects (whether app is alive or detached),
\* releasing local change.lock WHILE the remote worker mutation survives on the worker host
\* and keeps holding worker-side mutation.lock (Pullfrog transport-loss scenario).
LocalSshDisconnectsWorkerSurvives(s) ==
    /\ sshState[s] = "running"
    /\ workerState[s] = "running"
    /\ sshState' = [sshState EXCEPT ![s] = "none"]
    /\ sshParent' = [sshParent EXCEPT ![s] = "detached"]
    /\ IF sshParent[s] /= "detached" /\ appState[sshParent[s]] = "change_running"
       THEN /\ appState' = [appState EXCEPT ![sshParent[s]] = "change_finishing"]
            /\ changeLockHolders' = changeLockHolders \ {<<"ssh", s>>, <<"app", sshParent[s]>>}
       ELSE /\ UNCHANGED appState
            /\ changeLockHolders' = changeLockHolders \ {<<"ssh", s>>}
    /\ UNCHANGED <<workerState, updState, updDir, updParent,
                   termState, termDir, installLockHolders, workerLockHolders>>

\* A surviving remote worker mutation finishes after local SSH disconnected,
\* releasing worker-side mutation.lock.
SurvivingWorkerFinishes(s) ==
    /\ sshState[s] = "none"
    /\ workerState[s] = "running"
    /\ workerState' = [workerState EXCEPT ![s] = "none"]
    /\ workerLockHolders' = workerLockHolders \ {<<"worker", s>>}
    /\ UNCHANGED <<appState, sshState, sshParent, updState, updDir, updParent,
                   termState, termDir, changeLockHolders, installLockHolders>>

\* ---------------------------------------------------------------------------
\* Fleet Changes (crates/fleet/src/engine_desired.rs + process.rs + remote/scripts.rs)
\* ---------------------------------------------------------------------------

\* desired_execute: take_change_lock() succeeds -> lock.share() -> take_review() -> recheck.
FleetChangeBegin(a) ==
    /\ appState[a] = "idle"
    /\ ChangeLockFree
    /\ appState' = [appState EXCEPT ![a] = "rechecking"]
    /\ changeLockHolders' = changeLockHolders \cup {<<"app", a>>}
    /\ UNCHANGED <<sshState, sshParent, workerState, updState, updDir, updParent,
                   termState, termDir, installLockHolders, workerLockHolders>>

\* desired_execute: recheck fails or is cancelled -> lock drops cleanly.
FleetChangeRecheckFail(a) ==
    /\ appState[a] = "rechecking"
    /\ appState' = [appState EXCEPT ![a] = "idle"]
    /\ changeLockHolders' = changeLockHolders \ {<<"app", a>>}
    /\ UNCHANGED <<sshState, sshParent, workerState, updState, updDir, updParent,
                   termState, termDir, installLockHolders, workerLockHolders>>

\* desired_execute -> spawn_change -> LockedSubprocessRunner::run -> remote mutation.lock:
\* When worker mutation.lock is free, local Perl supervisor holds change.lock and remote
\* worker acquires mutation.lock to mutate the host.
FleetChangeStartRemote(a, s) ==
    /\ appState[a] = "rechecking"
    /\ sshState[s] = "none"
    /\ workerState[s] = "none"
    /\ WorkerLockFree
    /\ appState' = [appState EXCEPT ![a] = "change_running"]
    /\ sshState' = [sshState EXCEPT ![s] = "running"]
    /\ sshParent' = [sshParent EXCEPT ![s] = a]
    /\ workerState' = [workerState EXCEPT ![s] = "running"]
    /\ changeLockHolders' = changeLockHolders \cup {<<"ssh", s>>}
    /\ workerLockHolders' = workerLockHolders \cup {<<"worker", s>>}
    /\ UNCHANGED <<updState, updDir, updParent, termState, termDir, installLockHolders>>

\* desired_execute -> spawn_change -> remote worker mutation.lock BUSY (previous disconnected
\* worker is still mutating): remote script exits 75 immediately without mutating, local
\* supervisor exits, drop(lock) releases change.lock, and app records failure.
FleetChangeBlockedByWorkerLock(a) ==
    /\ appState[a] = "rechecking"
    /\ ~WorkerLockFree
    /\ appState' = [appState EXCEPT ![a] = "change_finishing"]
    /\ changeLockHolders' = changeLockHolders \ {<<"app", a>>}
    /\ UNCHANGED <<sshState, sshParent, workerState, updState, updDir, updParent,
                   termState, termDir, installLockHolders, workerLockHolders>>

\* spawn_change normal completion: remote worker and local Perl supervisor both finish ->
\* drop(lock) releases change.lock and remote worker releases mutation.lock.
FleetChangeRemoteDoneDropLock(a, s) ==
    /\ appState[a] = "change_running"
    /\ sshState[s] = "running"
    /\ sshParent[s] = a
    /\ workerState[s] = "running"
    /\ appState' = [appState EXCEPT ![a] = "change_finishing"]
    /\ sshState' = [sshState EXCEPT ![s] = "none"]
    /\ sshParent' = [sshParent EXCEPT ![s] = "detached"]
    /\ workerState' = [workerState EXCEPT ![s] = "none"]
    /\ changeLockHolders' = changeLockHolders \ {<<"app", a>>, <<"ssh", s>>}
    /\ workerLockHolders' = workerLockHolders \ {<<"worker", s>>}
    /\ UNCHANGED <<updState, updDir, updParent, termState, termDir, installLockHolders>>

\* spawn_change: updates store.operation from Running to Succeeded/Failed -> app returns to idle.
FleetChangeRecordDone(a) ==
    /\ appState[a] = "change_finishing"
    /\ appState' = [appState EXCEPT ![a] = "idle"]
    /\ UNCHANGED <<sshState, sshParent, workerState, updState, updDir, updParent,
                   termState, termDir, changeLockHolders, installLockHolders, workerLockHolders>>

\* ---------------------------------------------------------------------------
\* In-App Update (commands::install_app_update, app_update::install, app_update.sh, install-app.sh)
\* ---------------------------------------------------------------------------

\* install_app_update: hold_changes_for_update() acquires canonical change.lock.
AppUpdateBegin(a) ==
    /\ appState[a] = "idle"
    /\ ChangeLockFree
    /\ appState' = [appState EXCEPT ![a] = "update_pre_spawn"]
    /\ changeLockHolders' = changeLockHolders \cup {<<"app", a>>}
    /\ UNCHANGED <<sshState, sshParent, workerState, updState, updDir, updParent,
                   termState, termDir, installLockHolders, workerLockHolders>>

\* app_update::install fails before spawning /bin/sh: lock drops cleanly, UI allows retry.
AppUpdateFailBeforeSpawn(a) ==
    /\ appState[a] = "update_pre_spawn"
    /\ appState' = [appState EXCEPT ![a] = "idle"]
    /\ changeLockHolders' = changeLockHolders \ {<<"app", a>>}
    /\ UNCHANGED <<sshState, sshParent, workerState, updState, updDir, updParent,
                   termState, termDir, installLockHolders, workerLockHolders>>

\* app_update::install: spawns /bin/sh -c UPDATE_SCRIPT with .stdin(lock.share()?) and
\* .process_group(0). Child u shares canonical change.lock with app a.
AppUpdateSpawnScript(a, u) ==
    /\ appState[a] = "update_pre_spawn"
    /\ updState[u] = "none"
    /\ appState' = [appState EXCEPT ![a] = "update_waiting"]
    /\ updState' = [updState EXCEPT ![u] = "fetching"]
    /\ updDir' = [updDir EXCEPT ![u] = AppDir[a]]
    /\ updParent' = [updParent EXCEPT ![u] = a]
    /\ changeLockHolders' = changeLockHolders \cup {<<"upd", u>>}
    /\ UNCHANGED <<sshState, sshParent, workerState, termState, termDir,
                   installLockHolders, workerLockHolders>>

\* app_update.sh fails during git fetch/checkout/clean (or install-app.sh hits busy install-lock):
\* child exits, releases its change.lock fd. If parent app is still waiting, parent returns & drops lock.
AppUpdateFetchOrLockFail(u) ==
    /\ updState[u] = "fetching"
    /\ updState' = [updState EXCEPT ![u] = "none"]
    /\ updParent' = [updParent EXCEPT ![u] = "detached"]
    /\ IF updParent[u] /= "detached" /\ appState[updParent[u]] = "update_waiting"
       THEN /\ appState' = [appState EXCEPT ![updParent[u]] = "idle"]
            /\ changeLockHolders' = changeLockHolders \ {<<"upd", u>>, <<"app", updParent[u]>>}
       ELSE /\ UNCHANGED appState
            /\ changeLockHolders' = changeLockHolders \ {<<"upd", u>>}
    /\ UNCHANGED <<sshState, sshParent, workerState, updDir, termState, termDir,
                   installLockHolders, workerLockHolders>>

\* app_update.sh -> exec sh scripts/install-app.sh:
\* Shell verifies inherited canonical change.lock on fd 0 via stat+flock, dups it to fd 8
\* (stdin -> /dev/null), locks per-DEST_DIR .$APP.install-lock on fd 9, and runs the install
\* body in the same shell process (closing fd 8 & 9 in run_unlocked children).
AppUpdateAcquireInstallLock(u) ==
    /\ updState[u] = "fetching"
    /\ InstallLockFree(updDir[u])
    /\ updState' = [updState EXCEPT ![u] = "installing"]
    /\ installLockHolders' = [installLockHolders EXCEPT ![updDir[u]] = @ \cup {<<"upd", u>>}]
    /\ UNCHANGED <<appState, sshState, sshParent, workerState, updDir, updParent,
                   termState, termDir, changeLockHolders, workerLockHolders>>

\* scripts/install-app.sh (running under in-app update u):
\* osascript quits a running app copy before swapping the bundle.
AppUpdateQuitsApp(u, a) ==
    /\ updState[u] = "installing"
    /\ appState[a] /= "stopped"
    /\ appState' = [appState EXCEPT ![a] = "stopped"]
    /\ changeLockHolders' = changeLockHolders \ {<<"app", a>>}
    /\ sshParent' = [s \in SshSlots |-> IF sshParent[s] = a THEN "detached" ELSE sshParent[s]]
    /\ updParent' = [x \in UpdSlots |-> IF updParent[x] = a THEN "detached" ELSE updParent[x]]
    /\ UNCHANGED <<sshState, workerState, updState, updDir, termState, termDir,
                   installLockHolders, workerLockHolders>>

\* scripts/install-app.sh: swap finished, RELAUNCH=1 opens the installed app via run_unlocked
\* BEFORE the installer shell exits (u still holds fd 8 change.lock and fd 9 install-lock).
AppUpdateRelaunch(u, a) ==
    /\ updState[u] = "installing"
    /\ appState[a] = "stopped"
    /\ AppDir[a] = updDir[u]
    /\ updState' = [updState EXCEPT ![u] = "relaunching"]
    /\ appState' = [appState EXCEPT ![a] = "idle"]
    /\ UNCHANGED <<sshState, sshParent, workerState, updDir, updParent,
                   termState, termDir, changeLockHolders, installLockHolders, workerLockHolders>>

\* scripts/install-app.sh exits (build failure even with surviving build helper, SIGTERM after
\* reaping active child group, swap failure, or after relaunch): closes fd 8 & fd 9 cleanly.
AppUpdateInstallerExit(u) ==
    /\ updState[u] \in {"installing", "relaunching"}
    /\ updState' = [updState EXCEPT ![u] = "none"]
    /\ updParent' = [updParent EXCEPT ![u] = "detached"]
    /\ installLockHolders' = [installLockHolders EXCEPT ![updDir[u]] = @ \ {<<"upd", u>>}]
    /\ IF updParent[u] /= "detached" /\ appState[updParent[u]] = "update_waiting"
       THEN /\ appState' = [appState EXCEPT ![updParent[u]] = "idle"]
            /\ changeLockHolders' = changeLockHolders \ {<<"upd", u>>, <<"app", updParent[u]>>}
       ELSE /\ UNCHANGED appState
            /\ changeLockHolders' = changeLockHolders \ {<<"upd", u>>}
    /\ UNCHANGED <<sshState, sshParent, workerState, updDir, termState, termDir, workerLockHolders>>

\* ---------------------------------------------------------------------------
\* Direct Terminal Install (sh scripts/install-app.sh)
\* ---------------------------------------------------------------------------

\* scripts/install-app.sh invoked from Terminal into folder d:
\* Step 1: Shell acquires canonical change.lock on fd 8.
TerminalInstallAcquireChangeLock(t, d) ==
    /\ termState[t] = "idle"
    /\ ChangeLockFree
    /\ termState' = [termState EXCEPT ![t] = "locking_dir"]
    /\ termDir' = [termDir EXCEPT ![t] = d]
    /\ changeLockHolders' = changeLockHolders \cup {<<"term", t>>}
    /\ UNCHANGED <<appState, sshState, sshParent, workerState, updState, updDir, updParent,
                   installLockHolders, workerLockHolders>>

\* scripts/install-app.sh Step 2a: folder install-lock is busy (or script killed before fd 9 lock):
\* exits immediately, releasing canonical change.lock.
TerminalInstallDirLockFail(t) ==
    /\ termState[t] = "locking_dir"
    /\ termState' = [termState EXCEPT ![t] = "idle"]
    /\ changeLockHolders' = changeLockHolders \ {<<"term", t>>}
    /\ UNCHANGED <<appState, sshState, sshParent, workerState, updState, updDir, updParent,
                   termDir, installLockHolders, workerLockHolders>>

\* scripts/install-app.sh Step 2b: Shell acquires per-DEST_DIR .$APP.install-lock on fd 9
\* while holding canonical change.lock on fd 8, and runs the install body in the same shell.
TerminalInstallAcquireDirLock(t) ==
    /\ termState[t] = "locking_dir"
    /\ InstallLockFree(termDir[t])
    /\ termState' = [termState EXCEPT ![t] = "installing"]
    /\ installLockHolders' = [installLockHolders EXCEPT ![termDir[t]] = @ \cup {<<"term", t>>}]
    /\ UNCHANGED <<appState, sshState, sshParent, workerState, updState, updDir, updParent,
                   termDir, changeLockHolders, workerLockHolders>>

\* scripts/install-app.sh invoked from Terminal:
\* sends osascript quit to running Runner Dashboard app before swapping bundle.
TerminalInstallQuitsApp(t, a) ==
    /\ termState[t] = "installing"
    /\ appState[a] /= "stopped"
    /\ appState' = [appState EXCEPT ![a] = "stopped"]
    /\ changeLockHolders' = changeLockHolders \ {<<"app", a>>}
    /\ sshParent' = [s \in SshSlots |-> IF sshParent[s] = a THEN "detached" ELSE sshParent[s]]
    /\ updParent' = [u \in UpdSlots |-> IF updParent[u] = a THEN "detached" ELSE updParent[u]]
    /\ UNCHANGED <<sshState, workerState, updState, updDir, termState, termDir,
                   installLockHolders, workerLockHolders>>

\* Terminal scripts/install-app.sh exits (even if a build helper survives, or after SIGTERM
\* reaps the active child group): closes fd 8 & fd 9 cleanly.
TerminalInstallExit(t) ==
    /\ termState[t] = "installing"
    /\ termState' = [termState EXCEPT ![t] = "idle"]
    /\ changeLockHolders' = changeLockHolders \ {<<"term", t>>}
    /\ installLockHolders' = [installLockHolders EXCEPT ![termDir[t]] = @ \ {<<"term", t>>}]
    /\ UNCHANGED <<appState, sshState, sshParent, workerState, updState, updDir, updParent,
                   termDir, workerLockHolders>>

\* ---------------------------------------------------------------------------
\* Next-State Relation (named disjunctions for TLC / /statechart traces)
\* ---------------------------------------------------------------------------

Next ==
    \/ \E a \in Apps : AppStart(a)
    \/ \E a \in Apps : AppQuit(a)
    \/ \E s \in SshSlots : DetachedSshAndWorkerFinish(s)
    \/ \E s \in SshSlots : LocalSshDisconnectsWorkerSurvives(s)
    \/ \E s \in SshSlots : SurvivingWorkerFinishes(s)
    \/ \E a \in Apps : FleetChangeBegin(a)
    \/ \E a \in Apps : FleetChangeRecheckFail(a)
    \/ \E a \in Apps, s \in SshSlots : FleetChangeStartRemote(a, s)
    \/ \E a \in Apps : FleetChangeBlockedByWorkerLock(a)
    \/ \E a \in Apps, s \in SshSlots : FleetChangeRemoteDoneDropLock(a, s)
    \/ \E a \in Apps : FleetChangeRecordDone(a)
    \/ \E a \in Apps : AppUpdateBegin(a)
    \/ \E a \in Apps : AppUpdateFailBeforeSpawn(a)
    \/ \E a \in Apps, u \in UpdSlots : AppUpdateSpawnScript(a, u)
    \/ \E u \in UpdSlots : AppUpdateFetchOrLockFail(u)
    \/ \E u \in UpdSlots : AppUpdateAcquireInstallLock(u)
    \/ \E u \in UpdSlots, a \in Apps : AppUpdateQuitsApp(u, a)
    \/ \E u \in UpdSlots, a \in Apps : AppUpdateRelaunch(u, a)
    \/ \E u \in UpdSlots : AppUpdateInstallerExit(u)
    \/ \E t \in TermSlots, d \in InstallDirs : TerminalInstallAcquireChangeLock(t, d)
    \/ \E t \in TermSlots : TerminalInstallDirLockFail(t)
    \/ \E t \in TermSlots : TerminalInstallAcquireDirLock(t)
    \/ \E t \in TermSlots, a \in Apps : TerminalInstallQuitsApp(t, a)
    \/ \E t \in TermSlots : TerminalInstallExit(t)

Spec == Init /\ [][Next]_vars

\* ---------------------------------------------------------------------------
\* Invariants (Safety Properties)
\* ---------------------------------------------------------------------------

TypeOK ==
    /\ appState \in [Apps -> {"stopped", "idle", "rechecking", "change_running",
                              "change_finishing", "update_pre_spawn", "update_waiting"}]
    /\ sshState \in [SshSlots -> {"none", "running"}]
    /\ sshParent \in [SshSlots -> Apps \cup {"detached"}]
    /\ workerState \in [SshSlots -> {"none", "running"}]
    /\ updState \in [UpdSlots -> {"none", "fetching", "installing", "relaunching"}]
    /\ updDir \in [UpdSlots -> InstallDirs]
    /\ updParent \in [UpdSlots -> Apps \cup {"detached"}]
    /\ termState \in [TermSlots -> {"idle", "locking_dir", "installing"}]
    /\ termDir \in [TermSlots -> InstallDirs]
    /\ changeLockHolders \subseteq (({"app"} \X Apps) \cup ({"ssh"} \X SshSlots)
                                    \cup ({"upd"} \X UpdSlots) \cup ({"term"} \X TermSlots))
    /\ \A d \in InstallDirs :
         installLockHolders[d] \subseteq (({"upd"} \X UpdSlots) \cup ({"term"} \X TermSlots))
    /\ workerLockHolders \subseteq ({"worker"} \X SshSlots)

\* Property 1: No two fleet changes mutate the worker machine at the same time — even when
\* a local SSH supervisor times out/disconnects while the first worker mutation keeps running.
NoOverlappingFleetChanges ==
    ActiveWorkerMutations <= 1

\* Property 2: No two app updates install at the same time for this user account.
NoOverlappingAppUpdates ==
    ActiveAppUpdates <= 1

\* Property 2b (folder-scoped): No two app updates install into the same folder at once.
NoOverlappingSameDirAppUpdates ==
    \A d \in InstallDirs : ActiveAppUpdatesInDir(d) <= 1

\* Property 2c (in-app update handoff): No two in-app updates overlap across app copies,
\* quits, restarts, or retries.
NoOverlappingInAppUpdates ==
    ActiveInAppUpdates <= 1

\* Property 3: No active local fleet-change command overlaps with an app update on this machine.
NoChangeAndUpdateOverlap ==
    ~(ActiveLocalChanges >= 1 /\ ActiveAppUpdates >= 1)

\* Property 4: No lock stays held when all processes that could hold it are gone/idle.
NoStuckLocks ==
    /\ ((\A a \in Apps : appState[a] \in {"stopped", "idle", "change_finishing"})
        /\ (\A s \in SshSlots : sshState[s] = "none")
        /\ (\A u \in UpdSlots : updState[u] = "none")
        /\ (\A t \in TermSlots : termState[t] = "idle"))
       => changeLockHolders = {}
    /\ \A d \in InstallDirs :
       ((\A u \in UpdSlots : updState[u] \notin {"installing", "relaunching"} \/ updDir[u] /= d)
        /\ (\A t \in TermSlots : termState[t] /= "installing" \/ termDir[t] /= d))
       => installLockHolders[d] = {}
    /\ (\A s \in SshSlots : workerState[s] = "none")
       => workerLockHolders = {}

\* Property 5: No two distinct app acquisitions of change.lock can coexist.
ChangeLockConsistent ==
    \A a1, a2 \in Apps :
        (<<"app", a1>> \in changeLockHolders /\ <<"app", a2>> \in changeLockHolders) => a1 = a2

====
