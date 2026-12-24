# Ask about machine health and drift without SSH

Ask an agent "which machines are healthy, and which have configuration drift?" It runs a plan of
read-only checks on each machine, through the T3 environment links you already have, and answers
from receipts. A receipt says what ran, on which machine, when, and what it found.

Nothing here is a service. `collect.py` runs on the machine and needs only Python 3.
`report.py` runs where you ask. Neither changes a machine, and neither falls back to SSH.
Fleet's own SSH checks and your SSH access stay as they are, for bootstrap and recovery.

## Ask

`python3 ask.py plan.json <plan URL> <collector commit> <empty folder>` asks every machine in the
plan once and prints the answer. Add `--json` for the full record with every reply.

The machine you run it on reads itself. For the others it starts one T3 thread on that machine,
the dispatcher. The dispatcher starts one delegate per machine over links that already exist, waits,
and returns the replies. It is an agent, so it can fail or garble a reply. The script then says
`unavailable` or `unknown`. The script starts one dispatcher and never a second.

What holds the dispatcher to its job: every receipt must carry this run's random id, the plan's hash
and the collector's hash, and match its own. So an old reply, a reply for another plan, and one garbled
on the way do not pass. The hash is not a signature: an agent that set out to forge a receipt for this
run could compute it. Nor does the script enforce the rest. That the dispatcher starts one delegate per machine, over the named route, is an instruction to an agent. T3 keeps the
dispatcher's thread and each delegate's thread, where you can check it.

A scheduler such as Swamp can run this one command
in one place, and no other machine needs an account for it.

The plan's `dispatch` block names the asking machine (`here`), the T3 project for the dispatcher,
the provider, model and options for every agent, and the time limit in `seconds`.

## Ask by hand

1. Print the task for each machine in the plan:
   `python3 report.py task plan.json <machine> <collector commit> <plan URL>`. When a source follows a
   branch, add `<source>=<commit>` with the tip you looked up, the same one for every machine.
2. Start one `delegate_task` per machine with that text as `task` and the plan's `route` as the
   target. A route with `via` goes through that machine, which starts the one child.
3. Save each reply unchanged in a run folder. Add one entry per dispatch, in order, to
   `attempts.json`: `{"machine", "at", "outcome", "detail", "receipt"}`. Add `"run"` when the task named a run id, and
   `"tips"` (`{"<source>": "<commit>"}`) when it named branch tips. After the last reply, look each
   tip up again and add `"moved"`: `{}` when none changed, or `{"<source>": "<what changed>"}`. Without it,
   `drift` from that source reads `unknown`.
4. Run `python3 report.py answer plan.json <run folder>`.

`outcome` is `answered` (with the saved reply as `receipt`), `denied` when the machine, T3 or a
permission rule refused, or `unavailable` when nothing answered. After a denial, stop. Do not ask
that machine again by another route. The report uses no answer that came with or after a denial.

## Answers

| State | Meaning |
| --- | --- |
| `healthy`, `match` | The check finished, covered everything it should, and found nothing |
| `fault`, `drift` | The check found something. The findings name it |
| `unknown` | It could not tell: partial coverage, a fact only SSH can read, an unfinished check, or a receipt that is missing, changed, or for another run, plan, commit, collector or machine |
| `stale` | The receipt is older than the plan's `max_age_minutes`. The old state is named |
| `denied` | The machine, T3, a permission rule, or a program the check needs refused. Final for this run. The baseline is shown beside it, and never replaces it |
| `unavailable` | The machine did not answer |

A clean result from a check that tried SSH is `unknown`.

## Show it in Fleet

The app's Overview shows the last saved answer. It reads `fleet-read.json` in the inventory's folder
(`inventory/fleet-read.json` here, which Git ignores) and nothing else. It never starts a check. So
save each answer after you ask:

```sh
python3 ask.py plan.json <plan URL> <collector commit> <empty folder> --json > <inventory folder>/fleet-read.tmp && mv <inventory folder>/fleet-read.tmp <inventory folder>/fleet-read.json
```

