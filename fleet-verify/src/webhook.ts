import { createHmac, timingSafeEqual } from "node:crypto";

export type Command = { repo: string; pr: number; commentId: number; login: string; installation: number };
export type Parsed = { ok: true; command: Command } | { ok: false; reason: string };

/** Checks GitHub's HMAC over the exact bytes received. */
export function signatureIsValid(body: Uint8Array, header: string | undefined, secret: string): boolean {
  if (!secret || !header) return false;
  const expected = Buffer.from(`sha256=${createHmac("sha256", secret).update(body).digest("hex")}`);
  const given = Buffer.from(header);
  return expected.length === given.length && timingSafeEqual(expected, given);
}

type Payload = {
  action?: unknown;
  repository?: { full_name?: unknown };
  issue?: { number?: unknown; state?: unknown; pull_request?: unknown };
  comment?: { id?: unknown; body?: unknown; user?: { login?: unknown; type?: unknown } };
  sender?: { login?: unknown };
  installation?: { id?: unknown };
};

/** Accepts only a new `/verify` comment by a person on an open PR of an allowed repository. */
export function parseCommand(event: string | undefined, payload: unknown, allowed: readonly string[]): Parsed {
  const no = (reason: string): Parsed => ({ ok: false, reason });
  if (event !== "issue_comment") return no("not a comment event");
  const p = (payload ?? {}) as Payload;
  if (p.action !== "created") return no("not a new comment");
  if (typeof p.comment?.body !== "string" || p.comment.body.trim() !== "/verify") return no("not a /verify comment");
  if (!p.issue?.pull_request || p.issue.state !== "open") return no("not an open pull request");
  const repo = p.repository?.full_name;
  if (typeof repo !== "string" || !allowed.includes(repo)) return no("repository is not allowed");
  const { id: commentId, user } = p.comment;
  const login = user?.login;
  const installation = p.installation?.id;
  const pr = p.issue.number;
  if (user?.type !== "User" || typeof login !== "string" || p.sender?.login !== login) return no("not written by a person");
  if (!Number.isSafeInteger(commentId) || !Number.isSafeInteger(pr) || !Number.isSafeInteger(installation))
    return no("incomplete payload");
  return {
    ok: true,
    command: { repo, pr: pr as number, commentId: commentId as number, login, installation: installation as number },
  };
}
