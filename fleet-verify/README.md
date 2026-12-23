# Fleet Verify

Someone with write access comments `/verify` on a pull request. Fleet Verify builds that exact commit on a
disposable machine, tests the app the way people use it, and puts an advisory check on the commit. The check
never fails a pull request.

It runs without the desktop app and shares no code with it. To move it elsewhere, take this folder and the two
lines that name it in `tsconfig.json` and `vite.config.ts`.

## One run

1. GitHub sends the comment to the listener. The listener checks GitHub's signature over the raw bytes, the
   repository allowlist, that a person wrote exactly `/verify`, and that this person can write to the repository.
2. It pins the pull request's head commit and the commit it branched from. The pull request must come from the
   same repository and target its default branch.
3. It creates a Factory Cell with the homelab's own script. It checks that the firewall is on and that the Cell cannot
   reach private services which are up at that moment. Only then does source code go in.
4. The Cell builds the two commits as two separate users, then hands the files to root. Each running app gets a
   throwaway identity and one writable folder. It cannot change either version, read the tester's files, or connect to
   another app. Every tester gets its own app with an empty database.
5. Two testers work at the same time and cannot see each other:
   - **Guided.** The recipe's script does the same task in both versions and checks the content, the preview and the
     downloads. A model then looks at the results with the recipe's guide. When the old version has a verification
     skill for the app, its text goes to this tester. The pull request's own copy is never used.
   - **Explorer.** A model with a normal user's goal and a browser. It gets no diff, no guide and no hint.
6. The explorer's report is frozen with a hash. After that, a third fresh model compares every finding with the
   old version: regression, existing problem, test setup, or not reproduced.
7. The Cell turns itself off, through a key that only this Cell trusts. The check gets the result and a link to the
   private evidence page and recordings.

One comment makes at most one job, and one commit has at most one unfinished job. Jobs run one at a time. The command is
saved before GitHub gets its answer, and the result is saved until GitHub takes it, so an outage or a restart loses
neither. A run that a restart interrupted ends as blocked and its Cell is stopped.

A part that failed, was not seen, was not judged, was not uploaded or was not cleaned up makes the result blocked, never
passed.

## How a tester proves that it looked

The tester tool returns each screenshot or PDF page as an image. It draws a random code above the image and never
sends that code as text. Testers cite the codes. The host then checks that the exact image bytes are in the model's
transcript, that every cited code belongs to one of them, and that no code leaked as text. A tester that did not
read both a screen and a PDF page this way makes the run blocked, never passed.

This proves that the model read the pictures it cites. It does not prove that it noticed everything in them, so
the report also says what each tester missed.

## What is trusted

| Place | Holds |
| --- | --- |
| Host | App key, webhook secret, model key, GitHub token. Child processes get none of them, except the model key for the model client. |
| Cell | The two source trees, sample data and the tester. No credential. Its files are data and are never executed on the host. |
| Model | Browser tools in the Cell only. No shell, files, settings or memory. |

The source of a pull request can still print misleading text to a tester or attack its own Cell. That is why the
result is advisory. Text from the Cell is escaped and cleaned of private details before it leaves the host. Pictures and
recordings are the app's own output, unedited. The browsers block service workers and a page's first request
to any other site, but not a redirect. This keeps tests on the app. The security wall is the Cell's firewall. The app has sample data
and no credential, but a pull request decides what its app draws. They go only to private storage.

## Set up

1. Copy `config.example.json` outside the repository, fill it in, and set `FLEET_VERIFY_CONFIG` to its path.
2. Make `webhookPath` public at `webhookUrl`, and nothing else on that port. Make port `port + 1` reachable at
   `setupUrl` on a private network.
3. Run `bun src/setup.ts` and open `setupUrl`. One button creates the GitHub App with these permissions: checks write;
   contents, issues, pull requests and metadata read. Its credentials go straight to the secret store. Install the App on
   the allowed repositories only, then stop the setup page.
4. Start the service with `./run.sh`.

A recipe is a private folder with four files: `app.sh` (`build <dir>` and `start <dir> <port> <data-dir>`), `goal.md`
(the explorer's goal), `guide.md` (what right looks like) and `guided.mjs` (the scripted checks).

## Cleanup

Fleet Verify stops a Cell and never destroys one. `jobs.json` in the state folder keeps the name-checked destroy
command for each stopped Cell, and a person approves it. Stopped Cells hold their slot until then. Evidence stays in
`evidence/<job>` in the state folder. Raw transcripts are never uploaded.

## Tests

`pnpm exec vitest run fleet-verify`, also part of `scripts/verify.sh`. They contact no host. The service tests talk to a fake GitHub on the local machine.
