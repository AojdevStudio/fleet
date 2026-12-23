import type { AgentRun, Finding, Report, Triage, Verdict } from "./agent";

export type Check = { id: string; ok: boolean; detail: string };
export type Script = { base: Check[]; head: Check[]; pagesThatDiffer: { page: number; percent: number }[] | null };
export type Lane<T> = { ok: true; run: AgentRun<T> } | { ok: false; why: string };
export type Numbered = Finding & { id: string; from: "explorer" | "guide" };
export type Judged = Numbered & { verdict: Verdict["verdict"] | "not_judged"; reason: string; other: boolean };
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

/** Advisory only: the check never fails a PR. A run that could not verify something says so and is never a pass. */
export function decide(script: Script | string, explorer: Lane<Report>, guide: Lane<Report>, triage: Lane<Triage> | undefined): Outcome {
  const checks = { regressions: [] as Check[], existing: [] as Check[] };
  const blocked: string[] = [];
  if (typeof script === "string") blocked.push(`guided script: ${script}`);
  else {
    if (script.base.some((check) => check.id === "finished" && !check.ok)) blocked.push("guided script: the old version did not finish either");
    for (const check of script.head.filter((c) => !c.ok)) {
      const before = script.base.find((c) => c.id === check.id);
      // `finished` exists only on failure, so a base without it finished.
      const passedBefore = before ? before.ok : check.id === "finished";
      (passedBefore ? checks.regressions : checks.existing).push(check);
    }
  }
  blocked.push(...blockedBy("explorer", explorer), ...blockedBy("guided tester", guide));
  const all = numbered(explorer.ok ? explorer.run.answer : undefined, guide.ok ? guide.run.answer : undefined);
  if (triage && !triage.ok) blocked.push(`comparison: ${triage.why}`);
  const verdicts = new Map((triage?.ok ? triage.run.answer.verdicts : []).map((v) => [v.finding, v]));
  const findings = all.map((finding): Judged => {
    const verdict = verdicts.get(finding.id);
    return { ...finding, verdict: verdict?.verdict ?? "not_judged", reason: verdict?.reason ?? "", other: verdict?.also_found_by_other_tester ?? false };
  });
  if (triage?.ok && findings.some((f) => f.verdict === "not_judged")) blocked.push("comparison: it left a finding without a verdict");
  const found = findings.filter((f) => f.verdict === "regression").length + checks.regressions.length;
  const title = found
    ? `Regressions found (advisory)${blocked.length ? ", and part of the run was blocked" : ""}`
    : blocked.length
      ? "Blocked: not fully verified"
      : "No regressions found";
  return { conclusion: found || blocked.length ? "neutral" : "success", title, blocked, checks, findings };
}
