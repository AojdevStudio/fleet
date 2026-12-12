---
name: verify-change-locks
description: Formally verify that no two fleet changes or app updates overlap on the same machine across app quits, restarts, retries, change.lock, and the installer lock. Use whenever editing fleet change execution, change.lock, app_update, install-app.sh, SubprocessRunner process lifecycle, or Tauri app quit handling.
---

# Verify Change Locks

Checks the TLA+ model of Runner Dashboard's `change.lock` and per-folder `.Runner Dashboard.app.install-lock` serialization protocol using TLC (`tla2tools 1.7.4`).

- **Property:** For a given macOS user account on one machine, no two fleet changes may mutate a worker at the same time (even after a local SSH disconnect or timeout), no two app updates may run at the same time, and no active local fleet-change command and app update may run at the same time — even when Runner Dashboard quits, restarts, runs multiple copies, or retries after a failure — and neither lock may remain stuck after all holders exit (detached fleet-change supervisors enforce their own deadline).
- **Harm prevented:** Overlapping SSH fleet mutations corrupting a runner host, an installer quitting the app or swapping `/Applications/Runner Dashboard.app` out from under a running change or a second installer, or a stale lock permanently blocking changes and updates.

## Coverage record

**Synced commit:** `ca700636ef7215ba206ab2573164a4363cdcf886`

Check whether your change touches any of these files or symbols:

| File | Covered symbols / lines | What the model captures |
| --- | --- | --- |
| `crates/fleet/src/engine_desired.rs` | `ChangeLock`, `ChangeLock::path`, `ChangeLock::share`, `Engine::desired_execute`, `Engine::hold_changes_for_update`, `Engine::take_change_lock`, `Engine::take_review`, `Engine::spawn_change` | Acquiring `change.lock` (`flock` non-blocking) and cloning a shared handle before `take_review`, holding across `recheck().await` and `spawn_change`'s `run_blocking`, passing the shared lock to boundaries, dropping `lock` before updating `store.operation`, and releasing on error. |
| `crates/fleet/src/desired/mod.rs` | `real_boundaries_with_lock` | Wiring `LockedSubprocessRunner` into mutating fleet-change boundaries while read-only paths use `SubprocessRunner`. |
| `crates/fleet/src/desired/process.rs` | `LockedSubprocessRunner::run`, `LOCK_SUPERVISOR_PERL`, `run_subprocess` | Running fleet-change commands under a Perl supervisor in `process_group(0)` with `change.lock` duplicated to an fd >= 3 (`FD_CLOEXEC` cleared across `exec` of Perl, then re-marked `FD_CLOEXEC` before `fork`/`exec` of the child so descendants never inherit `change.lock`) and `exec` errors reported over an `O_CLOEXEC` pipe. Deadline enforcement (`kill("KILL", -$$)`) is covered by runtime tests in `process.rs`, not by TLA+ liveness. |
| `crates/fleet/src/desired/remote/scripts.rs` | `POSIX_MUTATION_LOCK_SH`, `WINDOWS_MUTATION_LOCK_PS1`, `worker_payload`, `service_script` | Acquiring one host-managed worker `mutation.lock` on fd 9 (`/run/lock/runner-fleet-mutation.lock` or `/run/...` on Linux — provisioned via administrator-controlled `/etc/tmpfiles.d/runner-fleet.conf` and `run_as_root systemd-tmpfiles --create`, never `/bin/sh -c`, `touch`, or `chmod` — and `/tmp/runner-fleet-mutation.lock` on macOS, created atomically with `0644` and opened read-only across users, rejecting symlinks; `$env:ProgramData\runner-fleet\mutation.lock` on Windows); ignoring `SIGHUP`; clearing `_rf_pending_sig` before deferring `TERM`/`INT` across child launch + PID capture in `_rf_run`; and running elevated `sudo` in the foreground with `TERM`/`INT` deferred in `_rf_run_elevated` so `mutation.lock` stays held until `sudo` exits and then releases promptly. |
| `crates/fleet/scripts/run-as-root.sh`, `worker-install.sh`, `worker-retire.sh` | `run_as_root`, service/config/download boundaries | Running `sudo` through `_rf_run_elevated` and `./svc.sh`, `./config.sh`, `curl`, and `tar` through `_rf_run` (closing fd 9 without leaving detached helpers holding `mutation.lock`, while keeping `SIGHUP`/`TERM`/`INT` lock lifetime protection intact). |
| `src-tauri/src/commands.rs` | `desired_execute`, `install_app_update` | Entry points acquiring `change.lock` via `Engine::desired_execute` and `Engine::hold_changes_for_update`. |
| `src-tauri/src/app_update.rs` | `install` | Sharing `change.lock` via `.stdin(lock.share()?)`, setting `process_group(0)`, and awaiting `.status().await`. |
| `src-tauri/src/app_update.sh` | Entire script | Fetching `main` into `$SOURCE`, then `exec sh scripts/install-app.sh` (keeping stdin fd 0 = `change.lock`). |
| `src-tauri/src/lib.rs` | `run` (Tauri `Builder`) | App quit behavior (`tao 0.37` cannot veto macOS quit; safety relies on child processes inheriting `change.lock` and workers holding `mutation.lock`). |
| `scripts/install-app.sh` | Shell lock acquisition (fd 8 / fd 9), `stop_active_children`, `cleanup_on_signal`, `_run_step_perl`, `run_unlocked`, `run_unlocked_capture`, `run_swap_cmd`, `RELAUNCH` | Always resolving canonical `change.lock` under `$HOME` (ignoring ambient `CHANGE_LOCK`), holding canonical `change.lock` on fd 8 and per-`$DEST_DIR` `.Runner Dashboard.app.install-lock` on fd 9 in `/bin/sh` and in `_run_step_perl` (marked `FD_CLOEXEC` before `fork`/`exec` so `SIGKILL` to `/bin/sh` mid-staging keeps both locks until the foreground step exits, while detached helpers never inherit either lock); clearing `deferred_sig` before enabling deferral; stopping the foreground process group on abnormal supervisor exit (`rc > 128`) before releasing locks; stopping descendants on `TERM`/`INT`/`HUP` via process-tree BFS, stdin/fd-7 marker (`lsof`), and env token (`ps eww`); deferring signals across swap renames while `run_swap_cmd` ignores `INT`/`TERM`/`HUP`; and preserving `.previous` when the destination bundle is missing. |

