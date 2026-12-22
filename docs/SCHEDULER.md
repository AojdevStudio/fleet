# Fleet scheduler: design

Status: prototype design, revision 2, 2026-12-12. The workload side (`fleet serve` with workers)
is not deployed. Since 2026-12-15 a thread broker for [thread placement](T3-THREADS.md) has run
on one fleet machine.

Fleet's scheduler lets an agent say what a piece of work is and lets Fleet pick the machine.
It reserves capacity before the work starts, runs the work on the exact source state, returns
the result, and records why it chose that machine.

Revision 2 folds in three adversarial reviews of revision 1. Each fix below came from a run
that broke the first design.

For T3 research and review children, [thread placement](T3-THREADS.md) reserves a
destination before T3 starts a child. The [opt-in T3 integration](../integrations/t3/README.md)
does this inside ordinary delegation. Thread and worker budgets remain separate.

## Why

On 2026-12-12 one 10-core Mac in the fleet reached a one-minute load of 440 while five other
machines sat near idle. The measurements behind this design:

- T3's composer can balance eligible drafts. Delegated children default to the parent's
  machine unless the caller specifies a destination. On December 12 UTC that Mac recorded
  162 delegated children among 201 threads with a first run requested that day.
- The peak had zero GitHub Actions jobs. Agents started the heavy work: iOS simulators, review
  gates that fan out to four test suites, and Git sweeps.
- Work kept running after its turn ended. Nine agent sessions still held test trees while only
  three turns were open.
- Each machine limits review gates to two at a time, but the limit is local. A gate waits on
  one machine while other machines are free.
- CPU percent was pinned at 100 long before the peak, and the kernel's memory pressure level
  stayed Normal through it. Load per core and swap in use showed the trouble: 2.8 per core
  and 6.7 GiB of swap one scrape before the first simulator boot.

So the missing piece is one place that knows every machine's capacity, counts work from the
moment it is assigned, and can send work to another machine.

## Terms

| Term | Meaning |
| --- | --- |
| Machine | A computer that can run work. A VM is a machine with a physical host. |
| Job | One command to run, with its class, source state and limits. |
| Workload class | A named kind of job with a default demand and placement rules. |
| Demand | What a job needs: CPU in core units, memory, GPU use, disk. |
| Reservation | Demand held on a machine for one attempt of a job, from assignment until the worker sees nothing of that attempt left. |
| Tag | An environment variable the worker sets on a job's command. Every process the job starts inherits it. |
| Lease | A worker's time-limited right to run one attempt. The worker renews it with heartbeats. |
| Fence | A number that goes up with each attempt. A result with an old fence is refused. |
| Observation | One reading of a machine's live state, stamped by the scheduler's clock when it arrives. |
| Outside load | CPU and memory in use on a machine that no Fleet job's processes account for. |
| Trust class | `trusted` or `disposable`. Required on every machine and job, with no default. |
| Placement mode | `automatic` (default) or `manual`. A `manual` machine is never chosen automatically. |
| Quarantine | A record of one attempt whose cleanup failed on one machine. It keeps the machine out of placement and the attempt's demand charged there until an operator clears it. |
| Decision | The record of one placement: inputs, every machine's verdict, and the choice. |

## Shape

```
 agent, script or person                    machine A            machine B
        |                                   +--------+           +--------+
   fleet run / submit ---- HTTP ---->  fleet serve <--- HTTP --- fleet worker
        ^                              (scheduler)               (one per machine)
        |                              SQLite event log          runs the job,
   result, logs, artifacts <---------- job, lease, decision      heartbeats, reports
```

Three programs, one binary (`fleet`), in a new crate `crates/fleet-sched`:

- `fleet serve` is the scheduler. It is headless and does not need the desktop app.
- `fleet worker` runs on each machine. It reports observations, asks for work, runs each job
  with a tag, and reports the result.
- `fleet run`, `submit`, `wait`, `status`, `logs`, `cancel`, `explain`, `capacity`, `jobs`,
  `classes`, `artifacts`, `retry`, `resolve`, and `clear-quarantine` are the client commands.
  Each takes `--json`.

The dashboard reads the same HTTP API later. The scheduler never depends on it.

### Why a worker on each machine

A scheduler that runs jobs over SSH with no worker is simpler to install. It was rejected for
three reasons, each from a measurement:

1. A reservation must outlast the command, because on the overloaded Mac most load came from children
   that outlived their parent. Only a local process can keep finding them.
