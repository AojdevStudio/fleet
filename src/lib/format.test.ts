import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { byteUnits, elapsedSince, formatBytes, formatElapsed, formatUptime, shortDuration, timeAgo } from "./format";

const NUM_RUNS = Number(process.env.FC_NUM_RUNS) || 300;

function parseElapsedSeconds(text: string): number {
  const parts = text.split(":").map(Number);
  if (parts.length === 2) return parts[0] * 60 + parts[1];
  if (parts.length === 3) return parts[0] * 3600 + parts[1] * 60 + parts[2];
  return Number.NaN;
}

describe("format properties", () => {
  it("formatElapsed round-trips non-negative seconds and clamps negative clock skew to 0:00", () => {
    fc.assert(
      fc.property(fc.integer({ min: -1_000_000, max: 500_000_000 }), (ms) => {
        const text = formatElapsed(ms);
        const expectedSecs = Math.max(0, Math.floor(ms / 1000));
        if (expectedSecs < 3600) {
          expect(text).toMatch(/^\d+:\d{2}$/);
        } else {
          expect(text).toMatch(/^\d+:\d{2}:\d{2}$/);
        }
        expect(parseElapsedSeconds(text)).toBe(expectedSecs);
      }),
      { numRuns: NUM_RUNS },
    );
  });

  it("timeAgo returns just now under 5s and <shortDuration> ago from 5s upward", () => {
    const baseMs = Date.parse("2026-10-03T12:00:00Z");
    fc.assert(
      fc.property(fc.integer({ min: -60_000, max: 30 * 86_400_000 }), (deltaMs) => {
        const iso = new Date(baseMs - deltaMs).toISOString();
        const text = timeAgo(iso, baseMs);
        const secs = Math.round(deltaMs / 1000);
        if (secs < 5) {
          expect(text).toBe("just now");
        } else {
          expect(text).toBe(`${shortDuration(secs)} ago`);
        }
      }),
      { numRuns: NUM_RUNS },
    );
  });

  it("formatBytes always emits a valid unit label for every non-negative finite byte count", () => {
    const kindArb = fc.constantFrom<"memory" | "disk">("memory", "disk");
    fc.assert(
      fc.property(fc.integer({ min: 0, max: 10_000_000_000_000 }), kindArb, (bytes, kind) => {
        const units = byteUnits(kind);
        const text = formatBytes(bytes, units);
        const [num, unit] = text.split(" ");
        expect(units.names).toContain(unit);
        expect(Number(num)).toBeGreaterThanOrEqual(0);
        if (unit === "B") {
          expect(num).toBe(String(bytes));
        }
      }),
      { numRuns: NUM_RUNS },
    );
  });

  it("formatUptime partitions seconds into m, h m, and d h with bounded components", () => {
    fc.assert(
      fc.property(fc.integer({ min: 0, max: 365 * 86_400 }), (secs) => {
        const text = formatUptime(secs);
        const d = Math.floor(secs / 86_400);
        const h = Math.floor((secs % 86_400) / 3600);
        const m = Math.floor((secs % 3600) / 60);
        if (d > 0) {
          expect(text).toBe(`${d}d ${h}h`);
          expect(h).toBeLessThan(24);
        } else if (h > 0) {
          expect(text).toBe(`${h}h ${m}m`);
          expect(m).toBeLessThan(60);
        } else {
          expect(text).toBe(`${m}m`);
          expect(m).toBeLessThan(60);
        }
      }),
      { numRuns: NUM_RUNS },
    );
  });
});

describe("format boundaries and OS unit parity", () => {
  it("handles missing timestamps, missing byte sizes, and elapsedSince", () => {
    expect(elapsedSince("2026-10-03T12:00:00Z", Date.parse("2026-10-03T12:12:05Z"))).toBe("12:05");
    expect(timeAgo(null, Date.parse("2026-10-03T12:00:00Z"))).toBe("never");
    expect(formatBytes(null)).toBe("—");
  });

  it("shows every machine's sizes in one unit system: GB names, disks in powers of 1000", () => {
    fc.assert(
      fc.property(fc.integer({ min: 0, max: 10_000_000_000_000 }), fc.constantFrom<"memory" | "disk">("memory", "disk"), (bytes, kind) => {
        const shown = formatBytes(bytes, byteUnits(kind));
        expect(shown).not.toMatch(/iB$/);
        if (kind === "disk") expect(shown).toBe(formatBytes(bytes));
        // Memory counts in powers of 1024, so 48 GiB of RAM reads as the 48 GB it is sold as.
        if (kind === "memory") expect(formatBytes(48 * 1024 ** 3, byteUnits(kind))).toBe("48.0 GB");
      }),
      { numRuns: NUM_RUNS },
    );
  });
});

describe("sizes in the fleet view", () => {
  it("use one unit system everywhere: no KiB, MiB, GiB or TiB in any text the view carries", async () => {
    const { previewFleet } = await import("./preview");
    expect(JSON.stringify(previewFleet()).match(/\d\s?[KMGT]iB\b[^"]*/g) ?? []).toEqual([]);
  });
});
