// Renders the real MachinePreferencesForm for the first demo machine, with synthetic preferences.
// When the form closes after a save, a fresh form mounts so the run can go on. Mounts alternate between two
// starting states: a personal name and a note, the machine's default name with no note, and an inventory-only
// machine whose ID does not come from Tailscale.
import "./native.ts";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useLayoutEffect, useReducer, useRef } from "react";
import { createRoot } from "react-dom/client";
import { defaultMachineName, MachinePreferencesForm } from "../../../src/components/MachinePreferencesForm";
import { previewFleet } from "../../../src/lib/preview";

const [demo, inventoryOnly] = previewFleet().machines;
const machines = [
  { ...demo, displayName: "Bench machine", description: "Synthetic test note." },
  { ...demo, displayName: defaultMachineName(demo), description: null },
  { ...inventoryOnly, displayName: defaultMachineName(inventoryOnly), description: null },
];
const queryClient = new QueryClient();

function Harness() {
  const [generation, remount] = useReducer((n: number) => n + 1, 0);
  const root = useRef<HTMLDivElement>(null);
  const machine = machines[generation % machines.length];
  // spec.ts reads the machine and what the fresh form showed here. The form's DOM is in place before this runs.
  useLayoutEffect(() => {
    const element = root.current;
    if (!element) return;
    element.dataset.id = machine.id;
    element.dataset.mountedName = element.querySelector("input")?.value ?? "";
    element.dataset.mountedDescription = element.querySelector("textarea")?.value ?? "";
  }, [generation, machine]);
  return (
    <div id="machine" ref={root}>
      <QueryClientProvider client={queryClient}>
        <MachinePreferencesForm key={generation} machine={machine} close={remount} />
      </QueryClientProvider>
    </div>
  );
}

createRoot(document.body.appendChild(document.createElement("div"))).render(<Harness />);