2. A lost network link must not end in two accepted copies of a job. The worker holds the
   fence, and it stops a retry-safe attempt when it cannot renew its lease.
3. Fleet's own once-a-minute SSH probe starts one `Runner.Listener --version` per runner on
   that Mac. A worker reads the load average, CPU counters and memory counters in its own
   process and starts no program per reading.

### Why not Nomad

A hands-on run on three machines settled it. Nomad placed a job on a machine with outside
load and gave it the same score as before the load. It started a second copy of a job 28
seconds after a worker was paused, with both copies running. Shared budgets for VMs on one
host are an Enterprise feature. Fleet would still have to build its own load reading,
run-once guard, source transfer and explanations.

## The pure core

`crates/fleet-sched/src/core/` holds all scheduling rules as pure functions over plain data.
It does no I/O and reads no clock. Every rule the invariants need lives here, so property
tests and the simulator exercise the same code the service runs.

Time is `Timestamp`, milliseconds on the scheduler's wall clock. The scheduler stamps every
event when it arrives. Machine clocks are never compared, and a stored time can be reloaded
after a restart.

```rust
pub struct MachineSpec {
    pub id: MachineId,
    pub os: Os,                          // Macos | Linux | Windows
    pub arch: Arch,                      // Arm64 | X86_64
    pub trust: TrustClass,               // Trusted | Disposable (required, no default)
    pub placement: PlacementMode,        // Automatic (default) | Manual
    pub cores: CoreUnits,                // CPU capacity
    pub protected: Demand,               // kept free for services and the operator
    pub limits: HealthLimits,            // measured: load-per-core knee, swap limit, disk floors
    pub gpu: Option<Gpu>,                // Metal { unified_memory } | Cuda { vram_mb }
    pub capabilities: BTreeSet<Capability>,   // xcode, ios-simulator, blender, docker, ...
    pub allowed: Allowed,                // which classes and projects may run here
    pub physical_host: Option<HostId>,   // set for a VM
    pub speed: SpeedFactor,              // measured, relative to the reference machine
}

pub struct Observation {
    pub load_per_core: f32,              // one-minute load average / cores
    pub busy_cores: CoreUnits,           // from CPU counters since the last reading
    pub memory_total_mb: u64,            // read live: a VM's memory can shrink
    pub memory_available_mb: u64,
    pub swap_used_mb: u64,
    pub pressure: Pressure,              // Normal | Warning | Critical
    pub disk_free_mb: BTreeMap<Volume, u64>,
    pub fleet_usage: Demand,             // measured use of this machine's tagged processes
    pub live: BTreeSet<AttemptId>,       // attempts the worker still finds something of
}

pub struct JobSpec {
    pub key: IdempotencyKey,
    pub class: ClassName,
    pub trust: TrustClass,               // Trusted | Disposable (required, no default)
    pub command: Vec<String>,
    pub source: Option<SourceRef>,       // repo + snapshot commit + tree hash
    pub project: Option<ProjectName>,
    pub submitter: Submitter,            // who and from which machine
    pub retry: RetryClass,               // Idempotent | AtMostOnce
    pub priority: Priority,
    pub demand_override: Option<Demand>,
    pub artifacts: Vec<String>,          // paths to return
}

pub struct AttemptId { pub job: JobId, pub fence: Fence }

pub enum JobState {
    Queued { since: Timestamp, reason: WaitReason },
    Leased { machine: MachineId, fence: Fence, expires: Timestamp },   // assigned, not started
    Running { machine: MachineId, fence: Fence, expires: Timestamp },
    Succeeded { fence: Fence },
    Failed { fence: Fence, exit: ExitStatus },
    Cancelled,
    NeedsConfirmation { machine: MachineId, fence: Fence },  // AtMostOnce job, worker lost
}

pub struct Reservation {
    pub attempt: AttemptId,
    pub machine: MachineId,
    pub demand: Demand,
    pub phase: ReservationPhase,         // Pending { until: Timestamp } | Live
}

pub enum CleanupOutcome {
    Clean,
    Failed { reason: String },
}

pub struct Quarantine {
    pub machine: MachineId,
    pub attempt: AttemptId,
    pub reason: String,
    pub opened_at: Timestamp,
}

pub enum Event {
    Configured(Box<Config>),             // the configuration in force from here on
    Submit(JobSpec),
    Observe(MachineId, Observation),
    Tick,                                // place queued jobs, expire leases
    Started(AttemptId),
    Heartbeat(AttemptId),
    Finished { attempt: AttemptId, machine: MachineId, exit: ExitStatus, cleanup: CleanupOutcome },
    Cancel(JobId),
    Resolve { job: JobId, ran: bool },
    ClearQuarantine { machine: MachineId, attempt: AttemptId, operator: Principal },
    Forget(MachineId),                   // the operator removed a machine for good
}

impl Scheduler {
    pub fn apply(&mut self, now: Timestamp, event: Event) -> Vec<Effect>;
}
pub fn place(job: &JobSpec, fleet: &FleetView, now: Timestamp) -> Decision;
```

