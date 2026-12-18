// pr-evidence-copy: header start
// fleet's copy of the pr-evidence gate script. fleet is public, and a public repo cannot call the private reusable
// workflow, so .github/workflows/pr-evidence.yml runs this copy. The source is scripts/pr-evidence.ts in
// AojdevStudio/shared-workflows. The Fleet copy drift workflow there fails when this file differs from its source
// outside this header block, or when the block holds anything but plain // comments. Change the source first.
// pr-evidence-copy: header end
// Fleet copies this one file, so the model and its I/O stay together past the usual 300 lines.
/* oxlint-disable max-lines */
//
// The pr-evidence gate (plan.md invariants 5 and 10, homelab-meta c76ff1c). It posts a `pr-evidence` commit status on
// a PR's live head. A UI PR stays red until a media attachment's caption names that head, or names a commit after
// which no commit touches a UI path. No LLM decides anything.
//
// uiGlobs, uiGlobOf, prUiGlobOf, captionedMedia, and proofOf copy AojdevStudio/homelab
// apps/slopalytics/src/pr-evidence-rate.ts at commit 03360c5b5ee5aea1f2c327a93e08f9f11f4d9554 (the Tauri table rows
// came in 29e2c0698, and fileUiGlobOf's version-only tauri.conf.json rule in homelab #2365), with the same behavior.
// The merge-commit file filter in verdictOf copies verdictOf in apps/slopalytics/scripts/collect-pr-evidence-rate.ts at
// the same commit. Change the rules in both places together.
// This file imports only node built-ins, because fleet runs it with no install.
// The verdict tags here are kind "not_ui", "proof", and "no_proof", where the source uses _tag.

import { readFile } from "node:fs/promises";
import { parseArgs } from "node:util";

export interface UiTable {
  readonly include: readonly string[];
  readonly exclude: readonly string[];
}

// One table of UI paths per repo. A repo is added only with evidence of its UI paths. Wiki pages under
// apps/homelab-docs/src/content/ are text, and almost every homelab PR touches them by rule, so only the wiki's site
// shell counts as UI there. A Tauri app's tauri.conf.json sets the window size and title bar, so it is UI too, unless
// its diff changes only the "version" line (fileUiGlobOf).
export const uiGlobs: ReadonlyMap<string, UiTable> = new Map([
  ["aojdevstudio/fleet", { include: ["src/**", "index.html", "src-tauri/tauri.conf.json"], exclude: [] }],
  ["aojdevstudio/homelab", {
    include: [
      "apps/slopalytics/src/*page*.ts", "apps/slopalytics/src/site.ts", "apps/slopalytics/src/cost-chart.ts",
      "apps/slopalytics/src/mark.ts", "apps/slopalytics/src/icons.ts", "apps/slopalytics/src/touch-icon.ts",
      "apps/homelab-docs/src/components/**", "apps/homelab-docs/src/styles/**", "apps/homelab-docs/public/**",
      "apps/homelab-docs/astro.config.mjs", "apps/homelab-docs/sidebar.mjs",
      "apps/dashboard/app/**", "apps/dashboard/components/**", "apps/dashboard/public/**",
      "apps/hermes-pocket/app/**", "apps/hermes-pocket/components/**", "apps/shorts-desk/public/**",
    ],
    exclude: ["apps/dashboard/app/api/**", "apps/hermes-pocket/app/api/**"],
  }],
  ["aojdevstudio/keepfolio", { include: ["app/src/**", "app/index.html", "app/src-tauri/tauri.conf.json"], exclude: [] }],
]);

// Tests change no pixel, in any repo.
const testGlobs = ["**/__tests__/**", "**/*.test.*", "**/*.spec.*"];

// No u flag, to match the source byte for byte.
// oxlint-disable-next-line eslint/require-unicode-regexp
const globRegex = (glob: string) => new RegExp(`^${glob.split(/(?<part>\*\*\/|\/\*\*$|\*\*|\*|\?)/).map((part) => {
  if (part === "**/") return "(?:.*/)?";
  if (part === "/**") return "(?:/.*)?";
  if (part === "**") return ".*";
  if (part === "*") return "[^/]*";
  if (part === "?") return "[^/]";
  // oxlint-disable-next-line eslint/require-unicode-regexp
  return part.replaceAll(/[.+^${}()|[\]\\]/g, String.raw`\$&`);
}).join("")}$`);

