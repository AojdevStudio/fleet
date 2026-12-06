import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { DiskStats } from "../bindings/DiskStats";
import { previewFleet } from "./preview";
import { diskUsedFraction, memoryUsedFraction, primaryDisk } from "./health";

const NUM_RUNS = Number(process.env.FC_NUM_RUNS) || 300;
const health = previewFleet().machines.find((machine) => machine.health)!.health!;

const ROOT_MOUNTS = ["/", "C:", "C:\\", "c:/", "D:\\", "e:/"];
const NON_ROOT_MOUNTS = ["/Volumes/Data", "/home", "C:\\workspace", "D:\\builds", "/var/lib"];

describe("health selector properties", () => {
  it("primaryDisk prefers any root mount over non-root mounts regardless of order, else first disk", () => {
    const arbRoot = fc.constantFrom(...ROOT_MOUNTS).map((mountPoint): DiskStats => ({ mountPoint, availableBytes: 2, totalBytes: 10 }));
    const arbSub = fc.constantFrom(...NON_ROOT_MOUNTS).map((mountPoint): DiskStats => ({ mountPoint, availableBytes: 1, totalBytes: 10 }));
    fc.assert(
      fc.property(
        fc.array(arbSub, { maxLength: 4 }),
        fc.option(arbRoot, { nil: null }),
        fc.array(arbSub, { maxLength: 4 }),
        (before, root, after) => {
          const disks = root ? [...before, root, ...after] : [...before, ...after];
          const picked = primaryDisk({ ...health, disks });
          if (root) {
            expect(picked).toBe(root);
          } else {
            expect(picked).toBe(disks[0]);
          }
        },
      ),
      { numRuns: NUM_RUNS },
    );
  });

  it("diskUsedFraction and memoryUsedFraction stay in [0, 1] and decrease as available bytes increase", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: 1, max: 1_000_000_000 }),
        fc.integer({ min: 0, max: 1_000_000_000 }),
        fc.integer({ min: 0, max: 1_000_000_000 }),
        (total, aRaw, bRaw) => {
          const a = Math.min(aRaw, total);
          const b = Math.min(bRaw, total);
          const low = Math.min(a, b);
          const high = Math.max(a, b);
          const fLow = diskUsedFraction({ mountPoint: "/", totalBytes: total, availableBytes: low })!;
          const fHigh = diskUsedFraction({ mountPoint: "/", totalBytes: total, availableBytes: high })!;
          expect(fLow).toBeGreaterThanOrEqual(0);
          expect(fLow).toBeLessThanOrEqual(1);
          expect(fHigh).toBeGreaterThanOrEqual(0);
          expect(fHigh).toBeLessThanOrEqual(1);
          expect(fLow).toBeGreaterThanOrEqual(fHigh);
          expect(memoryUsedFraction({ ...health, memoryTotalBytes: total, memoryAvailableBytes: low })).toBe(fLow);
        },
      ),
      { numRuns: NUM_RUNS },
    );
  });
});
describe("shared health selectors", () => {
  it("preserves missing metrics", () => {
    expect(primaryDisk(null)).toBeUndefined();
    expect(memoryUsedFraction(null)).toBeNull();
    expect(memoryUsedFraction({ ...health, memoryAvailableBytes: null })).toBeNull();
    expect(diskUsedFraction(undefined)).toBeNull();
  });
});
