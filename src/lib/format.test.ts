import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { OsFamily } from "../bindings/OsFamily";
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

  it("formatBytes always emits a valid unit label for every OS and non-negative finite byte count", () => {
    const osArb = fc.constantFrom<OsFamily | null | undefined>("macos", "windows", "linux", "other", null, undefined);
    const kindArb = fc.constantFrom<"memory" | "disk">("memory", "disk");
    fc.assert(
      fc.property(fc.integer({ min: 0, max: 10_000_000_000_000 }), osArb, kindArb, (bytes, os, kind) => {
        const units = byteUnits(os, kind);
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

  it("matches each OS's own byte tools", () => {
    const mem48 = 48 * 1024 ** 3;
    expect(formatBytes(mem48, byteUnits("macos", "memory"))).toBe("48.0 GB");
    expect(formatBytes(mem48, byteUnits("windows", "memory"))).toBe("48.0 GB");
    expect(formatBytes(mem48, byteUnits("linux", "memory"))).toBe("48.0 GiB");
    expect(formatBytes(500_000_000_000, byteUnits("macos", "disk"))).toBe("500 GB");
    expect(formatBytes(500_000_000_000, byteUnits("windows", "disk"))).toBe("466 GB");
    expect(formatBytes(500_000_000_000, byteUnits("linux", "disk"))).toBe("466 GiB");
    expect(formatBytes(mem48, byteUnits(null, "memory"))).toBe("51.5 GB");
  });
});