const matches = (globs: readonly string[], path: string) => globs.some((glob) => globRegex(glob).test(path));

// The include glob a path matches, or undefined when the path is not UI in that repo.
export const uiGlobOf = (repo: string, path: string): string | undefined => {
  const table = uiGlobs.get(repo.toLowerCase());
  if (table === undefined || matches(testGlobs, path) || matches(table.exclude, path)) return undefined;
  return table.include.find((glob) => globRegex(glob).test(path));
};

// A changed file as GitHub reports it. GitHub leaves out the patch of a large or binary diff.
export interface ChangedFile {
  readonly path: string;
  readonly patch: string | undefined;
}

const tauriConf = /(?:^|\/)tauri\.conf\.json$/u;
const versionLine = /^\s*"version"\s*:\s*"[^"]*"\s*,?\s*$/u;

// A release bumps only the "version" line of tauri.conf.json, and that changes no pixel. The added and removed lines of
// the patch decide it. Hunk headers and context lines do not count. A patch with no changed line decides nothing.
const versionOnly = (patch: string) => {
  const changed = patch.split("\n").filter((line) => line.startsWith("+") || line.startsWith("-"));
  return changed.length > 0 && changed.every((line) => versionLine.test(line.slice(1)));
};

// The include glob a changed file matches, or undefined when it is not UI in that repo. A tauri.conf.json glob does
// not count a version-only patch. A file with no patch still counts, because the gate fails closed.
export const fileUiGlobOf = (repo: string, { path, patch }: ChangedFile): string | undefined => {
  const glob = uiGlobOf(repo, path);
  return glob !== undefined && tauriConf.test(glob) && patch !== undefined && versionOnly(patch) ? undefined : glob;
};

export const prUiGlobOf = (repo: string, files: readonly ChangedFile[]) =>
  files.map((file) => fileUiGlobOf(repo, file)).find((glob) => glob !== undefined);

export interface CaptionedMedia {
  readonly url: string;
  readonly sha: string | undefined;
}

