import { randomUUID } from "node:crypto";
import { readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { findCell, stopCell } from "./cell";
import { loadConfig } from "./config";
import { Repo } from "./github";
import { type Job, JobStore, type PinnedJob } from "./jobs";
import { keyDirOf, runJob } from "./run";
import { parseCommand, signatureIsValid } from "./webhook";

const MAX_BODY = 1_000_000;
const RETRY_MS = 60_000;
const take = (name: string): string => {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is not set. Start the service with run.sh.`);
  delete process.env[name]; // child processes never inherit it
  return value;
};

const config = loadConfig();
const key = take("FLEET_VERIFY_APP_KEY");
const secret = take("FLEET_VERIFY_WEBHOOK_SECRET");
const model = { name: config.model, url: config.modelUrl, key: take("ANTHROPIC_AUTH_TOKEN") };
const appId = (JSON.parse(readFileSync(`${config.stateDir}/app.json`, "utf8")) as { id: number }).id;
const store = new JobStore(`${config.stateDir}/jobs.json`);
const log = (message: string) => console.log(`${new Date().toISOString()} ${message}`);
const repoFor = (job: Job) => new Repo(appId, key, job.installation, job.repo);
const finish = (job: Job, note: string) => {
  store.update(job, { state: "done", note, finishedAt: new Date().toISOString() });
  log(`job ${job.id} done: ${note}`);
};

/** Authorizes a saved command, pins its commit and puts a check on it. Safe to repeat after a crash. */
async function admit(job: Job): Promise<void> {
  const repo = repoFor(job);
  if (!(await repo.canWrite(job.login))) return finish(job, "refused: the author cannot write to the repository");
  if (!job.head) {
    const commits = await repo.commits(job.pr);
    if (typeof commits === "string") return finish(job, `refused: ${commits}`);
    if (!store.pin(job, commits)) return finish(job, "refused: this commit already has an unfinished job");
  }
  const head = job.head as string;
  store.update(job, { checkId: (await repo.findCheck(head, job.id)) ?? (await repo.createCheck(head, job.id)), state: "queued", tries: 0 });
  log(`job ${job.id} queued for ${job.repo}#${job.pr} at ${head}`);
}

/** Sends the saved result. The job is done only after GitHub has it. */
async function deliver(job: Job): Promise<void> {
  if (!job.final || !job.checkId) return finish(job, "no check to update");
  await repoFor(job).updateCheck(job.checkId, job.final);
  finish(job, job.final.title);
}

/** Stops the Cell of a run that ended without doing so. */
async function cleanUp(job: Job): Promise<void> {
  const cell = job.cell ?? (await findCell(config, job.id));
  if (cell && !cell.stopped) store.update(job, { cell: await stopCell(config, cell, keyDirOf(config, job.id)) });
  rmSync(keyDirOf(config, job.id), { recursive: true, force: true });
}

const step = async (job: Job, what: string, work: () => Promise<void>): Promise<void> => {
  try {
    await work();
  } catch (error) {
    const tries = (job.tries ?? 0) + 1;
    store.update(job, { tries });
    log(`job ${job.id}: ${what} failed (${tries}): ${(error as Error).message}`);
    // A command nobody could check for an hour is dropped. A result is kept until GitHub takes it.
    if (job.state === "received" && tries >= 60) finish(job, "dropped: GitHub could not be reached");
  }
};

/** Allows one pass at a time. A call during a pass asks for one more pass after it. */
function single(pass: () => Promise<void>): () => Promise<void> {
  let busy = false;
  let again = false;
  return async () => {
    if (busy) {
      again = true;
      return;
    }
    busy = true;
    try {
      do {
        again = false;
        await pass();
      } while (again);
    } finally {
      busy = false;
    }
  };
}

/** Everything short. It runs beside a test, so a new comment is pinned to its commit at once. */
const tend = single(async () => {
  for (const job of [...store.jobs]) {
    if (job.state === "received") await step(job, "admission", () => admit(job));
    if (job.state === "reporting") await step(job, "report", () => deliver(job));
    if (job.state === "done" && job.cell && !job.cell.stopped) await step(job, "cleanup", () => cleanUp(job));
  }
  void work();
});

/** The tests, one at a time. */
const work = single(async () => {
  for (let job = store.jobs.find((j) => j.state === "queued"); job; job = store.jobs.find((j) => j.state === "queued")) {
    const current = job;
    store.update(job, { state: "running" });
    log(`job ${job.id} started`);
    const final = await runJob(config, model, job as PinnedJob, repoFor(job), (change) => store.update(current, change), log);
    store.update(job, { state: "reporting", final, tries: 0 });
    void tend();
  }
});

/** A restart ends whatever was running. It never repeats a half-finished run by itself. */
async function recover(): Promise<void> {
  for (const job of store.jobs.filter((j) => j.state === "running")) {
    await step(job, "cleanup", () => cleanUp(job));
    const stopped = !job.cell || job.cell.stopped;
    store.update(job, {
      state: "reporting",
      tries: 0,
      final: {
        status: "completed",
        conclusion: "neutral",
        title: "Blocked: the service restarted during the run",
        summary: `Nothing was verified. Comment \`/verify\` again to start a new run.${stopped ? "" : "\n\nThe disposable machine was not confirmed stopped, so a person must check it."}`,
      },
    });
  }
  await tend();
}

createServer((request, response) => {
  const reply = (status: number) => response.writeHead(status).end();
  if (request.method !== "POST" || request.url !== config.webhookPath) return reply(404);
  const chunks: Buffer[] = [];
  let size = 0;
  request.on("data", (chunk: Buffer) => {
    size += chunk.length;
    if (size > MAX_BODY) request.destroy();
    else chunks.push(chunk);
  });
  request.on("end", () => {
    const body = Buffer.concat(chunks);
    if (!signatureIsValid(body, request.headers["x-hub-signature-256"] as string | undefined, secret)) return reply(401);
    let payload: unknown;
    try {
      payload = JSON.parse(body.toString("utf8"));
    } catch {
      return reply(400);
    }
    const parsed = parseCommand(request.headers["x-github-event"] as string | undefined, payload, Object.keys(config.targets));
    if (!parsed.ok) {
      log(`delivery ignored: ${parsed.reason}`);
      return reply(202);
    }
    try {
      const job = store.receive(parsed.command, randomUUID()); // saved before GitHub gets its answer
      log(job ? `job ${job.id} received` : `comment ${parsed.command.commentId} already has a job`);
    } catch (error) {
      log(`not saved: ${(error as Error).message}`);
      return reply(500);
    }
    reply(202);
    void tend();
  });
}).listen(config.port, "127.0.0.1", () => {
  log("listening");
  void recover().finally(() => setInterval(() => void tend(), RETRY_MS));
});
