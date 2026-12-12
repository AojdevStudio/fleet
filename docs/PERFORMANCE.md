# Performance

The app stays open all day, so launch time and idle cost matter more than peak speed.
`scripts/perf/measure.ts` measures both on a Mac. Runtime numbers stay local, because they move
with the network and with whatever else is on the screen. Only the bundle size is checked in CI.

## The harness

```sh
bun scripts/perf/measure.ts --app "<target>/release/bundle/macos/Runner Dashboard.app" --demo
bun scripts/perf/measure.ts --app "<app>" --inventory <your fleet.toml> --phases launch,refresh,idle,cadence
```

Each launch uses a new, empty HOME and API port 0, so it never touches your settings, history or
running copy. It reads GitHub with your `gh` login and SSH with your existing keys. The only POST
it sends is a read-only `refresh` check. It quits each app it starts, and only that one.

| Phase | Measures |
| --- | --- |
| `launch` | Cold launch to the local API, then to the first tailnet, SSH machine, GitHub runners and jobs, and to every machine (`/v1/fleet`, read every 50 ms) |
| `refresh` | One `POST /v1/checks` refresh, and when each source's read finished |
| `idle` | CPU and RSS each second for 2 minutes: the main process, and the whole app (its WebKit helpers and ssh children) |
| `cadence` | How often each source's observation time moves |
| `bundle` | JS and CSS in `dist/assets` (`scripts/bundle-size.mjs`), the `.app` and the binary |

CPU is percent of one core. The script launches through `open`, as the Dock does, because only
then does macOS count the WebKit helpers as the app's. Before you compare two builds, run them
alternately (before, after, before, after), because other windows and the network move the idle
and refresh numbers between runs.

## Measured base (2026-12-11, M5, 4 machines, 10 repositories)

| Measure | Value | What limits it |
| --- | --- | --- |
| Launch to API and tailnet | 0.23 s, 0.29 s | Process start |
| Launch to first machine, all machines | 1.6 s, 1.8 s | The health script samples CPU for 1 s (`top -l 2 -s 1`, `sleep 1`) |
| Launch to first jobs | 1.7 s | GitHub round trips: one per repository, 4 repositories at a time, then each run's jobs |
| Manual refresh | 1.6 s | The machine read, as above |
| Idle, whole app | 1.8 % CPU, 295 MiB | WebKit: the one-second clock that moves ages, and a page render for each pushed view (about 23 a minute) |
| Idle, main process | 0.4 % CPU, 114 MiB | Polling and the five-second re-derive |
| Web bundle | 460 KB JS, 33 KB CSS | Budget in `scripts/bundle-size.mjs`, checked by `scripts/verify.sh` |

## Measured but not changed

About 13 of the 23 pushes a minute carry nothing new but `generatedAt`: the five-second
re-derive between polls. Skipping them saved about 0.13 % of one core in WebKit (alternating
runs, 1.02 % to 0.89 % for the WebContent process). Each way to skip them changes something a
user sees: the "Updated" age in the header stops moving, or a view that arrived out of order
stays up to the next poll instead of 5 seconds. That trade is a design call, so it waits.