// oxlint-disable-next-line eslint/require-unicode-regexp
const mediaUrl = /https:\/\/(?:github\.com\/user-attachments\/(?:assets|files)\/|artifacts\.aojdevstudio\.me\/)[^\s<>"'()[\]]+/g;
// oxlint-disable-next-line eslint/require-unicode-regexp
const caption = /pr-evidence head (?<sha>[0-9a-f]{40})(?![0-9A-Za-z])/;

const altTextOf = (line: string, url: string) => {
  const at = line.indexOf(`](${url}`);
  if (at === -1) return;
  const open = line.lastIndexOf("[", at);
  return open === -1 ? undefined : line.slice(open + 1, at);
};

// The nearest line above that is not blank. pr-media writes the caption, a blank line, then the media, because
// GitHub plays a video only when it sits alone in its paragraph.
const nearestLineAbove = (lines: readonly string[], index: number) => lines.slice(0, index).findLast((line) => line.trim() !== "");

// The caption rule: media is captioned when `pr-evidence head <sha>` sits in the alt text of a Markdown image or link
// to it, on the same line as its URL, or on the nearest non-blank line above it. A non-blank line in between breaks
// the caption. The alt text wins, then the line, then the line above.
export const captionedMedia = (text: string): readonly CaptionedMedia[] => {
  // oxlint-disable-next-line eslint/require-unicode-regexp
  const lines = text.split(/\r?\n/);
  return lines.flatMap((line, index) => [...line.matchAll(mediaUrl)].map(([url]) => {
    const sources = [altTextOf(line, url), line, nearestLineAbove(lines, index)];
    const sha = sources.map((source) => source === undefined ? undefined : caption.exec(source)?.groups?.sha).find((found) => found !== undefined);
    return { url, sha };
  }));
};

export const noProofReasons = ["no_media", "uncaptioned", "stale_ui_after_caption", "sha_not_in_pr", "commits_truncated"] as const;
export type NoProofReason = typeof noProofReasons[number];

export type Proof =
  | { readonly kind: "proof"; readonly sha: string; readonly url: string }
  | { readonly kind: "no_proof"; readonly reason: NoProofReason };

export interface PullRequest {
  readonly repo: string;
  // The PR's live head, read through the API when the gate runs. Never the event's sha, which may be stale.
  readonly head: string;
  // Commit SHAs, oldest first. GitHub lists at most 250, so a longer PR's list does not end at its head.
  readonly commits: readonly string[];
  // The files the PR changes, from the pulls files API.
  readonly files: readonly ChangedFile[];
  // The body and every issue comment.
  readonly texts: readonly string[];
}

interface Caption { readonly url: string; readonly sha: string }

type Decision =
  | { readonly kind: "head"; readonly caption: Caption }
  | { readonly kind: "later"; readonly caption: Caption; readonly after: readonly string[] }
  | { readonly kind: "none"; readonly reason: NoProofReason };

// A UI commit after the latest captioned commit is also after every earlier one, so only the latest caption in the PR
// can decide proof. A head caption decides it with no commit read.
const decide = (pr: PullRequest): Decision => {
  const media = pr.texts.flatMap(captionedMedia);
  if (media.length === 0) return { kind: "none", reason: "no_media" };
  const captioned = media.flatMap(({ url, sha }): Caption[] => sha === undefined ? [] : [{ url, sha }]);
  if (captioned.length === 0) return { kind: "none", reason: "uncaptioned" };
  const onHead = captioned.find(({ sha }) => sha === pr.head);
  if (onHead !== undefined) return { kind: "head", caption: onHead };
  // A list cut at GitHub's limit hides the commits that could make a caption stale, and may not hold the captioned
  // commit at all, so it is checked before the caption's place in the list.
  if (pr.commits.at(-1) !== pr.head) return { kind: "none", reason: "commits_truncated" };
  let latest: { readonly caption: Caption; readonly at: number } | null = null;
  for (const found of captioned) {
    const at = pr.commits.indexOf(found.sha);
    if (at !== -1 && (latest === null || at > latest.at)) latest = { caption: found, at };
  }
  if (latest === null) return { kind: "none", reason: "sha_not_in_pr" };
  return { kind: "later", caption: latest.caption, after: pr.commits.slice(latest.at + 1) };
};

// A caption counts when its sha is the head, or when every commit after it touches no UI path. An old screenshot
// reused after new UI commits does not count.
export const proofOf = (pr: PullRequest, filesOf: (sha: string) => readonly ChangedFile[]): Proof => {
  const decision = decide(pr);
  if (decision.kind === "none") return { kind: "no_proof", reason: decision.reason };
  if (decision.kind === "later" && decision.after.some((later) => prUiGlobOf(pr.repo, filesOf(later)) !== undefined)) {
    return { kind: "no_proof", reason: "stale_ui_after_caption" };
  }
  return { kind: "proof", ...decision.caption };
};

export type Verdict =
  | { readonly kind: "not_ui"; readonly why: "no_table" | "no_ui_path" }
  | { readonly kind: "proof"; readonly glob: string; readonly sha: string; readonly url: string }
  | { readonly kind: "no_proof"; readonly glob: string; readonly reason: NoProofReason };

// The commits whose files decide the verdict. The gate reads files for these only.
export const commitsToRead = (pr: PullRequest): readonly string[] => {
  if (prUiGlobOf(pr.repo, pr.files) === undefined) return [];
  const decision = decide(pr);
  return decision.kind === "later" ? decision.after : [];
};

export interface CommitFiles {
  readonly files: readonly ChangedFile[];
  readonly parents: number;
}

// A repo with no table row passes, and so does a PR that touches no UI path. A merge of the base branch into the PR
// lists other PRs' files, so only the files this PR changes count in a commit with more than one parent.
export const verdictOf = (pr: PullRequest, commitFilesOf: (sha: string) => CommitFiles): Verdict => {
  if (!uiGlobs.has(pr.repo.toLowerCase())) return { kind: "not_ui", why: "no_table" };
  const glob = prUiGlobOf(pr.repo, pr.files);
  if (glob === undefined) return { kind: "not_ui", why: "no_ui_path" };
  const prFiles = new Set(pr.files.map((file) => file.path));
  const proof = proofOf(pr, (sha) => {
    const { files, parents } = commitFilesOf(sha);
    return parents > 1 ? files.filter((file) => prFiles.has(file.path)) : files;
  });
  return proof.kind === "proof" ? { kind: "proof", glob, sha: proof.sha, url: proof.url } : { kind: "no_proof", glob, reason: proof.reason };
};

export interface Status {
  readonly state: "success" | "failure" | "pending";
  // GitHub refuses a description over 140 characters.
  readonly description: string;
}

const failures: Record<NoProofReason, string> = {
  no_media: "no media found. Record proof with pr-media.",
  uncaptioned: "media has no \"pr-evidence head <sha>\" caption.",
  stale_ui_after_caption: "UI changed after the captioned commit. Record proof of the head.",
  sha_not_in_pr: "the captioned sha is not a commit of this PR.",
  commits_truncated: "over 250 commits, so only a caption of the head counts.",
};

export const statusOf = (verdict: Verdict): Status => {
  if (verdict.kind === "not_ui") {
    return { state: "success", description: verdict.why === "no_table" ? "Not UI: this repo has no UI path table." : "Not UI: no UI path changed." };
  }
  if (verdict.kind === "proof") return { state: "success", description: `Proof: media captioned ${verdict.sha.slice(0, 12)} covers the head.` };
  return { state: "failure", description: `UI (${verdict.glob}): ${failures[verdict.reason]}` };
};

// Everything below is I/O: it reads the event and GitHub, parses each response once here, and posts the status.

interface Target {
  readonly repo: string;
  readonly number: number;
}

type Fields = Readonly<Record<string, unknown>>;

const fail = (message: string): never => {
  throw new Error(message);
};
const objectOf = (value: unknown, what: string): Fields =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Fields) : fail(`${what} is not an object`);
const arrayOf = (value: unknown, what: string): readonly unknown[] => Array.isArray(value) ? value : fail(`${what} is not an array`);
const stringOf = (value: unknown, what: string): string => typeof value === "string" ? value : fail(`${what} is not a string`);
const textOf = (value: unknown, what: string): string => value === null ? "" : stringOf(value, what);
const shaOf = (value: unknown, what: string): string => {
  const sha = stringOf(value, what);
  return /^[0-9a-f]{40}$/u.test(sha) ? sha : fail(`${what} is not a 40 hex sha`);
};
const numberOf = (value: unknown, what: string): number =>
  typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : fail(`${what} is not a PR number`);
