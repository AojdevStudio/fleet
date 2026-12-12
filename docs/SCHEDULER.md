# Fleet scheduler: design

Status: prototype design, 2026-12-12. Nothing here is deployed.

Fleet's scheduler lets an agent say what a piece of work is and lets Fleet pick the machine.
It reserves capacity before the work starts, runs the work on the exact source state, returns
the result, and records why it chose that machine.

## Why

On 2026-12-12 the Mac mini reached a one-minute load of 440 on 10 cores while five other
machines sat near idle. The measurements behind this design:

- T3 Code's load balancer runs only for a thread a person starts in the composer. In seven
  days, agents started 780 of the mini's 811 threads, and each one ran where its parent ran.
- The peak had zero GitHub Actions jobs. Agents started the heavy work: iOS simulators, review
  gates that fan out to four test suites, and Git sweeps.
- Work kept running after its turn ended. Nine agent sessions still held test trees while only
  three turns were open.
- Each machine limits review gates to two at a time, but the limit is local. A gate waits on
  the mini while other machines are free.
- CPU percent was pinned at 100 long before the peak. Runnable threads per core, memory
  pressure and swap predicted the trouble.

So the missing piece is one place that knows every machine's capacity, counts work from the
moment it is assigned, and can send work to another machine.

## Terms

| Term | Meaning |
| --- | --- |
| Machine | A computer that can run work. A VM is a machine with a physical host. |
| Job | One command to run, with its class, source state and limits. |
| Workload class | A named kind of job with a default demand and placement rules. |
| Demand | What a job needs: CPU in core units, memory, GPU use, disk. |
| Reservation | Demand held on a machine for a job, from assignment until every process of the job has exited. |
| Lease | A worker's time-limited right to run one attempt of a job. The worker renews it with heartbeats. |
| Fence | A number that goes up with each attempt. A result with an old fence is refused. |
| Observation | One reading of a machine's live state, with the time it was taken. |
| Foreign load | Demand seen on a machine that no Fleet reservation explains. |
| Decision | The record of one placement: inputs, every machine's verdict, and the choice. |

## Shape

```
 agent, script or person                    machine A            machine B
        |                                   +--------+           +--------+
   fleet run / submit ---- HTTP ---->  fleet serve <--- HTTP --- fleet worker
        ^                              (scheduler)               (one per machine)
        |                              SQLite ledger             runs the job,
   result, logs, artifacts <---------- job, lease, decision      heartbeats, reports
```

Three programs, one binary (`fleet`), in a new crate `crates/fleet-sched`:

- `fleet serve` is the scheduler. It is headless and does not need the desktop app. It owns a
  SQLite file with the queue, the reservations and the decision records.
- `fleet worker` runs on each machine. It reports observations, asks for work, runs the job
  under a supervisor that tracks every child process, and reports the result.
- `fleet run`, `submit`, `wait`, `status`, `logs`, `cancel`, `explain`, `capacity`, `jobs`,
  `classes`, `artifacts`, `retry` and `resolve` are the client commands. Each takes `--json`.

The dashboard reads the same HTTP API later. The scheduler never depends on it.

### Why a worker on each machine

A scheduler that runs jobs over SSH with no worker is simpler to install. It was rejected for
three reasons, each from a measurement:

1. A reservation must last until every process of the job has exited, and on the mini most
   load came from children that outlived their parent. Only a local supervisor can see that.
2. A lost network link must not end in two copies of a job. The worker holds the fence and
   can refuse to report a stale attempt.
3. Fleet's own once-a-minute SSH probe starts one `Runner.Listener --version` per runner on
   the mini. A worker reads local counters with no new process per reading.

## The pure core

`crates/fleet-sched/src/core/` holds all scheduling rules as pure functions over plain data.
It does no I/O and reads no clock. Every rule the invariants need lives here, so property
tests and the simulator exercise the same code the service runs.

