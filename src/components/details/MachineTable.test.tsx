import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { previewFleet } from "../../lib/preview";
import { MachineTable } from "./MachineTable";

describe("machines table Runners column", () => {
  it("never reads as connected runners for a connected machine that has none", () => {
    const machine = previewFleet().machines.find((m) => m.runners.length === 0 && m.connection.kind === "connected")!;
    const runnersCell = (runnersRead: boolean, m = machine) => renderToStaticMarkup(<MachineTable machines={[m]} runnersRead={runnersRead} />).split("<td")[2];
    expect(runnersCell(true)).not.toContain("Connected");
    expect(runnersCell(true)).toContain("No runners");
    // Before GitHub's first runner read, a runner it would link may still be missing.
    expect(runnersCell(false)).toContain("Checking runners");
    // An offline machine keeps its written status.
    expect(runnersCell(true, { ...machine, connection: { kind: "offline", lastSeen: null } })).toContain("Offline");
  });
});