const repoOf = (value: unknown, what: string): string => {
  const repo = stringOf(value, what);
  return /^[\w.-]+\/[\w.-]+$/u.test(repo) ? repo : fail(`${what} is not owner/name`);
};

const changedFileOf = (value: unknown): ChangedFile => {
  const file = objectOf(value, "file");
  return { path: stringOf(file.filename, "file.filename"), patch: file.patch === undefined ? undefined : stringOf(file.patch, "file.patch") };
};

// The PR an event is about, or undefined for a comment on a plain issue. Any other event is a caller mistake.
export const targetOf = (eventName: string, payload: unknown): Target | undefined => {
  const event = objectOf(payload, "event");
  const repo = repoOf(objectOf(event.repository, "event.repository").full_name, "event.repository.full_name");
  if (eventName === "pull_request_target" || eventName === "pull_request") {
    return { repo, number: numberOf(objectOf(event.pull_request, "event.pull_request").number, "event.pull_request.number") };
  }
  if (eventName === "issue_comment") {
    const issue = objectOf(event.issue, "event.issue");
    return issue.pull_request === undefined || issue.pull_request === null ? undefined : { repo, number: numberOf(issue.number, "event.issue.number") };
  }
  return fail(`pr-evidence runs on pull_request_target and issue_comment, not ${eventName}`);
};

type Request = (method: "GET" | "POST", path: string, body?: Fields) => Promise<unknown>;

// A request that has not answered after this is aborted.
export const abortMs = 30_000;

