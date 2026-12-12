import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { previewFleet } from "../../lib/preview";
import { MachineTable } from "./MachineTable";

describe("machines table Runners column", () => {
  it("never reads as connected runners for a connected machine that has none", () => {
    const machine = previewFleet().machines.find((m) => m.runners.length === 0 && m.connection.kind === "connected")!;
    const runnersCell = (runnerLists: "read" | "checking" | "failed", m = machine) =>
      renderToStaticMarkup(<MachineTable machines={[m]} runnerLists={runnerLists} />).split("<td")[2];
    expect(runnersCell("read")).not.toContain("Connected");
    expect(runnersCell("read")).toContain("No runners");
    // Before GitHub's first runner read, a runner it would link may still be missing.
    expect(runnersCell("checking")).toContain("Checking runners");
    // A failed runner read says so, before or after an earlier good one.
    expect(runnersCell("failed")).toContain("Runners unknown");
    // An offline machine keeps its written status.
    expect(runnersCell("read", { ...machine, connection: { kind: "offline", lastSeen: null } })).toContain("Offline");
  });
});