A job's outcome and its reservation have separate lives. `Scheduler` holds the jobs, the
reservations and the last observation of each machine.

### Timing rules

The model check found two rules the timing values must obey. `Policy` refuses values that
break them.

- The stale limit is shorter than the lease period. A cut-off machine then stops looking
  fresh before its lease runs out, so a retry never goes back to the same cut-off machine.
- A worker's own copy of a lease runs out no later than the scheduler's copy. A cut-off
  worker then never starts an attempt the scheduler has already given up on.

### When a reservation ends

A reservation starts `Pending` at assignment. `Started` makes it `Live`. A `Pending`
reservation whose time runs out is dropped, because the worker never started the attempt.

A `Pending` reservation also ends when a changed configuration takes effect and the scheduler would
not make that assignment under it: the machine is gone, manual or of another trust class, it does
not take the class or the project, it is quarantined or not healthy, or the job does not fit there
any more. The scheduler judges the machine on its newest observation, however old that is. The job
is queued again, and a late start of the old attempt is refused. An attempt that has started goes
on, and its result counts.

A `Live` reservation ends on the first observation from its machine that no longer lists the
attempt in `live`. There is one rule, with no separate release message. An open quarantine is the
one exception to these rules: it keeps the attempt's reservation until an operator clears it. The
rules cover each case:

- The command exits, cleanup succeeds, and nothing is left: the next observation drops the
  reservation.
- The command exits but a child is still running: the reservation stays.
- Cleanup fails: a stop leaves something, or the worker cannot remove the worktree, the job folder
  or its own files of the attempt. The finish report carries `CleanupOutcome::Failed`, which opens
  a quarantine for the attempt on the machine that reported. It opens whatever became of the job
  before the report: a cancel, a start or a lease that ran out, or an observation without the
  attempt. If one of those had ended the reservation, the demand is charged again.
- An operator clears the quarantine with `fleet clear-quarantine`: the reservation ends, unless the
  job still counts on the attempt or the newest observation still lists it. Nothing else closes a
  quarantine. It survives a restart, a changed configuration and `Forget`. A machine that has left
  the configuration stays in `fleet capacity` while it has one, and an operator can clear it there.
- An older worker that sends a finish report without a `cleanup` field fails closed: the service
  treats `cleanup` as `CleanupOutcome::Failed` unless the exit status means the command never
  ran (`NotStarted`, `SourceUnavailable`, `SourceMismatch`).
- The worker crashes and comes back: its first observation lists what is really left.
- The machine is cut off: its reservations stay. A stale machine gets no new work anyway.
  `Forget` drops them when the operator removes the machine, except what a quarantine holds.

The service derives stop orders from the reservations, the way it derives assignments, so a
lost answer or a restart loses none.

The worker looks for what is "left" of an attempt when its command ends, and reports the result
only when it finds nothing. It also looks after every stop: for a cancel, a lost lease, or an
attempt that an earlier run of the worker left. There it gives what it finds five seconds to go,
and then reports a failed cleanup. A look that fails, such as a process list that cannot be read or
a probe that ends in an error, counts as something left. The attempt's source, probe and probe
baseline are in the worker's `started` folder while it runs, so a later run of the worker can look
too.

It looks in two ways:

