import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { previewFleet } from "../../lib/preview";
import { MachineTable } from "./MachineTable";

describe("machines table Runners column", () => {
  it("never reads as connected runners for a connected machine that has none", () => {
    const machine = previewFleet().machines.find((m) => m.runners.length === 0 && m.connection.kind === "connected")!;
    const html = renderToStaticMarkup(<MachineTable machines={[machine]} />);
    const runnersCell = html.split("<td")[2];
    expect(runnersCell).not.toContain("Connected");
    expect(runnersCell).toContain("No runners");
  });
});