`mv` keeps the app from reading half a file. Any other way to save the same JSON works too. The app reads
the checks named `health` and `config`, and matches a machine by its inventory ID, its
`slopalytics` name or its short tailnet name. A name that fits no inventory host gets its own card. The app shows a result older than 30 minutes as
`stale`, with what it was, except a refusal.

## The SSH guard

Each check runs twice at the same time. One run is guarded. The other is the baseline, without the
guard, on the same machine: the same check, or the plan's `baseline_argv` and `baseline_reader`.
The report says when they differ, so it shows whether the guard itself changed a result. Do not
plan a baseline that uses SSH. Compare with an SSH reading in a separate step.

| Guard | What it does |
| --- | --- |
| `kernel` | The check and everything it starts cannot run `ssh`, `scp`, `sftp` or similar programs by any path, and cannot connect to TCP port 22. macOS uses `sandbox-exec`, Linux uses Landlock (kernel 6.7 or later) |
| `path` | Only puts refusing stand-ins first on `PATH`. For a check that will not run in a sandbox, such as macOS `log show` |

Before a check starts, the guard tries to break itself. If it can, the check does not run and the
answer is `unknown`. Both guards record the name of each SSH program called through `PATH`,
never its arguments.

Limits:

- "SSH calls recorded through PATH" counts only calls the stand-ins saw. `kernel` also refuses an
  absolute path and a dial to port 22, but does not record them. Zero recorded calls is not proof
  that a check never tried. Only the check's own output can show such a try.
- `path` does not stop an absolute path or port 22.
- A copy of an SSH program under another name is stopped only at port 22.
- The receipt's hash shows a change on the way back. It is not a signature, so it does not prove
  who wrote the receipt. T3 keeps the command and its raw output in the machine's own thread.

## The plan

Keep the plan and the receipts private. They name real machines, and findings can hold local paths. This one is fictional:

```json
{
  "window_minutes": 5,
  "max_age_minutes": 30,
  "dispatch": {"here": "east", "project": "<T3 project>", "provider": "<provider>", "model": "<model>", "options": {}, "seconds": 540},
  "sources": {
    "settings": {"url": "https://github.com/example/settings.git", "commit": "<full commit>", "paths": ["/checks/"]}
  },
  "machines": {
    "east": {"hostname": "east", "route": {"environmentId": "<T3 environment>", "projectId": "<T3 project>"}},
    "west": {"hostname": "west(-\\d+)?", "workdir": "/Volumes/Scratch", "vars": {"host": "w"}, "route": {"via": "east", "environmentId": "<T3 environment>", "projectId": "<T3 project>"}}
  },
  "checks": {
    "health": {"reader": "host-diagnose", "argv": ["bun", "{src_settings}/checks/health.ts", "--since", "{since}", "--until", "{until}"], "guard": {"Darwin": "path"}},
    "config": {"reader": "config-sync", "argv": ["bun", "{src_settings}/checks/sync.ts", "--check", "{machine}", "--no-ssh"]}
  }
}
```

`hostname` is a pattern for the machine's short hostname. The collector refuses to run anywhere
else.

A source names an exact `commit`, or a `branch` to follow. Pin code with `commit`. Use `branch` for a
source that says how machines should look today, because a pinned one goes stale: once the machines get
a newer version, every one of them reads `drift`. The asker looks up the branch tip once, all machines
of that run use that commit, and the answer and every receipt name it. After the run it looks again. If
the branch moved meanwhile, `drift` becomes `unknown` with that reason, because a machine may already
have the newer version. Ask again then. A report holds one set of commits: a machine asked about others
reads `unknown`. Follow only a branch whose code
the machines already trust, because the check runs it.

Each source is fetched over HTTPS at its exact commit into a temporary folder, which is
removed at the end. `{since}` and `{until}` bound a window that ends one minute before the start.
The readers are in `collect.py`: `host-diagnose`, `swamp-host-diagnose` and `config-sync`.

## Test

`python3 -B -m unittest discover -s integrations/read-checks -p 'test_*.py'`, also part of
`scripts/verify.sh`. The tests use this machine's real guard and contact no other machine.
