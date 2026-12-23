import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { stopCell } from "./cell";
import { loadConfig } from "./config";
import { Repo } from "./github";
import { duplicateOf, type Job, JobStore } from "./jobs";
import { runJob } from "./run";
import { type Command, parseCommand, signatureIsValid } from "./webhook";

const MAX_BODY = 1_000_000;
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
const repoFor = (job: Pick<Command, "installation" | "repo">) => new Repo(appId, key, job.installation, job.repo);

let admission = Promise.resolve();
let working = false;

async function admit(command: Command): Promise<void> {
  if (duplicateOf(store.jobs, command)) return log(`comment ${command.commentId} already has a job`);
  const repo = repoFor(command);
  if (!(await repo.canWrite(command.login))) return log(`comment ${command.commentId}: the author cannot write to the repository`);
  const commits = await repo.commits(command.pr);
  const job: Job = { ...command, ...commits, id: randomUUID(), state: "queued", createdAt: new Date().toISOString() };
  if (!store.add(job)) return log(`commit ${job.head} already has an unfinished job`);
  store.update(job, { checkId: await repo.createCheck(job.head, job.id) });
  log(`job ${job.id} queued for ${job.repo}#${job.pr} at ${job.head}`);
  void work();
}

async function work(): Promise<void> {
  if (working) return;
  working = true;
  try {
    for (let job = store.jobs.find((j) => j.state === "queued"); job; job = store.jobs.find((j) => j.state === "queued")) {
      const current = job;
      store.update(job, { state: "running" });
      log(`job ${job.id} started`);
      await runJob(config, model, job, repoFor(job), (change) => store.update(current, change), log);
      store.update(job, { state: "done", finishedAt: new Date().toISOString() });
      log(`job ${job.id} finished: ${job.title}`);
    }
  } finally {
    working = false;
  }
}

/** A restart ends whatever was running. It never silently repeats a half-finished run. */
async function recover(): Promise<void> {
  for (const job of store.jobs.filter((j) => j.state === "running")) {
    const title = "Blocked: the service restarted during the run";
    if (job.cell && !job.cell.stopped) store.update(job, { cell: await stopCell(config, job.cell) });
    if (job.checkId)
      await repoFor(job).updateCheck(job.checkId, {
        status: "completed",
        conclusion: "neutral",
        title,
        summary: "Nothing was verified. Comment `/verify` again to start a new run.",
      });
    store.update(job, { state: "done", conclusion: "neutral", title, finishedAt: new Date().toISOString() });
  }
  await work();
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
    reply(202);
    const parsed = parseCommand(request.headers["x-github-event"] as string | undefined, payload, Object.keys(config.targets));
    if (!parsed.ok) return log(`delivery ignored: ${parsed.reason}`);
    admission = admission.then(() => admit(parsed.command)).catch((error: Error) => log(`not admitted: ${error.message}`));
  });
}).listen(config.port, "127.0.0.1", () => {
  log("listening");
  recover().catch((error: Error) => log(`recovery failed: ${error.message}`));
});