1. **By tag.** The worker marks the command in three ways, and every process the job starts
   inherits them. A child that forks twice and starts a new session still carries them.
   - The variable `FLEET_ATTEMPT=<job>.<fence>` in its environment. Linux lets the worker
     read it from `/proc`.
   - An open marker file named for the attempt. macOS 27 hides another process's
     environment, even from its parent, so on a Mac the worker looks for this file among a
     process's open files.
   - A working folder inside the attempt's job folder. This keeps the reservation, but Fleet does
     not signal a process that only this ties to the attempt. So a stop leaves a process that
     someone else has in that folder, and counts it as something left.

   macOS does not list the open files of a process that runs a setuid program, such as `sudo` or
   `top`, also when the job started it. "Gone" and "cannot be read" are different answers. A process
   that cannot be read belongs to the attempt when the last scan found it there, when its parent
   belongs to it, or when a process of the attempt leads its process group. The command leads the
   group that its children start in, and writes its number into the marker file. Such a process
   keeps the reservation and is stopped like the others. If it is still there when the stop gives
   up, the cleanup failed. When macOS tells nothing at all about a process that the last scan found
   there, it still counts as something left, and Fleet does not signal it. Fleet takes any other
   process that cannot be read for somebody else's. The limits below name the cases where that is
   wrong.

   A job and a class probe never get the worker's own settings, such as its token. The worker
   removes them from every command it starts.
2. **By class probe.** Some work never becomes a child of the job. An iOS simulator runs under
   a system launcher, and a Docker container runs under the Docker service. A class can name
   a probe command that reports whether the attempt still holds such a resource. The
   `ios-simulator` class lists the simulator devices that booted during the attempt and holds
   the reservation until they shut down.

### Admission

A machine can take a job only when all of these hold:

1. **Compatible.** The OS, architecture, GPU kind and capabilities meet the class's needs.
2. **Permitted.** The machine's trust class (`trusted` or `disposable`, required with no
   default) matches the job's required trust class, its `placement` mode is `automatic` (not
   `manual`), and its `allowed` list includes the class and the project. A machine set aside for
   one project allows only that project.
3. **Not quarantined.** The machine has no open quarantine. `fleet capacity --json` lists every
   open one. `fleet explain` shows the first check that each machine failed, so it names a
   quarantine only on a machine that passed checks 1 and 2.
4. **Fresh.** The newest observation is younger than the stale limit. A machine with no fresh
   observation gets nothing.
5. **Healthy.** Load per core is under the machine's measured knee, swap in use is under the
   machine's limit, pressure is not Critical, and each volume is above its floor. The kernel's
   pressure level alone is not enough: it read Normal on the overloaded Mac at load 440.
6. **CPU fits.**
   `max(protected.cpu, busy_cores - fleet_usage.cpu) + reserved.cpu + demand.cpu <= cores`
   Outside load is measured as busy cores minus what Fleet's own tagged processes use. The
   protected share is a floor for it, so idle services are not counted twice.
7. **Memory fits.**
   `memory_available - unused_reserved - demand.memory >= protected.memory`
   where `unused_reserved` is memory reserved for running jobs that they have not taken yet.
   The rule reads memory available now, so it holds when a VM's memory shrinks, and on a Mac
   where the GPU shares the same memory.
8. **Host fits.** For a VM, the reservations of every Fleet guest on its physical host stay
   within the host's budget.

`reserved` counts from the instant of assignment, so work that has not yet shown up in any
reading still blocks the next assignment.

### Choice

For each machine that passes, `place` estimates the completion time:

```
estimate = transfer time + run time on this machine
transfer time = bytes the machine lacks / measured link speed
run time = class baseline (or the history of this command) / machine speed factor
```

Among the machines whose estimate is within 20 percent of the best, `place` picks the one
with the fewest capabilities the job does not need. A portable build goes to a Linux machine
when one is nearly as fast, so the Macs stay free for work only a Mac can do. Remaining ties
go to the machine with the most free capacity.

If no machine passes, the job stays queued with the reason from the best candidate, for
example "linux-build-01: needs 6 GiB, 2 GiB free after reservations".

Every `Decision` stores its inputs and one verdict per machine. `fleet explain <job>` prints
it. Replaying `place` on the stored inputs gives the same answer.

### Queue order

Jobs are ordered by priority, then by wait time. A waiting job gains priority with age. Once
a job has aged past a limit it holds its own demand on its best machine. Other jobs may use
the rest of that machine, so the old job starts as soon as its share is free and a machine
never sits idle behind it.

### Workload classes

Classes are data in `classes.toml`, not code. A class gives a default demand, needs, a retry
class, an optional probe command and whether the work may be split. Defaults come from
benchmarks. After three runs of the same class, project and command, Fleet uses the measured
95th percentile in place of the default. An agent names a trust class and a workload class.
`fleet run` can also infer the workload class from a known command, such as `cargo build` or
`xcodebuild test`. It never infers the trust class.

