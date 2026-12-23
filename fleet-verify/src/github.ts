import { createSign } from "node:crypto";

const CHECK_NAME = "Fleet Verify (advisory)";
const b64 = (value: string | Buffer) => Buffer.from(value).toString("base64url");

export function appJwt(appId: number, key: string, now = Date.now()): string {
  const at = Math.floor(now / 1000);
  const body = `${b64('{"alg":"RS256","typ":"JWT"}')}.${b64(JSON.stringify({ iat: at - 60, exp: at + 540, iss: String(appId) }))}`;
  return `${body}.${createSign("RSA-SHA256").update(body).sign(key).toString("base64url")}`;
}

export type CheckUpdate = {
  status: "in_progress" | "completed";
  conclusion?: "success" | "neutral";
  title: string;
  summary: string;
  detailsUrl?: string;
};

/** The App's access to one repository. Tokens last an hour, so each call mints a new one when needed. */
export class Repo {
  private token = "";
  private expires = 0;
  constructor(
    private readonly appId: number,
    private readonly key: string,
    private readonly installation: number,
    readonly name: string,
    private readonly api = "https://api.github.com",
  ) {}

  private async auth(): Promise<string> {
    if (Date.now() < this.expires - 300_000) return this.token;
    const reply = await fetch(`${this.api}/app/installations/${this.installation}/access_tokens`, {
      method: "POST",
      headers: { authorization: `Bearer ${appJwt(this.appId, this.key)}`, accept: "application/vnd.github+json" },
      body: JSON.stringify({
        repositories: [this.name.split("/")[1]],
        permissions: { checks: "write", contents: "read", pull_requests: "read" },
      }),
    });
    if (!reply.ok) throw new Error(`GitHub refused an installation token (${reply.status}).`);
    const { token, expires_at } = (await reply.json()) as { token: string; expires_at: string };
    this.token = token;
    this.expires = Date.parse(expires_at);
    return token;
  }

  private async request(path: string, method: string, body: unknown, accept: string): Promise<Response> {
    return fetch(`${this.api}/repos/${this.name}${path}`, {
      method,
      headers: { authorization: `Bearer ${await this.auth()}`, accept },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  }

  private async call(path: string, method = "GET", body?: unknown): Promise<Response> {
    const reply = await this.request(path, method, body, "application/vnd.github+json");
    if (!reply.ok) throw new Error(`GitHub answered ${reply.status} to ${method} ${path.split("?")[0]}.`);
    return reply;
  }

  async canWrite(login: string): Promise<boolean> {
    const { permission } = (await (await this.call(`/collaborators/${encodeURIComponent(login)}/permission`)).json()) as {
      permission: string;
    };
    return permission === "admin" || permission === "write";
  }

  /** The PR's current head and the commit it branched from, or why this PR cannot be tested. */
  async commits(pr: number): Promise<{ head: string; base: string } | string> {
    const pull = (await (await this.call(`/pulls/${pr}`)).json()) as {
      state: string;
      head: { sha: string; repo: { full_name: string } | null };
      base: { sha: string; ref: string; repo: { default_branch: string } };
    };
    if (pull.state !== "open") return "the pull request is closed";
    if (pull.head.repo?.full_name !== this.name) return "the pull request comes from another repository";
    // The old version supplies the test guidance, so it must be reviewed code.
    if (pull.base.ref !== pull.base.repo.default_branch) return "the pull request does not target the default branch";
    const compare = (await (await this.call(`/compare/${pull.base.sha}...${pull.head.sha}?per_page=1`)).json()) as {
      merge_base_commit: { sha: string };
    };
    return { head: pull.head.sha, base: compare.merge_base_commit.sha };
  }

  async tarball(sha: string): Promise<Buffer> {
    return Buffer.from(await (await this.call(`/tarball/${sha}`)).arrayBuffer());
  }

  /** A text file at a commit, or undefined when it does not exist there. */
  async fileAt(sha: string, path: string): Promise<string | undefined> {
    const reply = await this.request(`/contents/${path}?ref=${sha}`, "GET", undefined, "application/vnd.github.raw+json");
    if (reply.status === 404) return undefined;
    if (!reply.ok) throw new Error(`GitHub answered ${reply.status} for ${path}.`);
    return reply.text();
  }

  /** The check this job already made on the commit, if a crash hid it. */
  async findCheck(sha: string, jobId: string): Promise<number | undefined> {
    const reply = await this.call(`/commits/${sha}/check-runs?check_name=${encodeURIComponent(CHECK_NAME)}&filter=all&per_page=100`);
    const { check_runs } = (await reply.json()) as { check_runs: { id: number; external_id: string }[] };
    return check_runs.find((run) => run.external_id === jobId)?.id;
  }

  async createCheck(sha: string, jobId: string): Promise<number> {
    const reply = await this.call("/check-runs", "POST", {
      name: CHECK_NAME,
      head_sha: sha,
      external_id: jobId,
      status: "queued",
    });
    return ((await reply.json()) as { id: number }).id;
  }

  async updateCheck(id: number, update: CheckUpdate): Promise<void> {
    await this.call(`/check-runs/${id}`, "PATCH", {
      status: update.status,
      conclusion: update.conclusion,
      details_url: update.detailsUrl,
      output: { title: update.title, summary: update.summary },
    });
  }
}
