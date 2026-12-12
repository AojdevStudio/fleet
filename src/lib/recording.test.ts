import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { ProofView } from "../bindings/ProofView";
import type { RecordingEvidence } from "../bindings/RecordingEvidence";
import { attemptFact, cirroFact, proofFact, staleMark } from "./recording";

const NUM_RUNS = Number(process.env.FC_NUM_RUNS) || 300;
const NOW = Date.parse("2026-12-07T12:00:00Z");

const iso = fc.integer({ min: 0, max: 40 * 86_400_000 }).map((ms) => new Date(NOW - ms).toISOString());

const proof: fc.Arbitrary<ProofView> = fc.oneof(
  fc.constant({ kind: "noUiPrs" } as const),
  fc
    .integer({ min: 1, max: 500 })
    .chain((uiPrs) => fc.tuple(fc.constant(uiPrs), fc.integer({ min: 0, max: uiPrs })))
    .chain(([uiPrs, withProof]) => fc.tuple(fc.constant(uiPrs), fc.constant(withProof), fc.integer({ min: 0, max: withProof })))
    .map(([uiPrs, withProof, unverified]): ProofView => ({
      kind: "counts",
      uiPrs,
      withProof,
      unverified,
      summary: `${withProof} of ${uiPrs} UI PRs with proof (${unverified} unverified)`,
      rate: `${Math.floor((withProof * 100) / uiPrs)}%`,
    })),
);

const current = fc.record({
  kind: fc.constant("current" as const),
  machine: fc.constantFrom("macmini", "aojdevmac-m5", "aojdevlinux", "aojdevlinux2", "dev-substrate", "macbook" as const),
  generatedAt: iso,
  scanStale: fc.boolean(),
  attributionStale: fc.boolean(),
  scannedAt: fc.option(iso, { nil: null }),
  lastAttempt: fc.option(
    fc.record({
      at: iso,
      tool: fc.constantFrom("cirro", "agent-browser"),
      step: fc.constantFrom("setup", "capture", "edit", "share"),
      result: fc.constantFrom("succeeded", "failed", "rejected" as const),
      error: fc.option(fc.string(), { nil: null }),
    }),
    { nil: null },
  ),
  windowDays: fc.integer({ min: 1, max: 90 }),
  proof,
});

const evidence: fc.Arbitrary<RecordingEvidence> = fc.oneof(
  fc.constant({ kind: "notLinked" } as const),
  fc.constant({ kind: "pending" } as const),
  fc.record({ kind: fc.constant("down" as const), reason: fc.string(), since: iso, lastGoodAt: fc.option(iso, { nil: null }) }),
  current,
);

describe("Recording row properties", () => {
  it("shows the stale mark exactly when Slopalytics says a part is stale, and greys only stale parts", () => {
    fc.assert(
      fc.property(evidence, (e) => {
        const stale = e.kind === "current" && (e.scanStale || e.attributionStale);
        expect(staleMark(e) !== null).toBe(stale);
        expect(Boolean(attemptFact(e, NOW).stale)).toBe(e.kind === "current" && e.scanStale);
        expect(Boolean(proofFact(e).stale)).toBe(e.kind === "current" && e.attributionStale);
      }),
      { numRuns: NUM_RUNS },
    );
  });

  it("never shows numbers unless the evidence is current", () => {
    fc.assert(
      fc.property(evidence, (e) => {
        const shown = [attemptFact(e, NOW), proofFact(e)].map((f) => `${f.value} ${f.sub}`).join(" ");
        if (e.kind !== "current") expect(shown).not.toMatch(/\d/);
      }),
      { numRuns: NUM_RUNS },
    );
  });

  it("never shows a percent when there are no UI PRs", () => {
    fc.assert(
      fc.property(current, (e) => {
        const fact = proofFact(e);
        expect(fact.value.endsWith("%")).toBe(e.proof.kind === "counts");
      }),
      { numRuns: NUM_RUNS },
    );
  });

  it("says a usage report Slopalytics never read was never read, not old or empty", () => {
    fc.assert(
      fc.property(current, (e) => {
        const mark = staleMark(e) ?? "";
        expect(mark).not.toMatch(/ and the PR attribution is /);
        if (e.scannedAt !== null || !e.scanStale) return;
        expect(mark).toMatch(/never read this machine's usage report/);
        expect(mark).not.toMatch(/usage report (is|and)/);
        expect(attemptFact(e, NOW).sub).not.toMatch(/no attempts/);
      }),
      { numRuns: NUM_RUNS },
    );
  });
});

describe("Cirro version", () => {
  it("shows a commit SHA at 12 characters, as the app shows SHAs elsewhere, and keeps the rest", () => {
    // Cirro reports a short or a full SHA.
    const hex = fc.stringMatching(/^[0-9a-f]{7,40}$/);
    const version = fc.stringMatching(/^[0-9]{1,2}\.[0-9]{1,2}\.[0-9]{1,2}$/);
    fc.assert(
      fc.property(version, hex, fc.boolean(), (v, sha, thisMac) => {
        // The tile is narrow, so the version is the value and the SHA goes on the line under it.
        const shown = cirroFact({ kind: "installed", version: `${v} (${sha})` }, thisMac);
        expect(shown.value).toBe(v);
        expect(shown.sub).toContain(sha.slice(0, 12));
        if (sha.length > 12) expect(shown.sub).not.toContain(sha.slice(0, 13));
        expect(cirroFact({ kind: "installed", version: v }, thisMac).value).toBe(v);
      }),
      { numRuns: NUM_RUNS },
    );
  });
});