Check whether covered code drifted since the synced commit (including uncommitted edits):

```sh
git diff --stat ca700636ef7215ba206ab2573164a4363cdcf886 -- \
  crates/fleet/src/engine_desired.rs \
  crates/fleet/src/desired/mod.rs \
  crates/fleet/src/desired/process.rs \
  crates/fleet/src/desired/remote/scripts.rs \
  crates/fleet/scripts/run-as-root.sh \
  crates/fleet/scripts/worker-install.sh \
  crates/fleet/scripts/worker-retire.sh \
  src-tauri/src/commands.rs \
  src-tauri/src/app_update.rs \
  src-tauri/src/app_update.sh \
  src-tauri/src/lib.rs \
  scripts/install-app.sh
```

If that diff contains changes beyond what `.agents/skills/verify-change-locks/model/ChangeLocks.tla` describes, audit every changed line against the model **before** trusting the check result.

## Run the check

One command runs TLC (`tla2tools 1.7.4`) on deadlock freedom and every invariant individually. Set `TMPDIR` to a scratch directory on a mounted volume if your machine keeps agent scratch off the internal disk (`check.sh` passes `TMPDIR` straight to `mktemp -d`):

```sh
sh .agents/skills/verify-change-locks/scripts/check.sh
```

To check a single invariant quickly (for example `NoOverlappingFleetChanges`):

```sh
sh .agents/skills/verify-change-locks/scripts/check.sh NoOverlappingFleetChanges
```

### Read results with `/statechart`

Always read every result with the pstack `/statechart` skill against:

- Spec: `.agents/skills/verify-change-locks/model/ChangeLocksMC.tla`
- Config: `.agents/skills/verify-change-locks/model/ChangeLocksMC.cfg`
- View: `.agents/skills/verify-change-locks/model/ChangeLocks.view.mjs`

`/statechart` translates each invariant violation into its shortest plain-English path through states and draws a Mermaid statechart when the model passes within its state budget.

## Baseline (all 9 checks pass)

The model explores **5,488 distinct states** and **all 9 checks pass**:

- `NoOverlappingFleetChanges` — `LockedSubprocessRunner`'s Perl supervisor holds `change.lock` across app quits, and every remote mutation acquires worker-side `mutation.lock` on fd 9 (closed in external helpers) so a retry fails while a disconnected worker mutation still runs.
- `NoOverlappingAppUpdates` — both in-app updates and Terminal installs hold canonical `change.lock` on fd 8 directly in the installer shell (closing fd 8 & fd 9 in `run_unlocked` helpers and reaping active children on `TERM`/`INT`/`HUP`) before installing, even when targeting different `INSTALL_DIR`s.
- `NoChangeAndUpdateOverlap` — local fleet-change commands, in-app updates, and Terminal installs all serialize on canonical `change.lock`.
- `NoOverlappingSameDirAppUpdates` — per-folder `.Runner Dashboard.app.install-lock` serializes installs into the same folder within the model (and in `scripts/install-app.sh` also across macOS user accounts).
- `NoOverlappingInAppUpdates` — `change.lock` + `lock.share()` on stdin prevents two in-app updates from overlapping across app copies, quits, restarts, and retries.
- `NoStuckLocks`, `ChangeLockConsistent`, `TypeOK`, and `NoDeadlock` (safety only; detached deadline enforcement is covered by runtime tests in `crates/fleet/src/desired/process.rs`).

