import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { probeSays } from "../src/cell";

describe("isolation probe", () => {
  it("accepts only the exact set of targets that must answer", () => {
    expect(probeSays("0\n1\nprobed\n", [0, 1])).toBe(true);
    expect(probeSays("probed\n", [])).toBe(true);
    for (const wrong of ["", "probed", "0\nprobed", "0\n0\nprobed", "Welcome\n1\nprobed", "Welcome\n0\n1\nprobed", "0\n1"])
      expect(probeSays(wrong, [0, 1])).toBe(false);
    // The Cell must have run the whole probe and reached nothing.
    for (const wrong of ["", "0\nprobed", "Welcome\nprobed"]) expect(probeSays(wrong, [])).toBe(false);
  });
  it("never takes one set of answers for another", () => {
    const sets = fc.uniqueArray(fc.nat(6)).map((list) => [...list].sort((a, b) => a - b));
    fc.assert(
      fc.property(sets, sets, (answered, expected) => {
        expect(probeSays([...answered, "probed"].join("\n"), expected)).toBe(answered.join() === expected.join());
      }),
    );
  });
});
