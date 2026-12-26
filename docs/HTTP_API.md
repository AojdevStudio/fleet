# Local HTTP API

While the desktop app runs, it serves a read-only JSON API on `http://127.0.0.1:47622`, for
scripts and AI agents on this Mac. Set `RUNNER_DASHBOARD_API_PORT` to change the port, or `0` to
pick a free one. The app writes the URL it bound to
`~/Library/Application Support/dev.runnerdashboard.app/local-api.json`. Turning the API off in
Settings ▸ General takes effect the next time the app starts.

`GET /` lists routes, capabilities, limits and interpretation rules. `GET /v1/openapi.json` is
the OpenAPI 3.1 contract, including JSON Schemas generated from the Rust view types.

## Security

Every route requires a loopback client address and a loopback `Host` header, and rejects any
request with an `Origin` header, so browser pages can't call it. No CORS headers are sent. Only
GET, HEAD and `POST /v1/checks` are accepted. Responses never include tokens or other
credentials; log reads return runner diagnostic output as written by the runner. No endpoint
installs, registers, restarts, retires or decommissions runners, mints runner tokens, or changes
host configuration.

The API has no credential of its own. No read route and no schema entry carries the `broker`
field of the app's FleetView, which holds the Fleet broker's board.

## Routes

| Route | Filters and result |
| --- | --- |
| `GET /` | Capabilities, limits and semantics |
| `GET /v1/fleet` | FleetView, including `issues` and `tailnetDevices`, without `broker` |
| `GET /v1/summary` | Summary (with `hostsByKind`, the host count per kind), organization and tailnet status |
| `GET /v1/machines` | The inventory's hosts; `kind` (`machine`, `node`, `vps`, `storage` or `runner`), `os`, `connection`, `q`, `after`, `limit` |
| `GET /v1/machines/{id}` | One machine |
| `GET /v1/runners` | `machine`, `org`, `activity`, `label`, `repo`, `after`, `limit` |
| `GET /v1/runners/{key}` | One runner; optional `org` |
| `GET /v1/queue` | `org`, `repo`, `label`, `after`, `limit` |
| `GET /v1/desired` | Global `plan` and `hosts`; optional `machine` |
| `GET /v1/monitoring` | Alerts and latest 50 events; optional `machine` |
| `GET /v1/events` | History: `machine` or `machineKey`, `before`, `limit` ([History](#history)) |
| `GET /v1/issues` | `machine`, `category`, `stale`, `muted`, `after`, `limit` |
| `GET /v1/changes` | `since=<revision>`; returns `changed` ([Polling](#polling-and-errors)) |
| `GET /v1/logs` | `runner`, `org`, `lines` ([Logs](#fresh-checks-and-logs)) |
| `POST /v1/checks` | Start a read-only check ([Checks](#fresh-checks-and-logs)) |
| `GET /v1/checks/{id}` | Check status and result |
| `GET /v1/openapi.json` | OpenAPI 3.1 contract |

HEAD works on every GET route and returns headers only.

## Responses and identity

Successful JSON responses carry the route's fields plus `apiVersion: 1`, `source` (`live` or
`demo`), `generatedAt` and `revision` at the top level. Every response that reads a snapshot
also has `X-Api-Version`, `X-Data-Source` and `X-Fleet-Revision` headers; the OpenAPI document
carries its provenance only in these headers.

`generatedAt` is when the snapshot was assembled. Individual `asOf`, `checkedAt` and `stale`
fields describe observation freshness. Missing or stale data doesn't mean zero, idle, healthy
or recovered. `source: demo` identifies fictional observations.

Machine identifiers are resolved in this order: exact `id`, inventory identity (`inv:<host>`
or the inventory host ID), then case-insensitive display name, host or tailnet hostname.
Runner lookup prefers the exact `key`, then a case-insensitive name; `org` can disambiguate
names. Ambiguity returns 409 with `candidates` containing exact IDs. URL-encode IDs and runner
keys, including embedded paths. Prefer stable inventory identities for machine-scoped queries.

## Filters and pagination

Unknown query fields and invalid enum values are errors. The enums are:

| Filter | Values |
| --- | --- |
| `os` | `macos`, `linux`, `windows`, `other` |
| `connection` | `connected`, `stale`, `offline`, `error`, `disabled`, `pending` |
| `activity` | `busy`, `idle`, `offline`, `unknown` (busy and idle need fresh GitHub data) |
| `category` | `alert`, `diagnostic`, `inventory`, `connection`, `runner`, `queue`, `github`, `tailnet`, `storage`, `operation` |

`q` is a case-insensitive substring of a machine's ID, display name or host. Runner `label`
matches observed GitHub labels; `repo` matches the runner's linked current job, not repository
access permissions. GitHub data freshness is visible on each runner.

Machines are the inventory's hosts. A tailnet device outside the inventory is never a machine,
is never contacted over SSH and never raises an alert. A machine joins the fleet when the
inventory gets a `[[hosts]]` entry for it ([FLEET.md](FLEET.md)). `tailnetDevices` in
`/v1/fleet` lists the devices Add host offers, each with `nodeId`, `name` and the
`inventoryEntry` that would add it. It is empty without a loaded inventory and while the latest Tailscale poll failed. The `otherMachines` and
`ignored` fields, `GET /v1/discovered` and the `scope` filter of `/v1/machines` were
removed. A request that still sends `scope` gets 400, and `/v1/discovered` gets 404. Queue scope
metadata (`complete`, `asOf`, `otherQueued`, `stuckAfterSecs`) stays fleet-wide when jobs are
filtered.

## Queued jobs

Each queued job lists `compatibleRunners`: runners with every label the job asks for. A runner
registered to a repository counts only for that repository's jobs. An organization runner counts
for any repository. `compatibleOnline` and `compatibleIdle` count the online and idle ones.
`runnersKnown` is false until GitHub returns a current runner list for the organization (including
after a failed runner poll). While false, the job is never marked stuck and `compatibleOnline` and
`compatibleIdle` are 0, because a missing or failed list says nothing about current runner state;
`compatibleRunners` may still reflect the last good runner list if one was cached earlier.

`stuck` is null while a job waits normally. Otherwise it holds a `reason` and a `detail` sentence:

| `reason` | When |
| --- | --- |
| `otherRepository` | Runners have the job's labels, but each is registered to another repository |
| `noLabelMatch` | No observed runner has every label the job asks for |
| `runnersOffline` | Every matching runner is offline or has no recent status |
| `waitedPastLimit` | A matching runner was already idle when the last job scan began, and the job had waited over `stuckAfterSecs` (30 minutes) by then |
| `unlisted` | GitHub has held a runner-up pool's job for 10 minutes and the coordinator doesn't list it |

A job waiting while every matching runner is working is not stuck. A runner that went idle after
the scan began may have taken the job since, so it counts only after the next scan still sees
the job queued. A runner a scan saw working doesn't count either, until a later runner list
shows it idle. A runner's idle time starts again when its labels change or when runner polls
failed long enough for the list to go stale. A job without a creation time is never
`waitedPastLimit`. Runner-group access isn't in the API, so a job can still wait on a runner the
group doesn't allow. `otherQueued` counts jobs that match no observed runner by label and don't
ask for `self-hosted` or a runner-up pool, such as `ubuntu-latest`. A job that matches only another repository's
runner stays in `jobs` as `otherRepository`.

A job that asks for one of the coordinator's pools has the pool's name in `pool`. The pool starts a
runner for each job, so no runner matches it beforehand, and its only stuck reason is `unlisted`.
`/v1/issues?category=pool` has one issue for each pool with such jobs
([how it is decided](ARCHITECTURE.md#jobs-the-coordinator-never-heard-of)).

`/v1/issues?category=queue` still lists each self-hosted job with no matching runner online, as
before, except pool jobs. Its `detail` is the job's `stuck.detail`, or says a current runner list isn't available. A
job that matches only another repository's runners is now a queue finding too. The desktop leaves that category out of Needs attention, because the job board already
shows every stuck job with its reason.

`/v1/desired` returns each selected host's declaration, plan, blocked reasons, errors, check
timestamps, runner check findings and per-runner desired status. Its global `plan` stays
fleet-wide.

`/v1/issues` is the desktop's attention feed. Each issue has an `action`: one or two
sentences that say what to do, with one line per problem for a grouped issue.
`summary.attention` counts the issues that are not cleared, including unresolved stale or
muted alerts. The UI renders alerts, history storage failures and operation failures in their
own panels, and stuck jobs on the job board. The remaining findings appear under Needs
attention. IDs and entity references support navigation and deduplication.

The user can clear an issue in the desktop app. A cleared issue stays in `/v1/issues` with
`cleared: true` while the same problem lasts, and comes back when the problem changes or
returns after it went away. "The same problem" ignores live values such as free disk space.
`fingerprint` is the opaque value that decides this. Clients should not parse it.
Clearing happens only in the app: this API stays read-only. The app has no Clear for queue
findings, because it doesn't list them under Needs attention.

Lists default to 100 entries and accept `limit=1..200`. Each page has `total` (the full filtered
count) and `nextCursor` (null on the last page). Pass it as `after` on the next request with the
same filters. Lists sort by stable ID; queue cursors contain organization and job ID. These are
live reads, not pinned snapshots: restart list pagination if `revision` changes.

## History

```sh
curl -s 'localhost:47622/v1/events?machine=inv:studio&limit=100'
curl -s 'localhost:47622/v1/events?machineKey=inv:removed-host&before=00000000000000000123'
```

Use either `machine` (resolved against current machines) or `machineKey` (a retained history
identity, including a removed machine). Omit both for all machines. The default limit is 50;
the maximum is 200. Events are newest first. Pass `nextCursor` as exclusive `before`;
`hasMore` and `nextCursor: null` identify the last page. Cursors are 20-digit event IDs.
New events don't move an existing history cursor. Old entries can expire during pagination.

History contains transitions observed while the app was running, within the retention limits
in [ARCHITECTURE.md](ARCHITECTURE.md#event-history-and-alerts). It is not an archive of
completed GitHub jobs. Demo history is separate from the live journal.

## Fresh checks and logs

```sh
curl -si -X POST localhost:47622/v1/checks \
  -H 'Content-Type: application/json' \
  -d '{"kind":"doctor","machine":"inv:studio"}'
# Poll the Location header returned with HTTP 202:
curl -s localhost:47622/v1/checks/RETURNED_ID
curl -s 'localhost:47622/v1/logs?runner=studio-01&lines=200'
```

Check kinds:

- `refresh`: refresh Tailscale and SSH observations. Without `machine`, also refresh watched
  GitHub runners and job scans. A machine-scoped request refreshes SSH for that machine only.
- `inventory`: read GitHub and SSH facts and compare them with the inventory, for all enabled
  inventory machines or the specified inventory machine.
- `doctor`: run the runner checks (read-only prerequisite and configuration checks) for all
  enabled inventory machines or the specified inventory machine.

The response is `202` with `check.id` and `Location`. Poll until status is `completed` or
`failed`. `completed` means collection finished, not that the fleet is healthy: inspect
`result.errors`, `result.issues` and `result.skipped`, as well as per-host observations.
`failed` includes a structured `check.error`. Results carry their own source, timestamp and
revision so they remain interpretable after later polling or a mode change.

Only one HTTP check runs at a time; overlapping requests receive 429 and `Retry-After`. A job
continues after its client disconnects, and waits for overlapping automatic checks before
collecting its requested scope. The registry keeps at most 100 jobs for one hour from their
start; running jobs stay available. Restarting the app clears it. POST bodies are limited to
16 KiB.

Logs require `runner` (key or unambiguous name), optional `org`, and `lines=1..10000`
(default 200). The runner must be declared in the inventory or be its retained legacy runner.
The response contains the last diagnostic log's `text`, `runnerKey`, `machineKey`, `readAt`,
`requestedLines` and `truncated`. Text keeps at most the last 1 MiB, cut at a UTF-8 boundary.
Two log reads may run at once. Arbitrary file paths are not accepted. Checks and logs return
`demo_mode` while demo data is showing.

## Polling and errors

`revision` is an opaque fingerprint of the fleet snapshot excluding `generatedAt`. It changes
when observations, settings or derived freshness change. `GET /v1/changes?since=<revision>`
returns `changed`. Alternatively, keep the `ETag` from a GET and send `If-None-Match` to the
same URL; unchanged representations return 304 with no body. ETags apply to the response,
including its filters, pagination and job state. Demo timestamps advance with each generated
snapshot, so demo revisions can change on every read.

Error bodies contain `code`, a human-readable `error`, `retryable` and `candidates`. Errors from
accepted requests also carry the provenance fields; client address, Host, Origin and method
rejections are returned before a snapshot is read and carry none.

| Code | HTTP status | Meaning |
| --- | --- | --- |
| `invalid_request` | 400, 413, 415 or 422 | Invalid query, JSON, content type or body size |
| `not_found` | 404 | Unknown endpoint, entity or expired check |
| `ambiguous_identifier` | 409 | Use an exact ID from `candidates` |
| `demo_mode` | 409 | Turn off demo data for live troubleshooting |
| `unsupported_target` | 422 | Target can't support this check or log read |
| `busy` | 429 | Retry after the `Retry-After` delay |
| `forbidden` | 403 | Client address, Host or Origin rejected |
| `method_not_allowed` | 405 | Only GET/HEAD and POST /v1/checks are supported |
| `check_failed` | 502 or failed job | A read-only operation failed |
| `internal` | 500 | Snapshot or response processing failed |