## Telling a real bug from a modeling error

When an invariant fails after your code change:

1. Read the shortest trace with `/statechart`.
2. Walk each step of the trace against the real code lines listed in the coverage record above.
3. **Replay the trace against the real code** (a unit/integration test or a scratch harness under `$TMPDIR` — never against a real remote host or `/Applications`, per `AGENTS.md`).
   - If every step in the trace is possible in the real code, **it is a real bug**. Report it or fix the product code; never weaken an invariant to make a bug pass.
   - If a step in the trace is impossible in the real code (for example, the code gained a new guard or lock handoff that `ChangeLocks.tla` does not model yet), **it is a modeling error**. Update `ChangeLocks.tla` to faithfully reflect that guard and re-run.

## Updating the verification for intended changes

When you intentionally change locking, process spawning, quit handling, or installer behavior:

1. Update `.agents/skills/verify-change-locks/model/ChangeLocks.tla` (and `ChangeLocks.view.mjs` if new visible states/steps were added) so every action matches the real code 1-to-1.
2. Verify any newly passing invariant **can still fail** by temporarily reverting your guard in a scratch test and watching TLC catch it.
3. Re-run `sh .agents/skills/verify-change-locks/scripts/check.sh` and read the result with `/statechart`.
4. Update the coverage record table, baseline section, and **Synced commit** in this file **only after** confirming that `ChangeLocks.tla` accurately describes the code at the new commit.

## Bounds and what is not covered

- **Bounds checked:** One macOS user account (`change.lock` under `~/Library/Application Support/dev.runnerdashboard.app/change.lock`), `Apps = {"app1", "app2"}` (2 app copies / restarts), `SshSlots = {"s1", "s2"}`, `UpdSlots = {"u1", "u2"}`, `TermSlots = {"t1", "t2"}`, `InstallDirs = {"d1", "d2"}`.
- **Assumptions:** macOS/Unix `flock(2)` semantics (locks attach to open file descriptions, survive `fork`/`exec` on inherited fds without `O_CLOEXEC`, release when the last fd closes); `change.lock` and `.install-lock` files are never unlinked; `open "$DEST_DIR/$APP"` launches via LaunchServices without inheriting installer fds; `git fetch` in `$cache_dir/source` does not touch `$DEST_DIR` or a Terminal checkout.
- **Short-lived children holding the locks:** `github_url` in `scripts/install-app.sh` (#47) runs `ssh -G` (or `GIT_SSH_COMMAND` / `core.sshCommand` with `-G`) in a command substitution while the installer holds fd 8 and fd 9, not through `run_unlocked`. The child inherits both locks but only prints its resolved config and exits before the install continues, so the model's atomic installer step still holds. A `GIT_SSH_COMMAND` that leaves a background process behind would keep the locks past the installer's exit, which the model does not cover.
- **Not covered:** Temporal liveness / deadline enforcement of detached supervisors (covered instead by runtime tests `locked_supervisor_enforces_deadline_and_frees_lock_after_parent_exits` and `locked_subprocess_descendant_cannot_retain_lock_after_direct_child_exits` in `crates/fleet/src/desired/process.rs`); sub-step fd inheritance and signal-cancellation cleanup within a single installer or worker process (the TLA+ model abstracts installer and worker exit as atomic, while runtime tests `install_script_serializes_with_change_lock_across_terminal_and_in_app_runs`, `install_script_sigterm_terminates_body_before_releasing_locks`, and `install_script_handles_ditto_helper_osascript_cancel_and_swap_sigterm` in `src-tauri/src/app_update.rs`, plus `worker_mutation_lock_is_not_retained_by_detached_service_helper`, `worker_mutation_lock_survives_sighup_and_stops_service_child_on_sigterm`, and `locked_runner_timeout_disconnects_transport_while_worker_mutation_lock_blocks_retry` in `crates/fleet/src/desired/tests/remote.rs`, verify those process-level properties directly); a second macOS user account running `scripts/install-app.sh` into shared `/Applications` while another account holds its own `change.lock` (only `.Runner Dashboard.app.install-lock` is shared across accounts); Windows `File::try_lock` / `windows-logon` locking; remote worker-side locking across two different operator machines; network/filesystem corruption (NFS/SMB `flock` quirks); or the internals of `Ops::apply_host` / `recheck` review validation.
