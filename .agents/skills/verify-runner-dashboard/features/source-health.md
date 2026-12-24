# Source health on the runner overview

Under the runner overview's heading, one line names each data source and how old its latest good read
is: `Tailscale`, `GitHub <login> runners` and `GitHub <login> jobs` for each account, and `Pools`
when a coordinator is set. Every source has its own deadline, so a slow or dead source never
blocks or blanks the others (#39). A failing source turns red and reads `<Source> failing, last
good <age>`, with the error on hover, while the app keeps its last good data. SSH health and
Slopalytics are not on this line: SSH shows per machine, and Slopalytics on the machine's
`Recording` section.

## Sub-features

- `sources-line` lists each source with the age of its last good read.
- `sources-failing` marks a failed source red, keeps its last good age, and puts the error in its
  tooltip.
- `sources-isolated` keeps the other sources fresh while one fails.

## How to get to it (user POV)

- Open the runner overview. The line sits under `Runner overview` and the counts.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- No source fails in the fixture.

- **The line.** Run `$V browser click '[data-nav="runners"]'` and `$V browser get text main`.
  It has `Tailscale`, `GitHub acme-demo runners`, `GitHub acme-demo jobs` and `Pools`, each
  followed by `just now` or an age, joined by ` · `.
- **Nothing failing.** Run `$V browser get count 'main p .text-bad'`. It prints `0`.
- **Proof.** `$V capture source-health overview`.

Desktop, live fleet: the same names show with ages under a minute or two. A source that fails
during the run (for example the coordinator unreachable) turns red with `failing, last good`
while the others keep updating. Never make a source fail on purpose on a real machine.

## Gotchas

- The line has no stable handle. Match its text inside `main`.
- Ages grow while you read. Assert names and the `failing, last good` wording, not ages.
- `GitHub <login> jobs` is left out for an account whose repository scope is `none`.