Starting set: `agent-light`, `agent-coordination`, `rust-build`, `ts-build`, `test`,
`review-gate`, `xcode-build`, `ios-simulator`, `gpu-render`, `video-encode`, `tts`,
`ai-inference`, `batch`.

## Storage

`fleet serve` keeps an append-only event log in SQLite. One task owns the `Scheduler`. For
each event it opens a write transaction with `BEGIN IMMEDIATE`, appends the event with its
timestamp, commits, and only then applies the event in memory. A failed write changes
nothing. On start the scheduler replays the whole log to rebuild the same state. Two submitters
wait their turn at the write lock, so they can never both read the same free capacity.

The log also stores the configuration: the policy, the classes, the machines and the host budgets.
`fleet serve` appends an `Event::Configured` before the first event of the log that concerns a job
or a machine, and then at each start under one that differs from the last one in the log. A replay
therefore runs each event under the configuration it happened under, and an edit changes only what
comes after it. A finish event names the machine that reported, so a quarantine opens there also if
a later version of the placement code would choose another machine for that attempt.

A service that only ever brokers threads hears no such event and stores no configuration, so an
older `fleet` can still read its log. An older `fleet` refuses to start on a log that has one. This
version refuses to start on a workload log from before it: one that holds a job and no
configuration, a configuration that a development build stored under its earlier name, or an event
without a field that it needs. It changes no event in a log that it refuses. (SQLite may still fold a
leftover `-wal` file into the database when it closes it.) There is no migration:
stop the workers, move `events.sqlite3` away together with any `-wal` and `-shm` file beside it, and
submit the jobs again. The new log knows no earlier quarantine, so clean those machines first.

## Source state and artifacts

A job must run on exactly the source the submitter had.

1. **Snapshot.** The client builds a snapshot commit of the working tree: tracked files as
   they are on disk, plus untracked files that Git does not ignore. It writes the objects to
   a temporary object folder, so the index, the branch and the repository's own object store
   are untouched. The snapshot's commit and tree hash are the job's source.
2. **What does not travel.** Ignored files stay behind, because they are build output and
   secrets. `--include <path>` adds a named ignored file. The client refuses to submit, with
   an error that names the path, when the tree has a submodule with unpushed or uncommitted
   changes, a nested repository, or a Git LFS file whose pointer the remote does not have,
   whether the change is on disk, staged, or committed but not pushed. These cases need work
   the prototype does not do. It also refuses a remote whose address starts with a dash,
   because Git would read it as an option.
3. **Bundle.** The client uploads a Git bundle of the commits the remote does not have. If a
   worker's cache lacks a commit the bundle builds on, the attempt fails with
   `SourceUnavailable` before the command runs, and `fleet run` submits again with a complete
   bundle.
4. **Checkout.** The worker keeps one bare cache per repository. It fetches the remote,
   applies the bundle, and checks out the snapshot into a fresh worktree for the job.
5. **Round-trip check.** The worker first checks that the snapshot commit's own tree is the
   job's tree. Then, before the command starts, it rebuilds a tree hash from the files on
   disk and compares it with the job's tree hash. A mismatch fails the attempt with
   the differing paths. This catches two names that differ only by case on a Mac disk,
   line-ending filters, and any file that did not arrive intact.
6. **Artifacts.** The worker packs the named artifact paths only after nothing of the attempt
   is left, so a late child cannot change a file after its hash is taken. It records a
   SHA-256 for each file. The client checks the hashes when it fetches them. The worker uploads
   before it cleans up and reports the result, and it renews the lease all the while, so a slow
   upload does not make the job run twice. Nor does a service that is away for longer than the
   lease meanwhile: the command has ended, so the worker goes on and renews as soon as it can. A
   cancel ends the upload, and so does a service that has given the attempt up. An attempt that a
   person resolved as ran, after its lease lapsed, keeps its reservation until the worker has
   finished the upload and reported.

## Failure handling

