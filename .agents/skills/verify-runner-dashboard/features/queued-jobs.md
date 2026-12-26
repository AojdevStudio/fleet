# Queued jobs

Queued jobs lists every self-hosted job waiting for a runner, oldest first. A stuck job says
why it waits in one sentence: only another repository's runners match, an idle match let it
wait over 30 minutes, no runner has its labels, or every match is offline.

## Sub-features

- `queue-open` opens the page and shows the queued-job count in the sidebar.
- `queue-list` lists each job with its name, workflow, repository and requested labels.
- `queue-stuck-reasons` shows one sentence for each stuck reason.
- `queue-waiting` shows a waiting job that is not stuck.
- `queue-send-to-t3` offers `Send to T3` on each stuck job. The runner overview's `Stuck` column has it too.
- `queue-prioritize` shows a `Prioritize` toggle on each job from an open pull request, pressed
  (`Prioritized`) when the pull request has the `fleet-priority` label. The runner overview's columns,
  `Running now` included, have it too.

## How to get to it (user POV)

- Choose `Queued jobs` at the top of the sidebar. Its count is the number of queued jobs.
- Press `ArrowDown` once from the Runner overview.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The fixture has 8 queued jobs: `Dependabot`, `migrate-check`, `train-small`,
  `package` and `release notes` (both lost by the `central-linux` pool), `package (windows)`, `integration` and `ui-tests`.

- **Sidebar entry.** Run `$V browser click '[data-nav="queue"]'`. The breadcrumb reads
  `Fleet` › `Queued jobs`, the snapshot has `heading "Queued jobs"`, and the sidebar row reads
  `Queued jobs 8`.
- **Keyboard entry.** Run `$V browser click '[data-nav="runners"]'` and
  `$V browser press ArrowDown`. The breadcrumb reads `Fleet` › `Queued jobs`.
- **Stuck reasons.** Run `$V browser get text main`. It contains each sentence:
  - `Dependabot`: `Only runners registered to other repositories have its labels.`
  - `migrate-check`: `An idle runner matches it, but it has waited over 30 min.`
  - `train-small`: `No runner has the labels self-hosted, gpu, a100.`
  - `package (windows)`: `Every runner that matches it is offline or has no recent status.`
  - `package` and `release notes`: `GitHub has held it for over 10 min, and the runner-up coordinator doesn't list it.`
- **Waiting, not stuck.** The same text lists `integration` and `ui-tests` without a `Stuck`
  badge.
- **Proof.** Run `$V capture queued-jobs queue`. The text file holds all five reason sentences.
- **Send to T3.** The same text has `Send to T3` six times, once per stuck job, and the waiting
  jobs have none. Run `$V browser find text "Send to T3" click`. The preview can't start a
  thread, so the first stuck job shows `Fleet starts T3 Code threads only from live data in the
  desktop app. Copy the brief instead.` with `Try again` and `Copy brief`. Run `$V capture queued-jobs send-to-t3`.
- **Prioritize.** Run `$V browser snapshot -c -s main`. `integration` has `button "Prioritized"`
  and `ui-tests` has `button "Prioritize"`, both disabled in the preview. No other job has one.
  The text has the note that starts `Prioritize adds the fleet-priority label` and the line
  `1 queued job matches no self-hosted runner`. Both show with this fixture. Run
  `$V capture queued-jobs prioritize`.

## Gotchas

- Waiting times grow from page load. Assert the job names and reason sentences, not times.
- Each job links to GitHub. Never choose a job name that is a link, or an `Open … on GitHub`
  button.
- The runner overview's `Stuck` column shows the same four jobs. A pass there does not prove this page.
- A send in the desktop app runs `t3 thread start` on this Mac. The preview never reaches it.
  The Rust test `crates/fleet/tests/t3_send.rs` proves that path with a fake `t3`.
- Prioritize writes a GitHub label only in the desktop app with live data. The preview never
  writes. `crates/fleet/tests/github_reliability.rs` proves the write with a fake GitHub.
