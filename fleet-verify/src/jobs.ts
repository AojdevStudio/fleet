import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import type { Command } from "./webhook";

export type Cell = { vmid: number; name: string; stopped: boolean; destroyCommand?: string };
export type Job = Command & {
  id: string;
  head: string;
  base: string;
  state: "queued" | "running" | "done";
  checkId?: number;
  createdAt: string;
  finishedAt?: string;
  conclusion?: "success" | "neutral";
  title?: string;
  cell?: Cell;
};

const active = (job: Job) => job.state !== "done";

/** One comment starts at most one job, and one commit has at most one unfinished job. */
export function duplicateOf(jobs: readonly Job[], want: Pick<Job, "repo" | "commentId"> & { head?: string }): Job | undefined {
  return jobs.find(
    (job) =>
      job.repo === want.repo && (job.commentId === want.commentId || (active(job) && job.head === want.head)),
  );
}

/** The job list, written whole and atomically. One process owns the file. */
export class JobStore {
  readonly jobs: Job[];
  constructor(private readonly path: string) {
    this.jobs = existsSync(path) ? (JSON.parse(readFileSync(path, "utf8")) as Job[]) : [];
  }
  save(): void {
    mkdirSync(dirname(this.path), { recursive: true });
    writeFileSync(`${this.path}.tmp`, JSON.stringify(this.jobs, null, 1), { mode: 0o600 });
    renameSync(`${this.path}.tmp`, this.path);
  }
  add(job: Job): boolean {
    if (duplicateOf(this.jobs, job)) return false;
    this.jobs.push(job);
    this.save();
    return true;
  }
  update(job: Job, change: Partial<Job>): void {
    Object.assign(job, change);
    this.save();
  }
}
