// The real listener and job loop over HTTP, against a fake GitHub. Only the test run itself is a stand-in.
import { createHmac, generateKeyPairSync } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Config } from "../src/config";
import type { CheckUpdate } from "../src/github";
import type { Job } from "../src/jobs";
import { startService } from "../src/service";

const REPO = "example-org/example-app";
const SECRET = "webhook-test-value";
const key = generateKeyPairSync("rsa", {
  modulusLength: 2048,
  privateKeyEncoding: { type: "pkcs8", format: "pem" },
  publicKeyEncoding: { type: "spki", format: "pem" },
}).privateKey;
const passed: CheckUpdate = { status: "completed", conclusion: "success", title: "No regressions found", summary: "ok" };

type Check = { id: number; head_sha: string; external_id: string; conclusion?: string; title?: string };
let github: { server: Server; url: string; down: boolean; loseCreateReply: boolean; permission: string; checks: Check[]; tokenRequests: unknown[]; head: string; target: string };
let stateDir: string;
let stop: () => void = () => {};
let port = 0;
const runs: string[] = [];

async function freePort(): Promise<number> {
  const probe = createServer().listen(0, "127.0.0.1");
  await new Promise((done) => probe.once("listening", done));
  const free = (probe.address() as AddressInfo).port;
  await new Promise((done) => probe.close(done));
  return free;
}

beforeEach(async () => {
  runs.length = 0;
  stateDir = mkdtempSync(join(tmpdir(), "fv-service-"));
  const server = createServer((request, response) => {
    let body = "";
    request.on("data", (chunk) => (body += chunk));
    request.on("end", () => {
      const send = (status: number, value: unknown) => response.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(value));
      const path = (request.url ?? "").replace(`/repos/${REPO}`, "");
      const data = body ? JSON.parse(body) : undefined;
      if (github.down) return send(503, {});
      if (path.endsWith("/access_tokens")) {
        github.tokenRequests.push(data);
        return send(201, { token: "t", expires_at: new Date(Date.now() + 3_600_000).toISOString() });
      }
      if (path.startsWith("/collaborators/")) return send(200, { permission: github.permission });
      if (path === "/pulls/7")
        return send(200, {
          state: "open",
          head: { sha: github.head, repo: { full_name: REPO } },
          base: { sha: "base", ref: github.target, repo: { default_branch: "main" } },
        });
      if (path.startsWith("/compare/")) return send(200, { merge_base_commit: { sha: "base" } });
      if (path.includes("/check-runs?")) return send(200, { check_runs: github.checks.filter((c) => path.includes(`/commits/${c.head_sha}/`)) });
      if (path === "/check-runs") {
        github.checks.push({ id: github.checks.length + 1, head_sha: data.head_sha, external_id: data.external_id });
        if (github.loseCreateReply) {
          github.loseCreateReply = false;
          return response.destroy();
        }
        return send(201, { id: github.checks.length });
      }
      const check = github.checks.find((c) => path === `/check-runs/${c.id}`);
      if (!check) return send(404, {});
      Object.assign(check, { conclusion: data.conclusion, title: data.output.title });
      return send(200, {});
    });
  }).listen(0, "127.0.0.1");
  await new Promise((done) => server.once("listening", done));
  const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  github = { server, url, down: false, loseCreateReply: false, permission: "write", checks: [], tokenRequests: [], head: "head-1", target: "main" };
  port = await freePort();
});
afterEach(() => {
  stop();
  github.server.close();
});

function start(run?: () => Promise<CheckUpdate>): void {
  const config = { stateDir, port, webhookPath: "/hook", targets: { [REPO]: {} }, githubApi: github.url, cell: { node: "no such host" } } as unknown as Config;
  stop = startService({
    config,
    appId: 1,
    key,
    secret: SECRET,
    log: () => {},
    retryMs: 40,
    run: async (job) => {
      runs.push(job.head);
      return run ? run() : passed;
    },
  });
}

const jobs = (): Job[] => JSON.parse(readFileSync(join(stateDir, "jobs.json"), "utf8")) as Job[];
async function comment(id: number, secret = SECRET): Promise<number> {
  const body = JSON.stringify({
    action: "created",
    repository: { full_name: REPO },
    issue: { number: 7, state: "open", pull_request: {} },
    comment: { id, body: "/verify", user: { login: "casey", type: "User" } },
    sender: { login: "casey" },
    installation: { id: 3 },
  });
  const reply = await fetch(`http://127.0.0.1:${port}/hook`, {
    method: "POST",
    body,
    headers: { "x-github-event": "issue_comment", "x-hub-signature-256": `sha256=${createHmac("sha256", secret).update(body).digest("hex")}` },
  });
  return reply.status;
}
const settled = () => vi.waitFor(() => expect(jobs().every((job) => job.state === "done")).toBe(true), { timeout: 4000 });

