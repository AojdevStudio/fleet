import { createHash } from "node:crypto";
import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { AgentRun, Finding, Report, Triage, Verdict } from "../src/agent";
import { markdown, sanitize } from "../src/report";
import { type Look, proveSight } from "../src/sight";
import { type Check, decide, type Lane } from "../src/verdict";

const png = (name: string) => Buffer.from(`png:${name}`);
const look = (code: string, kind: Look["kind"]): Look => ({ code, kind, sha256: createHash("sha256").update(png(code)).digest("hex"), at: "" });
const result = (...content: unknown[]) => JSON.stringify({ type: "user", message: { content: [{ type: "tool_result", content }] } });
const image = (code: string) => result({ type: "image", source: { data: png(code).toString("base64") } });
const looks = [look("SCR33", "screen"), look("PDF44", "pdf")];

describe("sight", () => {
  it("is proven only by codes read from a delivered screen and a delivered PDF page", () => {
    const both = [image("SCR33"), image("PDF44")].join("\n");
    expect(proveSight(both, looks, ["SCR33", "PDF44"]).proven).toBe(true);
    expect(proveSight(both, looks, ["SCR33"]).proven).toBe(false);
    expect(proveSight(both, looks, ["SCR33", "PDF44", "GUESS"])).toMatchObject({ proven: false, invented: ["GUESS"] });
  });
  it("is not proven when only a path or text reached the model", () => {
    const saved = result({ type: "text", text: "Saved the screenshot to page-1.png" });
    expect(proveSight(saved, looks, ["SCR33", "PDF44"])).toMatchObject({ proven: false, received: [], cited: [] });
  });
  it("is not proven when a code also arrived as text", () => {
    const leaked = [image("SCR33"), image("PDF44"), result({ type: "text", text: "code PDF44" })].join("\n");
    expect(proveSight(leaked, looks, ["SCR33", "PDF44"])).toMatchObject({ proven: false, leaked: ["PDF44"] });
  });
});

const finding: Finding = { title: "t", steps: "", expected: "", actual: "", severity: "minor", certainty: "certain", pictures: [] };
const OLD: Look = { code: "OLD22", kind: "screen", site: "old", sha256: "", at: "" };
const NEW: Look = { code: "NEW22", kind: "pdf", file: "head-a.pdf", supplied: true, sha256: "", at: "" };
const ran = <T>(answer: T, proven = true, received = [OLD, NEW]): Lane<T> => ({
  ok: true,
  run: { answer, model: "m", startedAt: "", endedAt: "", turns: 1, sight: { received, cited: [], invented: [], leaked: [], proven } } as AgentRun<T>,
});
const report = (findings: Finding[], finished = true): Report => ({ finished, summary: "", observations: [], findings });
const verdict = (id: string, value: Verdict["verdict"]): Verdict => ({ finding: id, verdict: value, reason: "", pictures: ["OLD22", "NEW22"], also_found_by_other_tester: false });
const pass: Check[] = [{ id: "text", ok: true, detail: "" }];
const fail: Check[] = [{ id: "text", ok: false, detail: "missing" }];
const script = (base: Check[], head: Check[]) => ({ base, head, pagesThatDiffer: [] });

