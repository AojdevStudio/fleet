import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import type { CheckUpdate } from "./github";
import type { Command } from "./webhook";

export type Cell = { vmid: number; name: string; stopped: boolean; destroyCommand?: string };
/**
 * received: saved before GitHub gets its answer, not yet authorized.
 * queued: authorized, pinned to a commit, with a check on it.
 * running: a Cell may exist.
 * reporting: the result is saved and still has to reach GitHub.
 * done: nothing is left to do, except a Cell that waits for a person.
 */
export type State = "received" | "queued" | "running" | "reporting" | "done";
export type Job = Command & {
  id: string;
  state: State;
  createdAt: string;
  finishedAt?: string;
  tries?: number;
  head?: string;
  base?: string;
  checkId?: number;
  /** The final check text, kept until GitHub has it. */
  final?: CheckUpdate;
  note?: string;
  /** True from before a Cell can exist until it is proven stopped or never made. */
  cleanup?: boolean;
  cell?: Cell;
  /** Not before this time, in milliseconds. */
  retryAt?: number;
};
export type PinnedJob = Job & { head: string; base: string; checkId: number };

/** The job list, written whole and atomically. One process owns the file. */
export class JobStore {
  readonly jobs: Job[];
  constructor(private readonly path: string) {
    this.jobs = existsSync(path) ? (JSON.parse(readFileSync(path, "utf8")) as Job[]) : [];
  }
  private save(): void {
    mkdirSync(dirname(this.path), { recursive: true });
    writeFileSync(`${this.path}.tmp`, JSON.stringify(this.jobs, null, 1), { mode: 0o600 });
    renameSync(`${this.path}.tmp`, this.path);
  }
  /** Saves a new command. One comment makes at most one job, however often GitHub sends it. */
  receive(command: Command, id: string): Job | undefined {
    if (this.jobs.some((job) => job.repo === command.repo && job.commentId === command.commentId)) return undefined;
    const job: Job = { ...command, id, state: "received", createdAt: new Date().toISOString() };
    this.jobs.push(job);
    try {
      this.save();
    } catch (error) {
      this.jobs.pop(); // not saved, so GitHub must send it again
      throw error;
    }
    return job;
  }
  /** Pins a job to its commits, unless another unfinished job already has that head. */
  pin(job: Job, commits: { head: string; base: string }): boolean {
    const busy = this.jobs.some((other) => other !== job && other.state !== "done" && other.repo === job.repo && other.head === commits.head);
    if (busy) return false;
    this.update(job, commits);
    return true;
  }
  update(job: Job, change: Partial<Job>): void {
    const before = { ...job };
    Object.assign(job, change);
    try {
      this.save();
    } catch (error) {
      for (const name of Object.keys(change)) delete job[name as keyof Job];
      Object.assign(job, before);
      throw error;
    }
  }
}