```rust
pub struct MachineSpec {
    pub id: MachineId,
    pub os: Os,                          // Macos | Linux | Windows
    pub arch: Arch,                      // Arm64 | X86_64
    pub capacity: Demand,                // total core units, memory, disk
    pub protected: Demand,               // kept free for services and the operator
    pub gpu: Option<Gpu>,                // Metal { unified_memory } | Cuda { vram_mb }
    pub capabilities: BTreeSet<Capability>,   // xcode, ios-simulator, blender, docker, ...
    pub allowed: Allowed,                // which classes and projects may run here
    pub physical_host: Option<HostId>,   // set for a VM
    pub speed: SpeedFactor,              // measured, relative to the reference machine
}

pub struct Observation {
    pub taken_at: Instant,
    pub runnable_per_core: f32,
    pub memory_available_mb: u64,
    pub pressure: Pressure,              // Normal | Warning | Critical
    pub disk_free_mb: BTreeMap<Volume, u64>,
    pub foreign: Demand,                 // observed demand minus Fleet's reservations
}

pub struct JobSpec {
    pub key: IdempotencyKey,
    pub class: ClassName,
    pub command: Vec<String>,
    pub source: Option<SourceRef>,       // repo + exact commit of the snapshot
    pub project: Option<ProjectName>,
    pub submitter: Submitter,            // who and from which machine
    pub retry: RetryClass,               // Idempotent | AtMostOnce
    pub priority: Priority,
    pub demand_override: Option<Demand>,
    pub artifacts: Vec<String>,          // paths to return
}

pub enum JobState {
    Queued { since: Instant, reason: WaitReason },
    Leased { machine: MachineId, fence: Fence, expires: Instant },
    Running { machine: MachineId, fence: Fence, expires: Instant },
    Succeeded { fence: Fence },
    Failed { fence: Fence, exit: ExitStatus },
    Cancelled,
    NeedsConfirmation { machine: MachineId, fence: Fence },  // AtMostOnce job, worker lost
}

pub enum Event {
    Submit(JobSpec),
    Observe(MachineId, Observation),
    Tick,                                // place queued jobs, expire leases
    Started { job: JobId, fence: Fence },
    Heartbeat { job: JobId, fence: Fence },
    Finished { job: JobId, fence: Fence, exit: ExitStatus },
    Released { job: JobId, fence: Fence },   // every process of the attempt has exited
    Cancel(JobId),
    Resolve { job: JobId, ran: bool },
}

impl Scheduler {
    pub fn apply(&mut self, now: Instant, event: Event) -> Vec<Effect>;
}
pub fn place(job: &JobSpec, fleet: &FleetView, now: Instant) -> Decision;
```

`Scheduler` holds the jobs, the reservations and the last observation of each machine. The
service wraps each `apply` call in one SQLite write transaction, so two submitters can never
both read the same free capacity.

### Admission

A machine can take a job only when all of these hold:

1. **Compatible.** The OS, architecture, GPU kind and capabilities meet the class's needs.
2. **Permitted.** The machine's `allowed` list includes the class and the project. An ACP
   machine allows only the church project.
3. **Fresh.** The newest observation is younger than the stale limit. A machine with no fresh
   observation gets nothing.
4. **Healthy.** Memory pressure is normal, runnable threads per core are under the machine's
   measured knee, and each volume is above its floor.
5. **Fits.** For CPU and memory:
   `reserved + foreign + demand <= capacity - protected`.
   On a Mac the GPU shares that same memory, so a GPU job's memory counts once in the same sum.
6. **Host fits.** For a VM, the reservations of every guest on its physical host stay within
   the host's budget.

`reserved` counts from the instant of assignment, so work that has not yet shown up in any
metric still blocks the next assignment. `foreign` makes work that went around Fleet push
back on admission.

### Choice

Among machines that pass, `place` picks the lowest estimated completion time:

```
estimate = transfer time + run time on this machine
transfer time = bytes the machine lacks / measured link speed
run time = class baseline (or the history of this command) / machine speed factor
```

Ties go to the machine with the most free capacity. If no machine passes, the job stays
queued with the reason from the best candidate, for example "dev-substrate: needs 6 GiB,
2 GiB free after reservations".

Every `Decision` stores its inputs and one verdict per machine. `fleet explain <job>` prints
it. Replaying `place` on the stored inputs gives the same answer.

### Queue order

Jobs are ordered by priority, then by wait time. A waiting job gains priority with age. Once
a job has aged past a limit it holds its best machine: smaller jobs may no longer jump ahead
of it there. This keeps a large job from starving behind a stream of small ones.

### Workload classes

Classes are data in `classes.toml`, not code. A class gives a default demand, needs, a retry
class and whether the work may be split. Defaults come from benchmarks. After three runs of
the same class, project and command, Fleet uses the measured 95th percentile in place of the
default. An agent names a class and nothing else. `fleet run` can also infer the class from a
known command, such as `cargo build` or `xcodebuild test`.

Starting set: `agent-light`, `agent-coordination`, `rust-build`, `ts-build`, `test`,
`review-gate`, `xcode-build`, `ios-simulator`, `gpu-render`, `video-encode`, `tts`,
`ai-inference`, `batch`.

