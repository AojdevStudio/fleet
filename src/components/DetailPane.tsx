import { useMutation } from "@tanstack/react-query";
import { useEffect, useRef } from "react";
import type { FleetView } from "../bindings/FleetView";
import { findMachine, findRunner, selectionId, type Selection } from "../lib/nav";
import { commands, isTauri } from "../lib/tauri";
import { AddMachine } from "./details/AddMachine";
import { LoadBalancingDetail } from "./details/LoadBalancing";
import { ProjectsDetail } from "./details/Projects";
import { MachineDetail } from "./details/MachineDetail";
import { Overview } from "./details/Overview";
import { QueueDetail } from "./details/QueueDetail";
import { MovingDetail, RetiringDetail } from "./details/Rollout";
import { RunnerDetail } from "./details/RunnerDetail";
import { RunnerOverview } from "./details/RunnerOverview";
import { ErrorText } from "./ui";

export function DetailPane({ view, selection }: { view: FleetView; selection: Selection }) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const current = selectionId(selection);
  useEffect(() => { if (scrollRef.current) scrollRef.current.scrollTop = 0; }, [current]);
  const runner = selection.kind === "runner" ? findRunner(view, selection.key) : undefined;
  const machine = findMachine(view, selection.kind === "machine" ? selection.id : runner?.machineId ?? null);

  let body: React.ReactNode;
  switch (selection.kind) {
    case "overview": body = <Overview view={view} />; break;
    case "runners": body = <RunnerOverview view={view} />; break;
    case "queue": body = <QueueDetail view={view} />; break;
    case "load-balancing": body = <LoadBalancingDetail view={view} />; break;
    case "projects": body = <ProjectsDetail view={view} />; break;
    case "machine": body = machine ? <MachineDetail machine={machine} view={view} /> : null; break;
    case "runner": body = runner ? <RunnerDetail runner={runner} view={view} /> : null; break;
    case "add-machine": body = <AddMachine view={view} />; break;
    case "moving": body = <MovingDetail view={view} />; break;
    case "retiring": body = <RetiringDetail view={view} />; break;
  }

  return (
    <main className="flex min-w-0 flex-1 flex-col bg-bg">
      {view.source === "demo" && <DemoBanner />}
      <div ref={scrollRef} className="scroll min-h-0 flex-1">
        <div key={current} className="mx-auto w-full max-w-[1200px] p-7">{body}</div>
      </div>
    </main>
  );
}

function DemoBanner() {
  const live = useMutation({ mutationFn: () => commands.setDemoMode(false) });
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-demo-border bg-demo-bg px-5 py-2 text-[12px] text-demo-text">
      <span className="font-semibold tracking-wide">DEMO DATA</span>
      <span className="min-w-0 flex-1 truncate">Fictional machines and GitHub data.{isTauri ? " Turn off with View ▸ Toggle Demo Data (⇧⌘D)." : " Open the desktop app for live data."}</span>
      {isTauri && <button className="shrink-0 rounded-md border border-demo-border px-2 py-1 font-medium hover:bg-hover disabled:opacity-50" disabled={live.isPending} onClick={() => live.mutate()}>Show live data</button>}
      {live.isError && <ErrorText error={live.error} className="w-full" />}
    </div>
  );
}
