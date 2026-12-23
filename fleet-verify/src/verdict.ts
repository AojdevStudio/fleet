import type { Look } from "./sight";
import type { AgentRun, Finding, Report, Triage, Verdict } from "./agent";

/** One scripted check. `missing` lists the separate things it did not find, so two failures can be compared. */
export type Check = { id: string; ok: boolean; detail: string; missing?: string[] };
export type Script = { base: Check[]; head: Check[]; pagesThatDiffer: { page: number; percent: number }[] | null };
export type Lane<T> = { ok: true; run: AgentRun<T> } | { ok: false; why: string };
export type Numbered = Finding & { id: string; from: "explorer" | "guide" };
export type Judged = Numbered & { verdict: Verdict["verdict"] | "not_judged"; reason: string; other: boolean; compared: string[] };
export type Outcome = {
  conclusion: "success" | "neutral";
  title: string;
  blocked: string[];
  checks: { regressions: Check[]; existing: Check[] };
  findings: Judged[];
};

export function numbered(explorer: Report | undefined, guide: Report | undefined): Numbered[] {
  const tag = (from: Numbered["from"], letter: string, list: Finding[] = []) =>
    list.map((finding, index) => ({ ...finding, from, id: `${letter}${index + 1}` }));
  return [...tag("explorer", "E", explorer?.findings), ...tag("guide", "G", guide?.findings)];
}

const blockedBy = (name: string, lane: Lane<Report>): string[] => {
  if (!lane.ok) return [`${name}: ${lane.why}`];
  const { answer, sight } = lane.run;
  if (!sight.proven) return [`${name}: it did not prove that it read both a screen and a PDF page`];
  return answer.finished ? [] : [`${name}: it could not finish`];
};

function judgeScript(script: Script, checks: Outcome["checks"], blocked: string[]): void {
  if (script.base.some((check) => check.id === "finished" && !check.ok)) blocked.push("guided script: the old version did not finish");
  if (!script.pagesThatDiffer) blocked.push("guided script: the PDF pages of the two versions could not be compared");
  for (const check of script.head.filter((c) => !c.ok)) {
    const before = script.base.find((c) => c.id === check.id);
    // `finished` is recorded only on failure, so a base without it did finish.
    if (before ? before.ok : check.id === "finished") checks.regressions.push(check);
    else if (!before) blocked.push(`guided script: the old version has no result for "${check.id}"`);
    else if (check.missing && before.missing) {
      const old = new Set(before.missing);
      const split = { new: check.missing.filter((item) => !old.has(item)), same: check.missing.filter((item) => old.has(item)) };
      if (split.new.length) checks.regressions.push({ ...check, detail: `missing: ${split.new.join(" | ")}`, missing: split.new });
      if (split.same.length) checks.existing.push({ ...check, detail: `missing: ${split.same.join(" | ")}`, missing: split.same });
    } else if (check.detail === before.detail) checks.existing.push(check);
    else blocked.push(`guided script: "${check.id}" fails in both versions, but not in the same way`);
  }
}

/**
 * The version a picture of the comparison shows. A file name counts only for a file that run.ts supplied. A download
 * belongs to the site it came from, whatever the app called it.
 */
function versionIn(look: Look): "old" | "new" | undefined {
  if (!look.supplied) return look.site === "old" || look.site === "new" ? look.site : undefined;
  return look.file?.startsWith("base-") ? "old" : /^(head|explorer)-/.test(look.file ?? "") ? "new" : undefined;
}

const NEEDS: Record<Verdict["verdict"], readonly ("old" | "new")[]> = {
  regression: ["old", "new"],
  existing: ["old", "new"],
  not_reproduced: ["new"],
  test_setup: ["new"],
};

/** The verdict for one finding. It counts only when it is the only one and cites pictures of every version it speaks about. */
function verdictFor(id: string, triage: Lane<Triage> | undefined): Verdict | undefined {
  if (!triage?.ok) return undefined;
  const given = triage.run.answer.verdicts.filter((verdict) => verdict.finding === id);
  const [verdict] = given;
  if (given.length !== 1 || !verdict) return undefined;
  const shown = new Set(triage.run.sight.received.filter((look) => verdict.pictures.includes(look.code)).map(versionIn));
  return NEEDS[verdict.verdict].every((version) => shown.has(version)) ? verdict : undefined;
}

/**
 * Advisory only: the check never fails a PR. A run that could not verify something says so and is never a pass.
 * `lost` names required steps outside the tests that did not happen, such as the shutdown or the upload.
 */
export function decide(
  script: Script | string,
  explorer: Lane<Report>,
  guide: Lane<Report>,
  triage: Lane<Triage> | undefined,
  lost: readonly string[] = [],
): Outcome {
  const checks: Outcome["checks"] = { regressions: [], existing: [] };
  const blocked: string[] = [...lost];
  if (typeof script === "string") blocked.push(`guided script: ${script}`);
  else judgeScript(script, checks, blocked);
  blocked.push(...blockedBy("explorer", explorer), ...blockedBy("guided tester", guide));
  const all = numbered(explorer.ok ? explorer.run.answer : undefined, guide.ok ? guide.run.answer : undefined);
  if (triage && !triage.ok) blocked.push(`comparison: ${triage.why}`);
  // A comparison may need only screens or only PDF pages, but every code it cites must be real.
  const blind = triage?.ok && (triage.run.sight.invented.length > 0 || triage.run.sight.leaked.length > 0);
  if (blind) blocked.push("comparison: it cited pictures it did not receive");
  const findings = all.map((finding): Judged => {
    const verdict = blind ? undefined : verdictFor(finding.id, triage);
    return {
      ...finding,
      verdict: verdict?.verdict ?? "not_judged",
      reason: verdict?.reason ?? "",
      other: verdict?.also_found_by_other_tester ?? false,
      compared: verdict?.pictures ?? [],
    };
  });
  const unjudged = findings.filter((f) => f.verdict === "not_judged").map((f) => f.id);
  if (unjudged.length) blocked.push(`comparison: no single verdict with pictures of both versions for ${unjudged.join(", ")}`);
  const found = findings.filter((f) => f.verdict === "regression").length + checks.regressions.length;
  const title = found
    ? `Regressions found (advisory)${blocked.length ? ", and part of the run was blocked" : ""}`
    : blocked.length
      ? "Blocked: not fully verified"
      : "No regressions found";
  return { conclusion: found || blocked.length ? "neutral" : "success", title, blocked, checks, findings };
}
