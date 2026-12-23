import { randomUUID } from "node:crypto";
import { rmSync } from "node:fs";
import { createServer } from "node:http";
import { findCell, stopCell } from "./cell";
import type { Config } from "./config";
import { type CheckUpdate, Repo } from "./github";
import { type Job, JobStore, type PinnedJob } from "./jobs";
import { keyDirOf } from "./run";
import { parseCommand, signatureIsValid } from "./webhook";

const MAX_BODY = 1_000_000;

export type ServiceOptions = {
  config: Config;
  appId: number;
  key: string;
  secret: string;
  log: (message: string) => void;
  /** Tests one pinned commit and returns the text of its check. */
  run: (job: PinnedJob, repo: Repo, update: (change: Partial<Job>) => void, log: (message: string) => void) => Promise<CheckUpdate>;
  retryMs?: number;
};

/** Starts the webhook listener and the job loop. Returns a function that stops listening. */
export function startService(options: ServiceOptions): () => void {
  const { config, appId, key, secret, log } = options;
  const retryMs = options.retryMs ?? 60_000;
  const store = new JobStore(`${config.stateDir}/jobs.json`);
  const repoFor = (job: Job) => new Repo(appId, key, job.installation, job.repo, config.githubApi);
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
    store.update(job, { checkId: (await repo.findCheck(head, job.id)) ?? (await repo.createCheck(head, job.id)), state: "queued", tries: 0, retryAt: 0 });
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
    if (!job.cell) store.update(job, { cell: await findCell(config, job.id) });
    if (job.cell && !job.cell.stopped) store.update(job, { cell: await stopCell(config, job.cell, keyDirOf(config, job.id)) });
    rmSync(keyDirOf(config, job.id), { recursive: true, force: true });
    store.update(job, { cleanup: false });
  }

  const step = async (job: Job, what: string, work: () => Promise<void>): Promise<void> => {
    try {
      await work();
    } catch (error) {
      const tries = (job.tries ?? 0) + 1;
      // Nothing is dropped. The wait doubles, up to an hour.
      const retryAt = Date.now() + Math.min(retryMs * 2 ** (tries - 1), 3_600_000);
      log(`job ${job.id}: ${what} failed (${tries}): ${(error as Error).message}`);
      try {
        store.update(job, { tries, retryAt });
      } catch (unsaved) {
        log(`job ${job.id}: not saved: ${(unsaved as Error).message}`);
      }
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
      if ((job.retryAt ?? 0) > Date.now()) continue;
      if (job.state === "received") await step(job, "admission", () => admit(job));
      if (job.state === "reporting") await step(job, "report", () => deliver(job));
      if (job.cleanup && job.state !== "running") await step(job, "cleanup", () => cleanUp(job));
    }
    void work();
  });

  /** The tests, one at a time. */
  const work = single(async () => {
    for (let job = store.jobs.find((j) => j.state === "queued"); job; job = store.jobs.find((j) => j.state === "queued")) {
      const current = job;
      store.update(job, { state: "running", cleanup: true });
      log(`job ${job.id} started`);
      const final = await options.run(job as PinnedJob, repoFor(job), (change) => store.update(current, change), log);
      store.update(job, { state: "reporting", final, tries: 0, retryAt: 0 });
      void tend();
    }
  });

  /** A restart ends whatever was running. It never repeats a half-finished run by itself. */
  async function recover(): Promise<void> {
    for (const job of store.jobs.filter((j) => j.state === "running")) {
      await step(job, "cleanup", () => cleanUp(job));
      store.update(job, {
        state: "reporting",
        final: {
          status: "completed",
          conclusion: "neutral",
          title: "Blocked: the service restarted during the run",
          summary: `Nothing was verified. Comment \`/verify\` again to start a new run.${job.cleanup ? "\n\nThe disposable machine is not confirmed stopped yet. The service keeps trying." : ""}`,
        },
      });
    }
    await tend();
  }

  const server = createServer((request, response) => {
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
  });
  let timer: NodeJS.Timeout | undefined;
  server.listen(config.port, "127.0.0.1", () => {
    log("listening");
    timer = setInterval(() => void tend(), retryMs);
    void recover();
  });
  return () => {
    clearInterval(timer);
    server.close();
  };
}