| Event | What Fleet does |
| --- | --- |
| Worker cannot renew a lease | While the command runs, the worker stops a retry-safe (`Idempotent`) attempt when the lease runs out. It reports that it stopped the attempt for a lost lease, and the scheduler queues the job again. It lets an `AtMostOnce` attempt finish and reports later. A worker never starts a command after its own lease deadline has passed. It reports that the attempt never started. Once the command has ended, the worker stops nothing for the lease. It keeps trying to renew until its report is answered or the service refuses the attempt. |
| Lease runs out at the scheduler | An `Idempotent` job is queued again with a higher fence, after a margin that lets the worker stop first. An `AtMostOnce` job moves to `NeedsConfirmation`. |
| `NeedsConfirmation` | The job leaves this state in three ways. The worker returns and reports the attempt's result, which is accepted because no other attempt exists. The worker returns and reports the attempt never started, and the job is queued again. A person runs `fleet resolve` and states whether it ran. |
| A stop or a cleanup leaves something | The report of the failed cleanup quarantines the machine. The job's result counts as usual. |
| Lost worker comes back | Its observation lists what is left, and reservations settle. A result with an old fence is refused. |
| Scheduler restarts | It replays the event log. Live leases get one lease period to heartbeat again before they expire. A changed configuration applies from then on, also to assignments that have not started. |
| Same submission arrives twice | The idempotency key matches, so the client gets the existing job. |
| Stale observation | The machine gets no new work. Running jobs continue. |
| Disk below its floor, or swap above its limit | The machine fails the health check and gets no new work. |

Fleet never stops a process it did not start, and it never moves a running job.

## Using it

Agents and scripts use the client commands. Each one takes `--json`.

```sh
fleet run --trust trusted -- cargo build              # picks the class, streams output, exits with the job's code
fleet run --trust disposable --artifact out/app --out /tmp/got -- make   # fetches the named files and checks each SHA-256
fleet run --trust trusted --at-most-once --class batch --no-source -- ./deploy.sh
fleet submit --trust trusted --class test --key ci-42 -- cargo test      # returns at once with the job number
fleet wait 12                                 # long poll, exits with the job's code
fleet status 12                               # a queued job says why it waits
fleet logs 12 --follow
fleet explain 12                              # one line per machine: chosen, or the reason it was not
fleet capacity                                # each machine's trust, free room, and why not when it has none
fleet cancel 12
fleet resolve 12 --ran                        # or --did-not-run, for a job that needs confirmation
fleet clear-quarantine linux-vm-01 12.1       # operator role: close an open quarantine after cleanup
```

`fleet run` and `fleet wait` exit with the job's own code, or with one of these:

| Code | Meaning |
| --- | --- |
| 65 | The files on the worker did not match the source snapshot. |
| 70 | The client failed. |
| 75 | The source could not be prepared on the worker. |
| 76 | The job needs confirmation. A person runs `fleet resolve`. |
| 125 | The job was cancelled. |

To start one by hand:

1. On the service machine, copy `fleet-sched.example.toml` and `classes.toml` from
   `crates/fleet-sched/`, name the real machines, and write separate mode-600 token files for
   each `[[credentials]]` entry: a `client` token, one `worker` token bound to each machine
   (`machine = "<id>"`), and an `operator` token for `fleet resolve`. Start
   `fleet serve --config <file>`.
2. On each machine, start
   `fleet worker --machine <id> --server http://<service>:7480 --token-file <worker-token-path> --data <folder>`.
3. Point clients at the service with `FLEET_SERVER` and `FLEET_TOKEN_FILE` (a `client` token),
   or a `client.toml` in the user's config folder. Pass an `operator` token file when running
   `fleet resolve`.
4. `fleet capacity` shows every machine fresh, or the reason it is not.

### Credentials and roles

Every `/v1` route requires one of three roles, defined in `crates/fleet-sched/src/core/auth.rs`:

- `client`: job submission, reads, cancellation, capacity, classes, uploading source bundles
  (`PUT /v1/bundles/{commit}`), and `/v1/threads`.
- `worker`: machine-bound worker routes (`/v1/workers/{machine}/*`), attempt lifecycle and
  upload routes (`/v1/attempts/{attempt}/*`), and downloading source bundles
  (`GET /v1/bundles/{commit}`). Each worker credential binds to exactly one machine and is
  refused (`403`) on another machine's worker routes or on an attempt assigned to another
  machine.
- `operator`: resolving `NeedsConfirmation` jobs (`POST /v1/jobs/{id}/resolve`) and clearing
  open machine quarantines (`POST /v1/machines/{machine}/quarantines/{attempt}/clear`). The
  service records the authenticated operator credential's `name` in `resolutions.jsonl` or
  `quarantines.jsonl` and ignores any `who` field in the request body. The scheduler commits both
  before the separate append to those files, so an append failure can leave either without its
  audit line. The answer is about what was committed, so both succeed then, and the service writes
  the line and the error to its own log. `Event::ClearQuarantine` in the event log names the
  operator too. `Event::Resolve` does not, so for a resolve the service's log is then the only
  place that does.