describe("decision", () => {
  it("passes only a complete run with no regression", () => {
    expect(decide(script(pass, pass), ran(report([])), ran(report([])), undefined).conclusion).toBe("success");
  });
  it("tells a regression from an existing problem", () => {
    expect(decide(script(pass, fail), ran(report([])), ran(report([])), undefined).checks).toEqual({ regressions: fail, existing: [] });
    expect(decide(script(fail, fail), ran(report([])), ran(report([])), undefined).checks).toEqual({ regressions: [], existing: fail });
  });
  it("counts a new version that gets stuck as a regression", () => {
    const stuck = [{ id: "finished", ok: false, detail: "timeout" }];
    expect(decide(script(pass, stuck), ran(report([])), ran(report([])), undefined).checks.regressions).toEqual(stuck);
    expect(decide(script(stuck, stuck), ran(report([])), ran(report([])), undefined).blocked).toHaveLength(1);
  });
  it("never passes a run with a blocked, blind, unfinished or unjudged part", () => {
    const lost: Lane<Report> = { ok: false, why: "timed out" };
    const good = ran(report([]));
    const cases = [
      decide("the script stopped", good, good, undefined),
      decide(script(pass, pass), lost, good, undefined),
      decide(script(pass, pass), good, ran(report([]), false), undefined),
      decide(script(pass, pass), ran(report([], false)), good, undefined),
      decide(script(pass, pass), ran(report([finding])), good, { ok: false, why: "timed out" }),
      decide(script(pass, pass), ran(report([finding])), good, ran<Triage>({ observations: [], verdicts: [] })),
    ];
    for (const outcome of cases) expect(outcome).toMatchObject({ conclusion: "neutral", title: "Blocked: not fully verified" });
  });
  it("never passes when a required step around the tests was lost, or pages were not compared", () => {
    const good = ran(report([]));
    expect(decide(script(pass, pass), good, good, undefined, ["cleanup: not confirmed"]).conclusion).toBe("neutral");
    expect(decide({ base: pass, head: pass, pagesThatDiffer: null }, good, good, undefined).conclusion).toBe("neutral");
  });
  it("ignores a comparison that is blind, contradicts itself or cites no picture", () => {
    const one = ran(report([finding]));
    const good = ran(report([]));
    const judged = (verdicts: Verdict[], received = [OLD, NEW]) => ran<Triage>({ observations: [], verdicts }, true, received);
    const existing = verdict("E1", "existing");
    expect(decide(script(pass, pass), one, good, judged([existing])).conclusion).toBe("success");
    expect(decide(script(pass, pass), one, good, judged([existing], [])).conclusion).toBe("neutral");
    expect(decide(script(pass, pass), one, good, judged([existing, verdict("E1", "regression")])).conclusion).toBe("neutral");
    expect(decide(script(pass, pass), one, good, judged([{ ...existing, pictures: [] }])).conclusion).toBe("neutral");
    // One picture of one version proves nothing about the other version.
    expect(decide(script(pass, pass), one, good, judged([{ ...existing, pictures: ["NEW22"] }])).conclusion).toBe("neutral");
    expect(decide(script(pass, pass), one, good, judged([{ ...existing, pictures: ["OLD22"] }])).conclusion).toBe("neutral");
    expect(decide(script(pass, pass), one, good, judged([existing], [OLD])).conclusion).toBe("neutral");
    // The new version names its own download like a file of the old version.
    const posing: Look = { ...OLD, kind: "pdf", file: "base-report.pdf", site: "new" };
    expect(decide(script(pass, pass), one, good, judged([existing], [posing, NEW])).conclusion).toBe("neutral");
  });
  it("splits a content failure into new and old missing items", () => {
    const missing = (...items: string[]): Check[] => [{ id: "text", ok: false, detail: `missing: ${items.join(" | ")}`, missing: items }];
    const good = ran(report([]));
    fc.assert(
      fc.property(fc.uniqueArray(fc.nat(9).map(String), { minLength: 1 }), fc.uniqueArray(fc.nat(9).map(String), { minLength: 1 }), (old, now) => {
        const { checks, conclusion } = decide(script(missing(...old), missing(...now)), good, good, undefined);
        const fresh = now.filter((item) => !old.includes(item));
        expect(checks.regressions.flatMap((c) => c.missing)).toEqual(fresh);
        expect(checks.existing.flatMap((c) => c.missing)).toEqual(now.filter((item) => old.includes(item)));
        expect(conclusion).toBe(fresh.length ? "neutral" : "success");
      }),
    );
  });
  it("is blocked when the old version has no result, or fails in another way", () => {
    const good = ran(report([]));
    expect(decide(script([], fail), good, good, undefined).blocked).toHaveLength(1);
    expect(decide(script([{ id: "text", ok: false, detail: "other" }], fail), good, good, undefined).blocked).toHaveLength(1);
  });
  it("reports a regression exactly when a finding is judged one", () => {
    const values = fc.constantFrom<Verdict["verdict"]>("regression", "existing", "test_setup", "not_reproduced");
    fc.assert(
      fc.property(fc.array(values, { maxLength: 6 }), (list) => {
        const verdicts = list.map((value, index) => verdict(`E${index + 1}`, value));
        const outcome = decide(script(pass, pass), ran(report(list.map(() => finding))), ran(report([])), ran<Triage>({ observations: [], verdicts }));
        expect(outcome.conclusion).toBe(list.includes("regression") ? "neutral" : "success");
        expect(outcome.findings.map((f) => f.verdict)).toEqual(list);
      }),
    );
  });
});

describe("sanitizer", () => {
  it("removes private details wherever they stand", () => {
    const secrets = ["factory-cell-700-0123456789ab", "10.1.2.3", "100.99.1.2", "192.168.4.5", "box.tail0.ts.net", "/Users/casey/x.pem", "casey@example.test", `ghs_${"a1".repeat(12)}`, ["pass", "word: hunter2hunter2"].join("")];
    fc.assert(
      fc.property(fc.constantFrom(...secrets), fc.lorem(), fc.lorem(), (secret, before, after) => {
        const clean = sanitize(`${before} ${secret} ${after}`);
        expect(clean).not.toContain(secret.replace(/^password: /, ""));
        expect(clean.startsWith(before)).toBe(true);
        expect(clean.endsWith(after)).toBe(true);
      }),
    );
  });
  it("names no local address of the app", () => {
    expect(sanitize("Open http://localhost:3012/ and click")).toBe("Open the app/ and click");
  });
  it("removes a whole private key", () => {
    const edge = (word: string) => `-----${word} PRIVATE KEY-----`;
    expect(sanitize(`a ${edge("BEGIN")}
abc
${edge("END")} b`)).toBe("a [removed key] b");
  });
});

describe("markdown", () => {
  it("lets no application text start a link, image, tag, code span, table cell or mention", () => {
    fc.assert(
      fc.property(fc.string({ unit: fc.constantFrom(..."[](){}<>`|@!*_~#\\\n ab:/") }), (text) => {
        expect(markdown(text)).not.toMatch(/[[\](){}<>`|@!*_~\\\n]|:\/\//);
      }),
    );
  });
});
