import { createHmac } from "node:crypto";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { JobStore } from "../src/jobs";
import { parseCommand, signatureIsValid } from "../src/webhook";

const REPO = "example-org/example-app";
const payload = () => ({
  action: "created",
  repository: { full_name: REPO },
  issue: { number: 7, state: "open", pull_request: {} },
  comment: { id: 11, body: "/verify", user: { login: "casey", type: "User" } },
  sender: { login: "casey" },
  installation: { id: 3 },
});
const sign = (body: Uint8Array, secret: string) => `sha256=${createHmac("sha256", secret).update(body).digest("hex")}`;

describe("webhook signature", () => {
  it("accepts only the exact bytes signed with the secret", () => {
    fc.assert(
      fc.property(fc.uint8Array({ minLength: 1 }), fc.string({ minLength: 1 }), fc.nat(), (body, secret, at) => {
        const header = sign(body, secret);
        expect(signatureIsValid(body, header, secret)).toBe(true);
        const changed = Uint8Array.from(body);
        changed[at % body.length] = (changed[at % body.length] ?? 0) ^ 1;
        expect(signatureIsValid(changed, header, secret)).toBe(false);
        expect(signatureIsValid(body, header, `${secret}x`)).toBe(false);
      }),
    );
  });
  it("refuses a missing header, an empty secret and a malformed header", () => {
    const body = Buffer.from("{}");
    expect(signatureIsValid(body, undefined, "s")).toBe(false);
    expect(signatureIsValid(body, sign(body, ""), "")).toBe(false);
    expect(signatureIsValid(body, "sha256=é", "s")).toBe(false);
  });
});

describe("/verify command", () => {
  it("accepts a person's new comment on an open pull request", () => {
    expect(parseCommand("issue_comment", payload(), [REPO])).toEqual({
      ok: true,
      command: { repo: REPO, pr: 7, commentId: 11, login: "casey", installation: 3 },
    });
  });
  it.each<[string, (p: ReturnType<typeof payload>) => unknown]>([
    ["an edited comment", (p) => ({ ...p, action: "edited" })],
    ["a repository that is not allowed", (p) => ({ ...p, repository: { full_name: "example-org/other" } })],
    ["a plain issue", (p) => ({ ...p, issue: { number: 7, state: "open" } })],
    ["a closed pull request", (p) => ({ ...p, issue: { ...p.issue, state: "closed" } })],
    ["a bot", (p) => ({ ...p, comment: { ...p.comment, user: { login: "casey", type: "Bot" } } })],
    ["a sender who is not the author", (p) => ({ ...p, sender: { login: "robin" } })],
    ["a missing installation", (p) => ({ ...p, installation: undefined })],
  ])("refuses %s", (_name, change) => {
    expect(parseCommand("issue_comment", change(payload()), [REPO]).ok).toBe(false);
  });
  it("refuses any other comment text", () => {
    fc.assert(
      fc.property(fc.string(), (body) => {
        fc.pre(body.trim() !== "/verify");
        expect(parseCommand("issue_comment", { ...payload(), comment: { ...payload().comment, body } }, [REPO]).ok).toBe(false);
      }),
    );
  });
  it("never throws on unexpected JSON", () => {
    fc.assert(fc.property(fc.jsonValue(), (value) => !parseCommand("issue_comment", value, [REPO]).ok));
  });
});

describe("job store", () => {
  it("makes one job per comment and never two unfinished jobs for a commit, across restarts", () => {
    const step = fc.record({ commentId: fc.nat(4), head: fc.constantFrom("a", "b"), finish: fc.boolean(), restart: fc.boolean() });
    fc.assert(
      fc.property(fc.array(step, { maxLength: 25 }), (steps) => {
        const path = join(mkdtempSync(join(tmpdir(), "fv-")), "jobs.json");
        let store = new JobStore(path);
        for (const [index, { commentId, head, finish, restart }] of steps.entries()) {
          const known = store.jobs.some((job) => job.commentId === commentId);
          const job = store.receive({ repo: REPO, pr: 7, login: "casey", installation: 3, commentId }, String(index));
          expect(job === undefined).toBe(known);
          // The command is on disk before anything else happens to it.
          expect((JSON.parse(readFileSync(path, "utf8")) as unknown[]).length).toBe(store.jobs.length);
          if (job && !store.pin(job, { head, base: "0" })) store.update(job, { state: "done" });
          const open = store.jobs.find((other) => other.state !== "done");
          if (finish && open) store.update(open, { state: "done" });
          if (restart) store = new JobStore(path);
          const heads = store.jobs.filter((other) => other.state !== "done").map((other) => other.head);
          expect(new Set(heads).size).toBe(heads.length);
        }
      }),
      { numRuns: 200 },
    );
  }, 30_000); // it writes thousands of small files, which is slow on a busy machine
});