## Source state and artifacts

A job must run on exactly the source the submitter had.

1. The client builds a snapshot commit of the working tree, including uncommitted and
   untracked files, without touching the index or the branch. Its hash is the job's source.
2. The client uploads a Git bundle of the commits the remote does not have.
3. The worker keeps one bare cache per repository. It fetches the remote, applies the bundle,
   and checks out the snapshot into a fresh worktree for the job.
4. Before the command starts, the worker checks that the worktree's commit equals the job's
   source hash. It reports that hash with the result.
5. The worker packs the named artifact paths, records a SHA-256 for each, and uploads them.
   The client checks the hashes when it fetches them.

## Failure handling

| Event | What Fleet does |
| --- | --- |
| Worker misses heartbeats past the lease limit | The lease expires. An `Idempotent` job is queued again with a higher fence. An `AtMostOnce` job moves to `NeedsConfirmation` and does not run again until the worker or a person reports what happened. |
| Lost worker comes back | It reports its attempt. A result with an old fence is refused. A worker that lost its lease stops an `Idempotent` attempt. |
| Scheduler restarts | It reloads every job and reservation from SQLite. Live leases get one lease period to heartbeat again before they expire. |
| Same submission arrives twice | The idempotency key matches, so the client gets the existing job. |
| Stale observation | The machine gets no new work. Running jobs continue. |
| Job exits but children remain | The result is recorded. The reservation stays until the worker reports `Released`. |
| Disk below its floor | The machine fails the health check and gets no new work. |

Fleet never stops a process it did not start, and it never moves a running job.

## Invariants and how each is proved

| # | Invariant | Proof |
| --- | --- | --- |
| 1 | Concurrent submissions cannot reserve more than a machine's capacity minus its protected share | Property test on `apply`. TLA+ `NoOvercommit` with two submitters. |
| 2 | A machine that is down or has stale observations gets no new assignment | Property test on `place`. TLA+ `NoAssignToStale`. |
| 3 | A job runs only on a compatible and permitted machine | Property test on `place`. |
| 4 | Protected capacity stays reserved | Property test on `apply`. |
| 5 | A restart does not lose an accepted job | Property test: save, reload, compare. TLA+ `AcceptedNeverLost`. |
| 6 | Reservations recover after a failure with no conflicting execution | TLA+ `OneLiveAttempt`. Property test over event sequences. |
| 7 | A retry cannot silently repeat consequential work | TLA+ `AtMostOnceNeverRepeats`. Property test over event sequences. |
| 8 | A queued job that fits makes progress when capacity returns | TLA+ liveness `QueuedEventuallyRuns`. Property test on queue order. |
| 9 | Remote execution uses the intended commit and returns the right artifacts | Real integration test with two local workers. |
| 10 | A decision can be explained from recorded inputs | Property test: replaying `place` on the stored inputs gives the stored decision. |

Each property test and model has a planted-bug variant that must fail, checked in
`scripts/verify.sh`.

### Limits of these guarantees

- Fleet controls only work that goes through it. Work started another way is seen as foreign
  load and slows new admissions, but Fleet cannot stop or move it.
- A worker cut off from the scheduler can keep running its job. Fleet guarantees that the
  stale result is refused and that an `AtMostOnce` job does not start a second time. It
  cannot guarantee the cut-off process has stopped.
- Demand is an estimate. A job that uses more than its class says can still overload a
  machine. The health check then stops new admissions there.
- On macOS a child that leaves its parent between two supervisor readings can escape the
  reservation.
- The physical host budget covers Fleet's guests only. Another tenant on the same Proxmox node
  shows up only if the host itself reports an observation.

## What is reused

| Existing piece | Use |
| --- | --- |
| `inventory/fleet.toml` hosts | Source of machine identity and SSH targets. Scheduling facts go in new optional keys. |
| `Polled<T>` | The same rule: a failed or stale read is never an empty answer. |
| Fleet's fake-boundary tests, proptest setup and must-fail model checks | Same patterns for the new crate. |
| Prometheus on CT 102 | History for the overload replay. |
| `heavy-slots` and homelab ADR 0013 | The lease-until-children-exit rule comes from ADR 0013. `heavy-slots` stays in place and becomes a client of Fleet in a later phase. |
| runner-up | Keeps CI. Fleet reads its reservations as foreign load. |

## Out of scope for the prototype

Dashboard views, MCP tools, splitting one job across machines, Colab, and any change to T3,
agents-config, CI or review gates. The phased plan covers them.
