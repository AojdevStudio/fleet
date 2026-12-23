import { spawn } from "node:child_process";

/** Everything a child process may see of this service's settings. No App key, no webhook secret, no model key. */
export function bareSettings(): Record<string, string | undefined> {
  const { PATH, HOME, USER, TMPDIR, SSH_AUTH_SOCK } = process.env;
  return { PATH, HOME, USER, TMPDIR, SSH_AUTH_SOCK };
}

export type ExecOptions = {
  input?: string | Buffer;
  timeoutMs?: number;
  settings?: Record<string, string | undefined>;
  cwd?: string;
};

/** Runs a program without a shell. Rejects on a non-zero exit or a timeout. */
export function exec(program: string, args: readonly string[], options: ExecOptions = {}): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    const child = spawn(program, args, {
      env: options.settings ?? bareSettings(),
      cwd: options.cwd,
      stdio: ["pipe", "pipe", "pipe"],
    });
    const out: Buffer[] = [];
    const err: Buffer[] = [];
    let late = false;
    const timer = setTimeout(() => {
      late = true;
      child.kill("SIGKILL");
    }, options.timeoutMs ?? 120_000);
    child.stdout.on("data", (chunk: Buffer) => out.push(chunk));
    child.stderr.on("data", (chunk: Buffer) => err.push(chunk));
    child.stdin.on("error", () => {}); // the exit code reports a child that stops reading
    child.on("error", reject);
    child.on("close", (code) => {
      clearTimeout(timer);
      if (code === 0) return resolve(Buffer.concat(out));
      const why = late ? "timed out" : `exited ${code}`;
      reject(new Error(`${program} ${why}: ${Buffer.concat(err).toString().trim().slice(-1500)}`));
    });
    child.stdin.end(options.input);
  });
}
