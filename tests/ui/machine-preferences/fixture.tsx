// Renders the real MachinePreferencesForm for the first demo machine, with synthetic preferences.
// When the form closes after a save, a fresh form mounts so the run can go on.
import "./native.ts";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useReducer } from "react";
import { createRoot } from "react-dom/client";
import { MachinePreferencesForm } from "../../../src/components/MachinePreferencesForm";
import { previewFleet } from "../../../src/lib/preview";

const machine = { ...previewFleet().machines[0], displayName: "Bench machine", description: "Synthetic test note." };
const queryClient = new QueryClient();

function Harness() {
  const [generation, remount] = useReducer((n: number) => n + 1, 0);
  return (
    <QueryClientProvider client={queryClient}>
      <MachinePreferencesForm key={generation} machine={machine} close={remount} />
    </QueryClientProvider>
  );
}

const root = document.body.appendChild(document.createElement("div"));
// spec.ts reads the machine and its stored values here, to build the request a Save should send.
root.id = "machine";
root.dataset.id = machine.id;
root.dataset.displayName = machine.displayName;
root.dataset.description = machine.description;
createRoot(root).render(<Harness />);