const github = (token: string, api: string): Request => async (method, path, body) => {
  const response = await fetch(`${api}${path}`, {
    method,
    // A hung request must not run into the job's timeout, which would leave a failed check.
    signal: AbortSignal.timeout(abortMs),
    headers: {
      authorization: `Bearer ${token}`,
      accept: "application/vnd.github+json",
      "x-github-api-version": "2022-11-28",
      ...(body === undefined ? {} : { "content-type": "application/json" }),
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  if (!response.ok) throw new Error(`HTTP ${response.status} on ${method} ${path.split("?")[0]}`);
  return response.json();
};

// GitHub ends a list with a page shorter than per_page. The commits list stops at 250 and the files list at 3000.
const pages = async (request: Request, path: string): Promise<readonly unknown[]> => {
  const items: unknown[] = [];
  for (let page = 1; ; page++) {
    // Sequential on purpose: the next page exists only when this one was full.
    // oxlint-disable-next-line eslint/no-await-in-loop
    const batch = arrayOf(await request("GET", `${path}?per_page=100&page=${page}`), path);
    items.push(...batch);
    if (batch.length < 100) return items;
  }
};

const commitFilesOf = async (request: Request, repo: string, sha: string): Promise<CommitFiles> => {
  const files: ChangedFile[] = [];
  for (let page = 1; ; page++) {
    // oxlint-disable-next-line eslint/no-await-in-loop
    const detail = objectOf(await request("GET", `/repos/${repo}/commits/${sha}?per_page=100&page=${page}`), `commit ${sha}`);
    const batch = arrayOf(detail.files, `commit ${sha} files`).map((file) => changedFileOf(file));
    files.push(...batch);
    if (batch.length < 100) return { files, parents: arrayOf(detail.parents, `commit ${sha} parents`).length };
  }
};

// Reads the PR's live head first, never the event's sha, which may be stale by the time this runs. A commit's files
// never change, so `read` keeps them from one read of the PR to the next.
export const gather = async (request: Request, { repo, number }: Target, read = new Map<string, CommitFiles>()) => {
  const pull = objectOf(await request("GET", `/repos/${repo}/pulls/${number}`), `PR ${number}`);
  const head = shaOf(objectOf(pull.head, "pull.head").sha, "pull.head.sha");
  const [files, commits, comments] = await Promise.all([
    pages(request, `/repos/${repo}/pulls/${number}/files`),
    pages(request, `/repos/${repo}/pulls/${number}/commits`),
    pages(request, `/repos/${repo}/issues/${number}/comments`),
  ]);
  const pr: PullRequest = {
    repo,
    head,
    commits: commits.map((commit) => shaOf(objectOf(commit, "commit").sha, "commit.sha")),
    files: files.map((file) => changedFileOf(file)),
    texts: [textOf(pull.body, "pull.body"), ...comments.map((comment) => textOf(objectOf(comment, "comment").body, "comment.body"))],
  };
  // One commit at a time. A PR can name up to 250, and a burst of parallel reads trips GitHub's secondary rate limit.
  for (const sha of commitsToRead(pr)) {
    // oxlint-disable-next-line eslint/no-await-in-loop
    if (!read.has(sha)) read.set(sha, await commitFilesOf(request, repo, sha));
  }
  return { pr, verdict: verdictOf(pr, (sha) => read.get(sha) ?? fail(`no files read for commit ${sha}`)) };
};

export const settleRounds = 5;
export const postRounds = 4;

// What a run posts: one status on one head.
export interface Posting {
  readonly head: string;
  readonly status: Status;
}

const postingOf = ({ pr, verdict }: { readonly pr: PullRequest; readonly verdict: Verdict }): Posting => ({ head: pr.head, status: statusOf(verdict) });
const same = (a: Posting, b: Posting) => a.head === b.head && a.status.state === b.status.state && a.status.description === b.status.description;
const shortened = (text: string) => text.length <= 140 ? text : `${text.slice(0, 139)}…`;

// The events that run the gate again, as the callers list them. A review comment or a bot's comment does not.
const rerun = "A push, reopen, PR edit, or person's comment";
const reason = (error: unknown) => error instanceof Error ? error.message : String(error);

// Pending blocks a merge like a failure, and claims no verdict. The next event's run replaces it.
export const changing: Status = { state: "pending", description: `The PR changed during every read. ${rerun} runs the gate again.` };
export const errored = (error: unknown): Status => ({ state: "pending", description: shortened(`Gate error. ${rerun} retries. ${reason(error)}`) });
// After a post, an error means the run cannot tell whether its verdict still holds, so it takes the verdict back.
export const unconfirmed = (error: unknown): Status => ({
  state: "pending",
  description: shortened(`Could not confirm the verdict. ${rerun} decides. ${reason(error)}`),
});

// Every event runs the gate, and no run cancels another (pr-evidence-call.yml), so two runs on one PR can overlap. The
// first read can take a minute when it reads many commits. The reads after it reuse those commits. A read counts once
// it agrees with the one before it on the head and the status and fetched no commit, so it was only the pull and its
// three lists, about half a second. When settleRounds reads never agree, the posting is pending: `changing`.
export const settle = async (request: Request, target: Target, read = new Map<string, CommitFiles>()) => {
  let last = await gather(request, target, read);
  for (let round = 1; round < settleRounds; round++) {
    const known = read.size;
    // Sequential on purpose: each read must start after the one before it ended.
    // oxlint-disable-next-line eslint/no-await-in-loop
    const next = await gather(request, target, read);
    if (read.size === known && same(postingOf(next), postingOf(last))) return { ...next, reads: round + 1, posting: postingOf(next) };
    last = next;
  }
  return { ...last, reads: settleRounds, posting: { head: last.pr.head, status: changing } };
};

// Tries per request. A 5xx, a 429, or a 30-second abort is most often gone a second later.
export const tries = 3;

export interface GateOptions {
  // The head the event names, used only when the gate fails before it read the PR. A comment event names none.
  readonly fallbackHead?: string | undefined;
  // The time after which no request starts. The job's own timeout would leave a failed check.
  readonly deadline?: number;
  readonly now?: () => number;
  readonly sleep?: (ms: number) => Promise<unknown>;
  readonly targetUrl?: string | undefined;
  readonly log?: (line: string) => void;
}

// How a run ended. The job ends green in each. A run that throws instead leaves a failed job.
export type Ended = "confirmed" | "changing" | "error before post" | "unconfirmed";

interface Retry {
  readonly deadline: number;
  readonly now: () => number;
  readonly sleep: (ms: number) => Promise<unknown>;
  readonly log: (line: string) => void;
}

// Tries a request up to `tries` times, 1 and 2 seconds apart. A timed request starts no try after the deadline.
const retrying = (request: Request, timed: boolean, { deadline, now, sleep, log }: Retry): Request => async (method, path, body) => {
  for (let attempt = 1; ; attempt++) {
    if (timed && now() > deadline) fail("the run ran out of time");
    try {
      // Sequential on purpose: a retry follows the failed try.
      // oxlint-disable-next-line eslint/no-await-in-loop
      return await request(method, path, body);
    } catch (error) {
      if (attempt === tries) throw error;
      log(`pr-evidence retry ${attempt} of ${method} ${path}: ${reason(error)}`);
      // oxlint-disable-next-line eslint/no-await-in-loop
      await sleep(1000 * attempt);
    }
  }
};

// Posts, reads the PR again, and posts again while the head deserves something other than what this run just posted, up
// to postRounds posts, then `changing`. Of two overlapping runs, the one that posts last has read the PR after that post.
// The gate fails closed. An error it can catch ends in a pending status, and the job ends green:
// - Before this run posted: pending with the cause (`errored`) on the newest head read. The status on the head may be
//   stale, and a newer state must not ride on an old success.
// - After this run posted: pending (`unconfirmed`) on the head of its last post. The run cannot tell whether its verdict
//   still holds, and a verdict it cannot confirm may be one an older run read before a newer run's post.
// - When that pending is refused as well, or no head is known, the run throws, so its job is red.
export const runGate = async (request: Request, target: Target, options: GateOptions = {}) => {
  const { fallbackHead, deadline = Infinity, now = Date.now, sleep = Bun.sleep, targetUrl, log = () => null } = options;
  const retry = { deadline, now, sleep, log };
  // The newest head read, so an error later in a read still has a head to post on. A bad answer is not retried.
  let head = fallbackHead;
  const get: Request = async (method, path, body) => {
    const response = await retrying(request, true, retry)(method, path, body);
    if (path === `/repos/${target.repo}/pulls/${target.number}`) head = shaOf(objectOf(objectOf(response, "pull").head, "pull.head").sha, "pull.head.sha");
    return response;
  };
  const post = async ({ head: on, status }: Posting) => {
    await retrying(request, false, retry)("POST", `/repos/${target.repo}/statuses/${on}`, { state: status.state, context: "pr-evidence", description: status.description, ...(targetUrl === undefined ? {} : { target_url: targetUrl }) });
    log(`pr-evidence ${status.state} on ${on}: ${status.description}`);
  };
  const read = new Map<string, CommitFiles>();
  let posted: Posting | null = null;
  let posts = 0;
  try {
    let current: Posting | null = null;
    for (let round = 1; round <= postRounds; round++) {
      // Sequential on purpose: each post follows the reads before it, and each check follows its post.
      // oxlint-disable-next-line eslint/no-await-in-loop
      const settled = await settle(get, target, read);
      log(JSON.stringify({ pr: `${target.repo}#${target.number}`, head: settled.pr.head, reads: settled.reads, verdict: settled.verdict }));
      // oxlint-disable-next-line eslint/no-await-in-loop
      await post(settled.posting);
      posted = settled.posting;
      posts = round;
      // oxlint-disable-next-line eslint/no-await-in-loop
      current = postingOf(await gather(get, target, read));
      if (same(current, settled.posting)) return { posted, posts, ended: "confirmed" as Ended };
    }
    const last = { head: current?.head ?? fail("no head was read"), status: changing };
    await post(last);
    return { posted: last, posts: postRounds + 1, ended: "changing" as Ended };
  } catch (error) {
    if (posted !== null) {
      log(`pr-evidence: could not confirm the post, so it takes it back: ${reason(error)}`);
      const pending = { head: posted.head, status: unconfirmed(error) };
      await post(pending);
      return { posted: pending, posts: posts + 1, ended: "unconfirmed" as Ended };
    }
    // With no head there is nowhere to post. Only a comment's run gets here, and its check sits on the default branch.
    if (head === undefined) throw error;
    log(`pr-evidence error: ${reason(error)}`);
    const pending = { head, status: errored(error) };
    await post(pending);
    return { posted: pending, posts: 0, ended: "error before post" as Ended };
  }
};

// The head a pull_request_target event names. It may be stale, so the gate uses it only when it read nothing.
export const eventHeadOf = (eventName: string, payload: unknown): string | undefined => {
  if (eventName !== "pull_request_target" && eventName !== "pull_request") return undefined;
  const { sha } = objectOf(objectOf(objectOf(payload, "event").pull_request, "event.pull_request").head, "event.pull_request.head");
  return typeof sha === "string" && /^[0-9a-f]{40}$/u.test(sha) ? sha : undefined;
};

// No read starts after this. The script cannot read when its job started, so the job's 10-minute timeout covers setup
// and the worst case after the budget: one read already running (abortMs), then one post with all its tries and waits.
// That is 3 minutes + 30 seconds + 93 seconds, about 5 minutes (pr-evidence-trigger.test.ts checks the sum).
export const runBudgetMs = 180_000;

const main = async () => {
  const startedAt = Date.now();
  const { values } = parseArgs({
    options: { "dry-run": { type: "boolean", default: false }, repo: { type: "string" }, pr: { type: "string" } },
    strict: true,
    allowPositionals: false,
  });
  const vars = process.env;
  const token = vars.GITHUB_TOKEN ?? fail("GITHUB_TOKEN is required");
  const live = github(token, vars.GITHUB_API_URL ?? "https://api.github.com");
  const request: Request = values["dry-run"]
    ? (method, path, body) => method === "POST" ? Promise.resolve(console.log(`DRY RUN, would POST ${path} ${JSON.stringify(body)}`)) : live(method, path, body)
    : live;
  // --repo and --pr name a PR by hand for a dry run. In Actions the event names it.
  const byHand = values.repo !== undefined && values.pr !== undefined;
  const eventName = byHand ? "" : vars.GITHUB_EVENT_NAME ?? fail("GITHUB_EVENT_NAME is required");
  const payload: unknown = byHand ? undefined : JSON.parse(await readFile(vars.GITHUB_EVENT_PATH ?? fail("GITHUB_EVENT_PATH is required"), "utf8"));
  const target = byHand
    ? { repo: repoOf(values.repo, "--repo"), number: numberOf(Number(values.pr), "--pr") }
    : targetOf(eventName, payload);
  if (target === undefined) {
    console.log("pr-evidence: a comment on a plain issue, nothing to check");
    return;
  }
  const targetUrl = vars.GITHUB_SERVER_URL !== undefined && vars.GITHUB_REPOSITORY !== undefined && vars.GITHUB_RUN_ID !== undefined
    ? `${vars.GITHUB_SERVER_URL}/${vars.GITHUB_REPOSITORY}/actions/runs/${vars.GITHUB_RUN_ID}`
    : undefined;
  const result = await runGate(request, target, {
    fallbackHead: byHand ? undefined : eventHeadOf(eventName, payload),
    deadline: startedAt + runBudgetMs,
    targetUrl,
    log: (line) => console.log(line),
  });
  console.log(JSON.stringify(result));
};

if (import.meta.main) await main();