A legacy configuration that sets only the top-level `token_file` continues serving `client`
routes (including `/v1/threads`) and is refused (`403`) on every `worker` and `operator` route,
so no worker can start on a shared client token.

Only the explicit HTTP methods declared in the `/v1` route table (`GET`, `POST`, and `PUT` on
their listed paths) are accepted. Authenticated `HEAD` and `OPTIONS` requests to known `/v1`
paths return `405 Method Not Allowed` (the service does not implicitly answer `HEAD` on `GET`
routes and does not serve CORS preflight), while authenticated requests to unknown `/v1` paths
return `404 Not Found`. Unauthenticated `HEAD` and `OPTIONS` requests under `/v1` still return
`401 Unauthorized` before route matching.

Every `/v1` request must carry exactly one `Authorization` header with a `Bearer` scheme
(matched case-insensitively per RFC 9110, so `Bearer`, `bearer`, and `BEARER` are equivalent),
a single ASCII space, and the exact token. Missing headers, omitted or wrong schemes, extra
spaces after the scheme, empty, unknown, prefix, extended, or oversized tokens, and requests
with more than one `Authorization` header (in any order) are all refused with `401 Unauthorized`
and the same generic error body. Trailing spaces or tabs at the end of the `Authorization`
header value are trimmed by the HTTP layer before authentication per HTTP/1.1 whitespace rules.

Two trust assumptions remain in this role design. All `client` credentials share one trust
domain for reading and cancelling jobs, so one client can read and cancel a job another client
submitted, and any `worker` credential can fetch any source bundle regardless of machine. Both
assumptions must be revisited before workload execution is deployed.

On a Mac, a worker started from an SSH session and left running lost its connection to a LAN
address in the first real trial, so a Mac worker must run as a signed background job.

## Invariants and how each is proved

| # | Invariant | Proof |
| --- | --- | --- |
| 1 | Concurrent submissions cannot reserve more than a machine's capacity minus its protected share | Property test on `apply`. TLA+ `NoOvercommit` with two submitters. |
| 2 | A machine that is down or has stale observations gets no new assignment | Property test on `place`. TLA+ `NoAssignToStale`. |
| 3 | A job runs only on a compatible and permitted machine | Property test on `place`. |
| 4 | Protected capacity stays reserved | Property test on `apply`. |
| 5 | A restart does not lose an accepted job | Property test: replay the event log, compare states. TLA+ `AcceptedNeverLost`. |
| 6 | Reservations recover after a failure, and Fleet accepts the result of one attempt only | TLA+ `OneAcceptedAttempt`. Property test over event sequences. |
| 7 | A retry cannot silently repeat consequential work | TLA+ `AtMostOnceNeverRepeats`. Property test over event sequences. |
| 8 | A queued job that fits makes progress when capacity returns | TLA+ liveness `QueuedEventuallyRuns`. Property test on queue order. |
| 9 | Remote execution uses the intended source and returns the right artifacts | Real integration test with two local workers, including the round-trip check. |
| 10 | A decision can be explained from recorded inputs | Property test: replaying `place` on the stored inputs gives the stored decision. |
| 11 | Jobs start only on machines of their trust class, never on `manual` machines, also when the configuration changes after the assignment | Property tests on `place` and on every accepted start. Configuration and wire tests. Integration tests with the real service and worker. TLA+ `TrustMatches`, `ManualNeverChosen`, `StartsWherePermitted`. |
| 12 | A failed cleanup quarantines its machine, whatever became of the job. The quarantine blocks placement, holds the charge, survives a restart under any configuration, and closes only on an operator's clear | Property test over event sequences, against a rule worked out from the events alone. Integration tests with the real service and worker. TLA+ `EveryFailureOpens`, `QuarantineHoldsCharge`, `OnlyOperatorCloses`, `NoAssignToQuarantined`, `NothingAbandoned`, `SettledIsReleased`. |
| 13 | A stop that leaves something behind is a failed cleanup | Integration tests with the real worker. TLA+ `NothingLeftUnseen`. |

Each property test and model has a planted-bug variant that must fail, checked in
`scripts/verify.sh`.

### Limits of these guarantees

- Fleet controls only work that goes through it. Work started another way is seen as outside
  load and slows new admissions, but Fleet cannot stop or move it.
