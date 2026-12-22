# Place a T3 child before it starts

The [automatic T3 prototype](../integrations/t3/README.md) lets an agent use
ordinary `delegate_task` for shared research and review. At submit, T3
decides inside a 5 second budget where the delegate runs. On a peer grant it
can use, it records the task, launches the child there and returns the
result. A grant it cannot use, because it came late or names another machine,
provider or model, leaves the slot held and the delegate on the parent's
machine. Every other outcome also runs the delegate there, through T3's
ordinary path. It needs a patched parent and patched peers. It is off by
default. An unmodified T3 installation does not call Fleet automatically.

The parent's checkout must be clean, because uncommitted edits cannot travel. A
peer qualifies when its repository holds the parent's commit, on any branch,
clean or dirty. It needs a T3 project for the repository and a remote that
serves the commit without asking for credentials. A delegate whose commit a
peer does not hold yet stays on the parent's machine, and the peer fetches the
commit for a later one. A placed child runs in a new worktree at the commit,
which the peer's own cleanup settings remove. A child whose worktree setup
fails fails the delegate, which never falls back to the parent's machine. The
prototype's README lists [what a peer needs and what it
costs](../integrations/t3/README.md#what-a-peer-needs).

The rest of this page describes the lower-level protocol for a trusted caller
that drives each step itself. Fleet never sees the prompt. Direct launches,
scheduled tasks, ordinary drafts, native subagents and existing threads stay
outside this path. A separate `fleet run` still places an expensive command.

## Configure a test

Add this to the service TOML. The names below are fictional. Use the environment
IDs from `t3_environment_links`. Only list projects the machine may handle. Set
the environment limit to zero for an offline or protected machine. Group guests
on one physical machine under the same host. The host limit bounds grants made
through this service, independent of how much capacity the guests report.

```toml
[threads]
cores_per_thread = 1
mb_per_thread = 1500
# Optional lifetime of an unconfirmed hold before it expires and frees capacity.
# Defaults to 1800000 ms (30 minutes). Valid range: 1 to 604800000 ms (7 days).
hold_ttl_ms = 1800000
# Optional maximum positive skew (stored broker_clock high-water mark minus wall clock)
# before warning and refusing new grants. Defaults to 60000 ms (60 seconds). Valid range: 1 to 604800000 ms.
max_clock_skew_ms = 60000

# Optional fleet-wide concurrent hold caps per provider prefix (the part before `/` in `model`).
# Providers not listed here stay uncapped by provider limit. Set a provider to 0 to block all grants.
[threads.providers]
provider-a = 4

[threads.hosts.rack]
limit = 2

[threads.hosts.rack.environments.east]
limit = 3
protect_cores = 2
protect_mb = 3000
projects = ["example.org/team/project", "scratch"]
```

`hold_ttl_ms` is optional and defaults to `1800000` ms (30 minutes). Config load validates that it
is between `1` and `604800000` ms (7 days). `max_clock_skew_ms` is optional and defaults to `60000`
ms (60 seconds, valid range `1` to `604800000` ms). `[threads.providers]` is optional. Existing
configurations without those fields continue working unchanged. Provider names must be nonempty,
with no surrounding whitespace and no `/`.

These are trial budgets for light work. Measure them before rollout. To disable
new grants, set limits to zero. Keep the same data directory and finish pending
holds before removing the section. Use one service for all participating parents.

## Reserve

Send one JSON request to `fleet thread` on stdin, or POST it to `/v1/threads`
with the existing Fleet client credentials. This example uses a live timestamp
with fictional sample values for a local test only.

```sh
fleet thread <<JSON
{
  "op": "reserve", "key": "parent-42/research-1",
  "project": "example.org/team/project", "model": "provider/model",
  "samples": {
    "east": {
      "at_ms": $(date +%s)000, "healthy": true, "active": 1,
      "cpu_count": 8, "cpu_used_percent": 20, "available_mb": 9000,
      "projects": {"example.org/team/project": "project-id"},
      "models": ["provider/model"]
    }
  }
}
JSON
```

The trusted parent builds the samples. Read the following in parallel for each
reachable environment. Omit the machine on a failed, incomplete or ambiguous read.

1. Record the read start in Unix milliseconds. Use `t3_environment_read` for CPU
   count, CPU used (round up), and available GB (multiply by 1000 and round down).
   Require healthy pressure readings, adequate disk, and any required physical
   host health checks. Never substitute a VM ceiling or unallocated host resources.
2. Count preparing, queued, starting, running and waiting threads in
   `t3_thread_list` across all projects, including subagents. Read all pages.
3. Read all pages of `t3_project_list`. Match exactly one active project by
   `repositoryIdentity.canonicalKey`. For independent work without a checkout,
   use the designated scratch project. Never substitute scratch for a missing repo.
   Locally, only offer the parent's project. Check that the requested provider and
   model can run on the destination. Only include confirmed choices in `models`.
4. For work tied to local edits, an exact revision or a tool, omit every target
   where that requirement is unverified. A repository key alone cannot prove it.

The service rejects stale or future samples at admission. It extracts the
provider key from `model` (the part before `/`, or the whole string when there
is no `/`). If `[threads.providers]` sets a limit for that provider, the service
counts all currently active held slots across every environment for the same
provider inside the same atomic reservation transaction. When active provider
holds reach or exceed that limit (including `limit = 0`), no remote environment
is granted and every otherwise-eligible environment records the `provider_limit`
verdict. Unconfigured providers remain uncapped by provider limit. Completing
(`finish`) or withdrawing (`not_started`) a hold frees its provider slot.

For eligible machines below the provider cap, the service subtracts protected
CPU and memory from idle cores and available memory, divides by the per-thread
budgets and subtracts holds. It also checks active threads plus holds against
the environment limit. A visible child may count twice. The largest remaining
slot count wins, capped by the physical host budget. Ties use sorted host then
environment IDs. Inspect each machine's verdict in the response.

### Let the caller keep the work

A caller that can run the work on its own machine may add
`"local": "<its environment ID>"` to a reserve. The ID is a string of 1 to 200
bytes with no surrounding whitespace, and it need not be in the policy. An
explicit `null` is refused. Leave the field out to use the old path. To a
reserve that carries a valid `local`, Fleet never answers `waiting`. It decides
as usual. If its choice is another environment, it
grants that environment and answers `launch` as usual. If its choice is the
`local` environment, or no machine qualifies (including when a
`[threads.providers]` cap is reached), it saves the decision with every
verdict, holds nothing and ends the key:

```json
{"key":"parent-42/research-1","state":"ran_locally","environment":"laptop"}
```

When a provider cap is reached, Fleet never grants a remote slot. Without
`local`, the broker answers `waiting` with `provider_limit` verdicts. With
`local`, it still never answers `waiting`: it records the `provider_limit`
verdicts, holds nothing (so `ran_locally` does not count toward broker provider
holds), and answers `ran_locally`.

`ran_locally` means Fleet left the request to the caller's own machine and
holds nothing for it. Fleet does not know whether a child started there. For a
request without `local`, the text of a refusal can differ from an older
broker's. For example, the error for an unknown field now lists `local` among
the expected fields.

Update the broker before any caller that sends `local`, because an older broker
refuses the unknown field. Fleet creates the `ran_locally` table in the same
write as its first `ran_locally` record. After the first `ran_locally` record,
running an older broker against that store is not supported. An older broker
does not read the table, so it takes a `ran_locally` key for `waiting`. A plain
reserve on that key then decides again and can grant a slot and launch work for
a request that had already ended on the caller's machine.

A caller that sends `local`, never sees the reply to a reserve that Fleet
granted, and goes on to its ordinary dispatch runs the work itself, so the slot
stays held with no child until `hold_ttl_ms` elapses (default 30 minutes), at
which point the hold expires and frees its capacity. The [board](#read-the-board)
lists live holds in `holds` and expired holds under `totals.expired`.
`not_started` returns a live slot before expiry, and Fleet takes the caller's
word that no child runs for it.

Fleet refuses a request before it writes any record. An unknown field, another
project or model for a known key, a malformed key, `local` or model, and thread
routing switched off all leave the stored records as they were. A refused first
request to a new broker can leave an empty store file.

## Act on the reply

- `launch` returns a single-use `target` with `environmentId`, `projectId`,
  `providerInstanceId` and `model`, together with a monotonically increasing
  `fence` integer for the hold. Immediately pass `target` to `delegate_task`
  with the same key as `clientRequestId`, role research or review, and shared
  isolation. Keep the original model options. Do not launch on another machine
  if T3 refuses. Linked delegates run in the destination project's checkout.
- `waiting` has no target. On a completion or capacity change, repeat reserve
  with fresh samples and the same key. The parent drives retries. No background
  process launches waiting work, and no ordering guarantee applies.
- `ran_locally` means run the work on the caller's own machine. The key is
  final. A later `reserve` that Fleet accepts returns `ran_locally` with the
  saved environment. A `reserve` with another project or model is refused.
  `status` returns the state and environment with the saved evidence. `finish`
  and `not_started` on it are refused, since it holds nothing.
- `held`, `expired`, `withdrawn` or `finished` means do not launch. Query the
  last decision with
  `echo '{"op":"status","key":"parent-42/research-1","allow_expired":true}' | fleet thread`.
  Stored targets in evidence are historical. For legacy callers that omit
  `allow_expired` (or pass `false`), `reserve` and `status` answer `withdrawn`
  for an expired hold so unchanged T3 clients decode it cleanly without
  launching: a recovering follower treats `withdrawn` as a closed placement,
  whereas an initial decision returns to ordinary local execution. Callers that
  understand the `expired` reply state opt in with `"allow_expired": true`.

After T3 delivers a terminal result, verify the environment, project, child
ID and executed model. Then send the actual child ID, optionally including the
`fence` returned by `launch`.

```sh
echo '{"op":"finish","key":"parent-42/research-1","child":"child-id","fence":1}' | fleet thread
```

Only the parent can attest completion. Every granted hold records its grant
time (`granted_ms`), its fixed deadline (`expires_at_ms = granted_ms + hold_ttl_ms`
at the moment of grant), and a strictly increasing `fence` in SQLite. Changing
`hold_ttl_ms` later never changes the deadline of an existing hold. A broker
request reads the clock only after acquiring its SQLite `BEGIN IMMEDIATE` lock
(the board reads a snapshot and takes no write lock), and write transactions persist a monotonic clock high-water mark in
`broker_clock` (`effective_now = max(wall_clock, high_water_ms)`). Only
committed clock readings are monotonic: a read-only call or refused write never
advances `broker_clock`. On a forward clock jump, holds expire early, which is
the safe direction (freeing capacity rather than double-granting or extending a
hold past its lifetime), and the committed high-water mark pins broker time
until the wall clock catches up or an operator recovers it offline.

Clock-skew detection, bound, and recovery:
- **Detection:** `GET /v1/threads` exposes `clock_skew_ms = max(0, high_water_ms - wall_clock)`.
  Whenever `clock_skew_ms > max_clock_skew_ms` (default `60000` ms), both board
  reads and thread transactions log a `WARN` event naming the mark, wall clock,
  skew, and threshold.
- **Bound:** while `clock_skew_ms > max_clock_skew_ms`, the broker refuses all
  new grants (answering `waiting` without `local`, or `ran_locally` with
  `local`, even if samples carry timestamps synchronized to the future mark)
  and records a `clock_skew` object explaining why in both the stored decision
  evidence and the reserve response `evidence`. Existing expired holds stay
  expired and late `finish` / `not_started` reports are still refused without
  mutating the store; live holds can still finish or withdraw normally.
- **Offline recovery:** once the host clock has been verified, stop `fleet serve`
  and inspect the mark with
  `fleet thread-store --config <service.toml> reset-clock` (dry run by default).
  It shows `high_water_ms`, `wall_now_ms`, `clock_skew_ms`, the count of
  stamped expired holds, and every live hold whose deadline depends on the
  skewed mark. Run with `--apply` to reset `broker_clock.high_water_ms` to
  `wall_now_ms`, read after the command holds the store's write lock. Resetting
  is safe only when the store has durable `expired_ms` columns (the command
  refuses otherwise). It stamps any past-mark unstamped hold expired in the same
  transaction.
  Durably stamped holds (`expired_ms IS NOT NULL`) remain expired forever
  regardless of `high_water_ms`. Live holds that were granted under a skewed
  clock keep their stored `expires_at_ms` until finished or withdrawn.

In the same write transaction that first treats a hold as expired in order to
reclaim capacity, commit another write, or answer a repeated `reserve` on that
expired key, the broker stamps `expired_ms` on the row. Once `expired_ms` is
set, the hold is expired forever: no clock rollback, restart, or longer
`hold_ttl_ms` can make it count as live again or let a late `finish` or
`not_started` succeed. A `finish` or `not_started` report for an expired hold
(whether `expired_ms` is already stamped or `effective_now >= expires_at_ms`)
or carrying a mismatched `fence` is refused without changing any stored data.
(In a store that someone switched to WAL, SQLite may still fold the `-wal` file
in when it closes.) Omitting `fence` remains accepted on live holds so unpatched T3 clients
continue to work until T3 is updated to echo the fence.

Write vs. read paths:
- **Writes** (take `BEGIN IMMEDIATE`, migrate/backfill missing metadata, stamp
  `expired_ms` on past-deadline holds, advance `broker_clock.high_water_ms`):
  `reserve` when deciding a new or waiting key (`launch`, `waiting`,
  `ran_locally`), `reserve` on an existing hold that has just reached its
  deadline, `finish` transitioning a live hold to `finished`, and `not_started`
  transitioning a live hold to `withdrawn`.
- **Read-only** (never write the database): `GET /v1/threads` (the board),
  `status`, `reserve` on an already-decided non-waiting key whose durable state
  does not change, idempotent retries of an already-finished `finish` or
  already-withdrawn `not_started`, and every refused request.

Because `GET /v1/threads` and `status` classify holds from durable database
state (`expired_ms`) rather than recomputing from the wall clock, reads can
never observe a revived hold: a hold that no write transaction has expired has
not had its capacity reclaimed, so showing it as `held` is accurate, and once a
write transaction stamps `expired_ms` it never becomes live again. Reads show it
as `expired`. After `prepare-downgrade --apply` they show it as `withdrawn`,
because that marks it for an older broker, and late reports on it stay refused.

Important limitation: the current T3 client reports only terminal completion
and does not renew or heartbeat holds while a child runs. A child that
legitimately runs longer than `hold_ttl_ms` loses its broker reservation while
it is still running, its late `finish` report is refused, and a delayed launch
can start after its hold was already reclaimed. In those cases, real host or
provider load can exceed the configured broker limits. Use unique keys across
parents. A trusted caller could submit wrong inputs or release a hold early.
Neither this protocol nor T3 guarantees that all subprocesses have stopped.
Worker jobs and thread grants have separate budgets. They share no atomic
resource limit.

A trusted dispatcher that can prove it never started the child may send
`{"op":"not_started","key":"parent-42/research-1","environment":"east","fence":1}`
(`fence` optional for unpatched callers). The named environment (and `fence`,
when provided) must match the live hold. The key stays `withdrawn` across
restarts and can never launch again. Never infer this from a timeout, a missing
thread or an empty result. A withdrawn or expired key has no child to finish.

## Read the board

`GET /v1/threads?limit=50` shows what the broker recorded. It requires a
`client` bearer token (a legacy top-level `token_file` grants `client` only). It
reads the store and never writes it. With no `[threads]` section it fails with
`Thread routing is disabled.`

- `now_ms` is the broker's clock, read inside the same database snapshot as the
  records. A record's age is `now_ms` minus its `decided_ms`. A record dated
  after `now_ms`, as when the broker's clock stepped back, has no age. Never
  measure an age from the reader's own clock.
- `clock_skew_ms` is the positive difference `max(0, high_water_ms - wall_clock)`
  in milliseconds (`0` when the stored high-water mark is at or behind the wall
  clock). When it exceeds `policy.max_clock_skew_ms`, the broker logs a warning
  and refuses new grants until recovered offline.
- `policy` is the `[threads]` section in force: the per-thread budgets, any
  configured `[threads.providers]` caps, each group with its limit, and each
  environment with its limit.
- `holds` names every key that holds a slot, with its environment. It is
  complete, whatever the limit.
- `providers` lists each configured provider and each provider that currently
  holds a slot, sorted by name, with `{ "provider", "limit", "holds" }` (`limit`
  is `null` for unconfigured providers). It is complete across all environments,
  whatever the `limit` query parameter, and omitted when empty.
- `totals` counts every stored request, whatever the limit: `requests`,
  `waiting`, `held`, `expired`, `finished`, `withdrawn`, `ran_locally`, and
  `future_dated` (requests decided after `now_ms`).
- `requests` lists the newest decisions first, at most `limit` (1 to 500,
  default 50). Each has its `key`, `project`, `model`, `state`, the
  `environment` the broker granted (`null` if none, and the caller's own
  environment for `ran_locally`), `decided_ms` and the
  `verdicts` of that decision, by environment ID.

`decided_ms` is the time of the last decision the broker recorded for the key.
A reserve the broker accepts for a waiting key records a new decision. A
reserve it refuses, such as one with another model for the same key, records
nothing. For a key that holds a slot, a repeated reserve returns the saved hold
and changes nothing, so it stays the time the slot was granted. The verdicts
are a record of that decision. They can name environments the policy
no longer has.

Each `state` is what `status` with `"allow_expired": true` answers for the key:
`waiting`, `held`, `expired`, `finished`, `withdrawn` or `ran_locally`. A
granted launch stays `held` until it finishes, is withdrawn, or is durably
expired by a write transaction once `expires_at_ms` has passed (becoming
`expired`). Without `"allow_expired": true`, `status` and `reserve` answer
`withdrawn` for an expired hold so unchanged T3 clients decode it safely.
`waiting` only means the broker's last decision for the key was to wait. The
broker does not know whether the caller will ask again, however long ago that
decision was.

Read the board with care:

- A board that reads does not mean any T3 server is sending requests. The
  broker answers it while no request reaches it (an unpatched T3, no projects
  opted in, or a wrong token, refused before anything is recorded) and while
  every limit is zero.
- The broker has no live machine readings. It takes none of its own, and the
  samples a parent sends are not kept on the board.
- `holds` against a limit is not what admission would grant. Admission also
  counts each machine's active threads and its live reading, and the group
  limit is shared.
- A held slot means the broker granted it, not that T3 started the child. T3
  may have lost the reply.
- A board read briefly blocks a reserve's commit while it copies the stored
  rows. The largest values seen, at commit 40e8d38 in a debug build with 20,001
  records and reads running back to back, before later changes: a reserve took
  at most about 0.1 seconds, against about 6 milliseconds alone. The tests no
  longer time this. They prove the read lock ends when the copy is done.
- A read's memory grows with the number of stored records and the size of their
  verdict maps, not with the size of the policy.
- Upgrade order: upgrade the desktop board reader before upgrading the broker,
  because an older desktop reader rejects the new `hold_ttl_ms` and
  `max_clock_skew_ms` policy fields as unknown.
- A store from before withdrawals, with no `withdrawn` table, reads with no
  withdrawn keys. A store with no `ran_locally` table reads with no keys in
  that state, and the broker creates that table with its first `ran_locally`
  record. A store from before hold leases (the released format: no
  `granted_ms`, `expires_at_ms`, `fence`, or `expired_ms` columns, or rows
  inserted with `granted_ms IS NULL` and `expires_at_ms IS NULL`) reads active
  legacy holds as live without expiring them immediately; on the first write the
  broker adds any missing columns, creates `broker_clock`, and backfills each
  such hold with `granted_ms = now`, `expires_at_ms = now + hold_ttl_ms`, and
  monotonic fences.
- A store written by an unreleased development build (commit `ebd5116`) records a
  hold's grant time but no deadline: `requests` has `granted_ms` and no
  `expires_at_ms`, or a row has a `granted_ms` and no `expires_at_ms`. It can't
  say whether such a hold already lost its slot, so the broker's reads and
  writes, `prepare-downgrade` and `reset-clock` all refuse it and change no data
  in it. SQLite itself may still fold a leftover `-wal` file into the store when
  it closes, if someone switched the store to WAL. Fleet never does. To start an
  empty store, stop `fleet serve` and everything else that has the file open, then
  move the file aside together with any `-wal`, `-shm`, or `-journal` file beside
  it, because those can hold saved data. The new store won't know about any slot
  the old one held.
- Downgrade and re-upgrade: a pre-lease (`main`) broker does not read
  `expired_ms` and counts stamped expired holds as live holds (answering
  `waiting` and allowing late `finish`). Before downgrading, stop new
  submissions, drain and finish or withdraw every live hold, stop `fleet serve`,
  and run `fleet thread-store --config <service.toml> prepare-downgrade` (dry
  run) followed by `--apply`, which records every stamped expired row in
  `withdrawn` (refusing while live holds remain) so the pre-lease broker treats
  them as closed and holds zero capacity for them. After downgrade, an older
  broker writes new holds with `NULL` lease metadata; if re-upgraded later, the
  new broker backfills every live hold with `NULL` metadata on the next write
  by the same safe rule even when all columns already exist. A store with tables
  but no `requests` table is an error.

## Bounded model and trace replays

`.agents/skills/verify-fleet-scheduler/model/ThreadPlacement.tla` checks the
broker's lease, fencing, clock, and capacity rules with `everystate` (`sh scripts/verify-models.sh`).

- **Bounds:** 2 distinct keys (`"a"`, `"b"`), 1 shared host slot, wall clock in
  `0..2` (stepping forward or backward), `hold_ttl_ms` in `{1, 2}` (changeable
  between steps), at most 1 restart, 1 pending lock-contended `Finish` request,
  and at most 3 grants per trace.
- **Not covered by these bounds:** schema migration and the refusal of the
  unreleased format (covered by regression tests in
  `crates/fleet-sched/src/service/threads_tests.rs` rather than the model),
  more than two concurrent keys, multi-slot hosts, multiple providers, SQLite
  file corruption or disk-full failures, and whether a remote T3 child process
  is still running after its hold expires.

Each planted-bug configuration fails for its named trace-derived invariant, and
a named Rust regression test in `crates/fleet-sched/src/service/threads_tests.rs`
replays the counterexample sequence against the real SQLite broker and asserts
the implementation refuses or preserves the invariant:

| Configuration | Violated invariant | Replay test |
| --- | --- | --- |
| `ThreadPlacementSplit.cfg` | `HostBound` | `replay_thread_placement_split` |
| `ThreadPlacementStale.cfg` | `FreshOnly` | `replay_thread_placement_stale` |
| `ThreadPlacementLost.cfg` | `OneGrant` | `replay_thread_placement_lost` |
| `ThreadPlacementRedecide.cfg` | `TerminalStays` | `replay_thread_placement_redecide` |
| `ThreadPlacementSteal.cfg` | `LocalNeverLaunched` | `replay_thread_placement_steal` |
| `ThreadPlacementRevive.cfg` | `ExpiredNeverRevived` | `replay_thread_placement_revive` |
| `ThreadPlacementStaleReport.cfg` | `StaleReportRefused` | `replay_thread_placement_stale_report` |
| `ThreadPlacementNoFence.cfg` | `FenceMonotonic` | `replay_thread_placement_no_fence` |
| `ThreadPlacementRecomputeClock.cfg` | `ExpiredNeverRevived` | `replay_thread_placement_recompute_clock` |
| `ThreadPlacementRecomputeTtl.cfg` | `ExpiredNeverRevived` | `replay_thread_placement_recompute_ttl` |
| `ThreadPlacementPrelockClock.cfg` | `StaleReportRefused` | `replay_thread_placement_prelock_clock` |
| `ThreadPlacementDecreasingFence.cfg` | `FenceMonotonic` | `replay_thread_placement_decreasing_fence` |
| `ThreadPlacementNoExpiry.cfg` | `PastDeadlineReclaimed` | `replay_thread_placement_no_expiry` |
