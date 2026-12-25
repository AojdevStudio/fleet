// The jobs and messages are GitHub's own answers for verify runs of December 2026.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { MAX_ATTEMPTS } from "./verify-retry.mjs";

const none = { name: "Verify loop", conclusion: "cancelled", runner_id: 0, steps: [] };
const NO_RUNNER = [
  "The job was not acquired by Runner of type hosted even after multiple attempts",
  "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.",
];
const cases = {
  starved: { job: { ...none, id: 159549958613 }, messages: NO_RUNNER }, // run 51619036982
  superseded: { job: { ...none, id: 155254551552 }, messages: ["Canceling since a higher priority waiting request for verify-89 exists", NO_RUNNER[1]] }, // run 50329912096
  byPerson: { job: { ...none, id: 158141889583 }, messages: ["The run was canceled by @someone."] }, // run 51200446841
  failed: { job: { name: "Verify loop", conclusion: "failure", runner_id: 1000045732, id: 157806646526, steps: [{ name: "Run sh scripts/verify.sh", conclusion: "failure" }] }, messages: ["Process completed with exit code 1."] }, // run 51104068658
  cancelledMidway: { job: { name: "Verify loop", conclusion: "cancelled", runner_id: 1000045732, id: 158020735234, steps: [{ name: "Run sh scripts/verify.sh", conclusion: "cancelled" }] }, messages: ["The operation was canceled."] }, // run 51165258136
};

/** Runs the real script against a local server that answers as GitHub does. */
async function run({ job, messages }, { attempt = 1, live = {}, event = "pull_request", others = [], broken } = {}) {
  const me = { id: 7, run_number: 202, run_attempt: attempt, status: "completed", event, workflow_id: 5, head_branch: "feat/a b", head_repository: { id: 1 }, ...live };
  const posts = [];
  const server = createServer((request, response) => {
    const path = request.url.replace("/repos/o/fleet/", "");
    const answers = {
      [`actions/runs/7/attempts/${attempt}/jobs?per_page=100`]: { jobs: [job] },
      [`check-runs/${job.id}/annotations`]: messages.map((message) => ({ message })),
      "actions/runs/7": me,
      "actions/workflows/5/runs?event=pull_request&branch=feat%2Fa%20b&per_page=50": { workflow_runs: [me, ...others] },
    };
    if (request.method === "POST") posts.push(path);
    const known = request.method === "POST" ? path === "actions/runs/7/rerun" : path in answers;
    response.writeHead(broken && path.includes(broken) ? 502 : known ? (request.method === "POST" ? 201 : 200) : 404);
    response.end(JSON.stringify(request.method === "POST" ? {} : (answers[path] ?? {})));
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const dir = mkdtempSync(join(tmpdir(), "verify-retry-"));
  const [eventPath, summary] = [join(dir, "event.json"), join(dir, "summary.md")];
  writeFileSync(eventPath, JSON.stringify({ workflow_run: { id: 7, run_attempt: attempt } }));
  writeFileSync(summary, "");
  try {
    const child = spawn(process.execPath, [new URL("./verify-retry.mjs", import.meta.url).pathname], {
      env: { PATH: process.env.PATH, GITHUB_API_URL: `http://127.0.0.1:${server.address().port}`, GITHUB_REPOSITORY: "o/fleet", GITHUB_TOKEN: "t", GITHUB_EVENT_PATH: eventPath, GITHUB_STEP_SUMMARY: summary },
      stdio: "ignore",
    });
    const code = await new Promise((done) => child.on("close", done));
    return { code, posts, summary: readFileSync(summary, "utf8") };
  } finally {
    server.close();
    rmSync(dir, { recursive: true, force: true });
  }
}

test("a run that got no runner is started again, on a pull request and on main", async () => {
  for (const event of ["pull_request", "push"]) {
    const result = await run(cases.starved, { event });
    assert.deepEqual([result.code, result.posts], [0, ["actions/runs/7/rerun"]]);
    assert.match(result.summary, /^NOT RUN\. .*attempt 2 of 4/);
  }
});

test("a real failure, a newer push's cancel and a person's cancel are left alone", async () => {
  for (const name of ["failed", "superseded", "byPerson", "cancelledMidway"]) {
    const result = await run(cases[name]);
    assert.deepEqual([name, result.code, result.posts], [name, 0, []]);
    assert.doesNotMatch(result.summary, /NOT RUN/);
  }
});

test("retries stop, stay red and say that no check ran", async () => {
  assert.equal((await run(cases.starved, { attempt: MAX_ATTEMPTS - 1 })).posts.length, 1);
  const last = await run(cases.starved, { attempt: MAX_ATTEMPTS });
  assert.deepEqual([last.code, last.posts], [1, []]);
  assert.match(last.summary, /NOT RUN\. .*in 4 attempts.*says nothing about the code/);
});

test("it never competes with a newer run or an attempt somebody already started", async () => {
  const newer = { run_number: 203, head_repository: { id: 1 } };
  assert.deepEqual((await run(cases.starved, { others: [newer] })).posts, []);
  // A fork may use the same branch name, and an older run is no reason to stop.
  assert.equal((await run(cases.starved, { others: [{ ...newer, head_repository: { id: 2 } }, { run_number: 201, head_repository: { id: 1 } }] })).posts.length, 1);
  assert.deepEqual((await run(cases.starved, { live: { run_attempt: 2, status: "queued" } })).posts, []);
});

test("an answer it cannot read is an error, never a quiet pass", async () => {
  for (const broken of ["/jobs", "/annotations", "actions/workflows", "/rerun"]) {
    assert.notEqual((await run(cases.starved, { broken })).code, 0, broken);
  }
});

test("the workflow keeps the token away from pull request code, and a retry never cancels a newer run", () => {
  const read = (name) => readFileSync(new URL(`../../.github/workflows/${name}`, import.meta.url), "utf8");
  const retry = read("verify-retry.yml");
  assert.match(retry, /^on:\n  workflow_run:\n    workflows: \[verify\]\n    types: \[completed\]\n\n/m);
  assert.match(retry, /^permissions: \{\}$/m);
  assert.deepEqual([...retry.matchAll(/^ +ref: (.*)$/gm)].map((m) => m[1]), ["${{ github.event.repository.default_branch }}"]);
  assert.doesNotMatch(retry, /secrets\.|head_sha|head_branch|gh pr checkout/);
  const verify = read("verify.yml");
  assert.match(verify, /^name: verify$/m);
  assert.match(verify, /cancel-in-progress: \$\{\{ github\.run_attempt == 1 \}\}/);
  assert.match(verify, /name: Verify loop\n    runs-on: macos-15\n/);
});