- Admission does not cap a job once it runs. On 2026-12-12 that Mac went from 2 to 44 load
  per core within three minutes of an iOS test starting. The records do not say how much of
  that the test caused. Fleet guards against it by sending a job to a machine with room and
  by sizing the class from measurement, not by limiting the job. A hard limit per job is
  possible on Linux with cgroups and is not possible on macOS.
- A worker that cannot send the list of the artifacts it uploaded still reports the result, and
  the artifacts stay pending. `fleet run` with `--artifact` then waits with no end. This is an open
  defect in the prototype.
- A quarantine opens when the report of the failed cleanup arrives. A cancel or a start that ran out
  frees the capacity before that, so another job can be assigned to the machine in between, and the
  late charge can then take the machine past its capacity. It gets no more jobs until the clear.
  Work that was already assigned there goes on. A changed configuration takes back what has not
  started.
- A changed configuration does not touch an attempt that has started, also when its machine is now of
  another trust class, manual or gone from the configuration. Cancel the job to end it.
- A clear is the operator's word that the machine is clean. Fleet does not check it. A report that
  arrives again after the clear, because its first answer was lost, quarantines the machine again.
- A worker that dies loses what it had not reported. A failed cleanup that the service never heard of
  opens no quarantine. After the crash the reservation of an attempt lasts only while a process of
  it is left, so a resource that only the class probe can see is then missed, unless the worker
  still has a process of that attempt to stop.
- A class probe does not know which attempt a resource belongs to, unless the class writes it to
  use `FLEET_PROBE_ATTEMPT`. When two attempts of the `ios-simulator` class share a Mac and one is
  stopped, a simulator that the other booted after it counts as left, and the Mac is quarantined.
- The charge of a quarantine on a VM that has left the configuration does not count against its
  physical host's budget, because nothing says any more which host that is. It counts again when
  the VM is back.
- The capacity checker in the property tests adds reservations and protected shares against
  total cores and memory. It does not check outside CPU, memory available, swap or disk on
  its own, and the progress checker calls the placement function it tests.
- After a lease runs out, the old attempt and the new attempt of a retry-safe job can both be
  alive for a short time, for example when the old worker is frozen. Fleet guarantees that it
  accepts one result. It cannot guarantee a cut-off process has stopped.
- `fleet resolve --did-not-run` is a person's statement. If it is wrong, an `AtMostOnce` job
  runs twice. Fleet records who made it.
- Tag tracking finds only processes the worker may read, which means the worker's own user, and on
  macOS the ones that it cannot read and can tie to the attempt. These are missed, and a stop then
  reports a clean cleanup while they run:
  - On macOS, a process that closes its inherited files and also leaves the job folder. When that
    process is the job's command itself, a stop reports that it is still running.
  - On macOS, a process that cannot be read, that has left the command's process group, and that no
    scan saw while its parent was still there.
  - On macOS, a process that nothing at all can be told about, when no scan of this run of the
    worker saw it before. A restarted worker does not remember what the earlier run saw, so it can
    miss such a process also in the command's process group.
  - On Linux, a process whose environment cannot be read, such as one that runs a setuid program.
    Reading `/proc` gives the same empty answer for it as for a process with no tag.
  A job that hands work to a system service is covered only when its class has a probe.
  The prototype has a probe for simulators and none for Docker containers.
- On macOS a normal user cannot count runnable threads for the whole machine without starting
  a privileged program. The worker uses the load average, which lags by up to a minute.
- Demand is an estimate. A job that uses more than its class says can still overload a
  machine. The health check then stops new admissions there.
- The physical host budget covers Fleet's guests only. Another tenant on the same Proxmox node
  shows up only if the host itself reports an observation.

## What is reused

| Existing piece | Use |
| --- | --- |
| `inventory/fleet.toml` hosts | Source of machine identity and SSH targets. Scheduling facts go in new optional keys. |
| `Polled<T>` | The same rule: a failed or stale read is never an empty answer. |
| Fleet's fake-boundary tests, proptest setup and must-fail model checks | Same patterns for the new crate. |
| The homelab Prometheus server | History for the overload replay. |
| `heavy-slots` and homelab ADR 0013 | The rule that a lease outlasts its command comes from ADR 0013. `heavy-slots` stays in place and becomes a client of Fleet in a later phase. |
| runner-up | Keeps CI. Fleet sees its jobs as outside load. |

## Out of scope for the prototype

Dashboard views, MCP tools, splitting one job across machines, Colab, shipping Git LFS
objects and submodule changes, a Docker probe, cgroup limits, and any change to T3,
agents-config, CI or review gates. The phased plan covers them.