describe("service", () => {
  it("runs the exact head once per comment and reports on it with narrow permissions", async () => {
    start();
    expect(await comment(1)).toBe(202);
    expect(await comment(1)).toBe(202); // GitHub delivers the same comment again
    await settled();
    expect(runs).toEqual(["head-1"]);
    expect(github.checks).toMatchObject([{ head_sha: "head-1", conclusion: "success", title: "No regressions found" }]);
    for (const request of github.tokenRequests)
      expect(request).toEqual({ repositories: ["example-app"], permissions: { checks: "write", contents: "read", pull_requests: "read" } });
  });

  it("starts nothing for a bad signature, a reader, or a PR that targets another branch", async () => {
    start();
    expect(await comment(1, "wrong")).toBe(401);
    github.permission = "read";
    await comment(2);
    await settled();
    github.permission = "write";
    github.target = "feature";
    await comment(3);
    await vi.waitFor(() => expect(jobs().filter((job) => job.state === "done")).toHaveLength(2));
    expect(runs).toEqual([]);
    expect(github.checks).toEqual([]);
  });

  it("allows one unfinished job per commit, and a new run after it ends", async () => {
    let release = () => {};
    start(() => new Promise((done) => (release = () => done(passed))));
    await comment(1);
    await vi.waitFor(() => expect(runs).toHaveLength(1));
    await comment(2);
    await vi.waitFor(() => expect(jobs()[1]?.note).toMatch(/already has an unfinished job/));
    release();
    await settled();
    await comment(3);
    await vi.waitFor(() => expect(runs).toHaveLength(2));
    release();
    await settled();
    expect(github.checks).toHaveLength(2);
  });

  it("pins a comment to its commit while another job runs", async () => {
    let release = () => {};
    start(() => new Promise((done) => (release = () => done(passed))));
    await comment(1);
    await vi.waitFor(() => expect(runs).toHaveLength(1));
    github.head = "head-2";
    await comment(2);
    await vi.waitFor(() => expect(jobs()[1]).toMatchObject({ state: "queued", head: "head-2" }));
    github.head = "head-3";
    release();
    await vi.waitFor(() => expect(runs).toEqual(["head-1", "head-2"]));
    release();
    await settled();
  });

  it("keeps an accepted comment through a GitHub outage and a restart", async () => {
    github.down = true;
    start();
    expect(await comment(1)).toBe(202);
    stop();
    port = await freePort();
    start();
    await new Promise((done) => setTimeout(done, 100));
    expect(runs).toEqual([]);
    github.down = false;
    await settled();
    expect(runs).toEqual(["head-1"]);
    expect(github.checks).toMatchObject([{ conclusion: "success" }]);
  });

  it("makes no second check when the reply to the first one is lost", async () => {
    github.loseCreateReply = true;
    start();
    await comment(1);
    await settled();
    expect(github.checks).toMatchObject([{ conclusion: "success" }]);
  });

  it("sends a finished result again until GitHub takes it, without a second run", async () => {
    start(async () => {
      github.down = true;
      return passed;
    });
    await comment(1);
    await vi.waitFor(() => expect(jobs()[0]).toMatchObject({ state: "reporting", final: passed }));
    github.down = false;
    await settled();
    expect(runs).toHaveLength(1);
    expect(github.checks).toMatchObject([{ conclusion: "success" }]);
  });

  it("reports an interrupted run as blocked after a restart and does not repeat it", async () => {
    start(() => new Promise(() => {}));
    await comment(1);
    await vi.waitFor(() => expect(runs).toHaveLength(1));
    stop();
    // The Cell of this run was already stopped, so recovery contacts no machine.
    const saved = jobs();
    writeFileSync(join(stateDir, "jobs.json"), JSON.stringify([{ ...saved[0], cleanup: true, cell: { vmid: 700, name: "factory-cell-700-0123456789ab", stopped: true } }]));
    port = await freePort();
    start();
    await settled();
    expect(runs).toHaveLength(1);
    expect(github.checks).toMatchObject([{ conclusion: "neutral", title: "Blocked: the service restarted during the run" }]);
  });

  it("keeps the cleanup pending when a restart cannot ask whether a Cell exists", async () => {
    start(() => new Promise(() => {}));
    await comment(1);
    await vi.waitFor(() => expect(runs).toHaveLength(1));
    expect(jobs()[0]).toMatchObject({ state: "running", cleanup: true }); // saved before a Cell can exist
    stop();
    port = await freePort();
    start(); // the test config names no usable node, so the lookup fails
    await settled();
    expect(jobs()[0]).toMatchObject({ state: "done", cleanup: true, tries: expect.any(Number) });
    expect(github.checks).toMatchObject([{ conclusion: "neutral", title: "Blocked: the service restarted during the run" }]);
  });

  it("answers 500 and keeps nothing when a comment cannot be saved, so GitHub's next delivery works", async () => {
    start();
    rmSync(stateDir, { recursive: true });
    writeFileSync(stateDir, "a file where the folder was");
    expect(await comment(1)).toBe(500);
    rmSync(stateDir);
    expect(await comment(1)).toBe(202);
    await settled();
    expect(runs).toEqual(["head-1"]);
  });
});
