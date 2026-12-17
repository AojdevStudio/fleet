// @vitest-environment happy-dom
/** The Load balancing line on a machine's pane is a way to the Load balancing pane. */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it } from "vitest";
import { previewFleet } from "../../lib/preview";
import { useUi } from "../../store";
import { MachineLoadLine } from "./LoadBalancing";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

it("leads from a machine's pane to the Load balancing pane", () => {
  const view = previewFleet();
  const studio = view.machines.find((m) => m.desired?.host.t3Environment === "env-studio");
  if (!studio) throw new Error("the demo has no machine for env-studio");
  useUi.getState().select({ kind: "machine", id: studio.id });
  const host = document.createElement("div");
  const root = createRoot(host);
  act(() => root.render(<MachineLoadLine machine={studio} broker={view.broker} />));
  const line = host.querySelector<HTMLButtonElement>("button[data-machine-load]");
  if (!line) throw new Error("no Load balancing line");
  act(() => line.click());
  expect(useUi.getState().selection).toEqual({ kind: "load-balancing" });
  act(() => root.unmount());
});
