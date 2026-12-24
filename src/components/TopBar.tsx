import { useMutation } from "@tanstack/react-query";
import type { FleetView } from "../bindings/FleetView";
import { findMachine, findRunner, selectionId, type Selection } from "../lib/nav";
import { LB_TEXT } from "../lib/loadBalancingText";
import { sourceHealth } from "../lib/status";
import { commands, isLive } from "../lib/tauri";
import { useUi } from "../store";
import { Icon } from "./icons";
import { Button, ErrorText, StatusDot, TimeAgo } from "./ui";

const PAGE_NAMES: Partial<Record<Selection["kind"], string>> = {
  overview: "Overview",
  runners: "Runner overview",
  queue: "Queued jobs",
  "load-balancing": LB_TEXT.title,
  projects: "Projects",
  "add-machine": "Add host",
  moving: "Moving to central",
  retiring: "Retiring",
};

/** The window's bar: the Fleet mark, where you are, and whether the app's own sources are current. */
export function TopBar({ view, selection }: { view: FleetView; selection: Selection }) {
  const select = useUi((s) => s.select);
  const runner = selection.kind === "runner" ? findRunner(view, selection.key) : undefined;
  const machine = findMachine(view, selection.kind === "machine" ? selection.id : runner?.machineId ?? null);
  // A machine's page compares only its inventory host; one outside the inventory has nothing to compare.
  const inventoryHost = machine ? machine.desired?.host.id : null;
  const check = useMutation({
    mutationFn: async () => {
      await commands.refreshNow();
      if (view.plan.organization && inventoryHost !== undefined) await commands.desiredRefresh(inventoryHost);
    },
  });
  const checking = view.plan.refreshing || check.isPending;
  const crumbs: { label: string; selection?: Selection }[] = [{ label: "Fleet", selection: { kind: "overview" } }];
  const page = PAGE_NAMES[selection.kind];
  if (page) crumbs.push({ label: page });
  if (machine) crumbs.push({ label: machine.displayName, selection: { kind: "machine", id: machine.id } });
  if (runner) crumbs.push({ label: runner.name });
  const sources = sourceHealth(view);
  const failing = sources.filter((s) => s.error);
  const waiting = sources.filter((s) => !s.error && !s.checkedAt);
  // The view is rebuilt every few seconds, so its own time says nothing. The newest good read does.
  const updated = sources.flatMap((s) => s.checkedAt ?? []).sort((a, b) => Date.parse(b) - Date.parse(a))[0];

  return (
    <>
      <header data-tauri-drag-region="deep" className="frost flex h-[54px] shrink-0 items-center gap-3 border-b border-line pr-4 pl-[92px]">
        <span className="flex size-6 shrink-0 items-center justify-center rounded-md bg-ink text-bg"><Icon name="server" /></span>
        <nav aria-label="Breadcrumb" className="min-w-0 flex-1">
          <ol className="flex min-w-0 items-center gap-1 text-[13px]">
            {crumbs.map((crumb, i) => {
              const target = i < crumbs.length - 1 ? crumb.selection : undefined;
              return <li key={crumb.selection ? selectionId(crumb.selection) : "current"} className={`flex min-w-0 items-center gap-1 ${i === 0 ? "shrink-0" : ""}`}>
                {i > 0 && <span className="shrink-0 text-ink-3"><Icon name="chevron" size={13} /></span>}
                {target
                  ? <button className={`truncate hover:text-ink ${i === 0 ? "text-[14px] font-semibold" : "text-ink-2"}`} onClick={() => select(target)}>{crumb.label}</button>
                  : <span className="truncate text-ink-2" aria-current={i === crumbs.length - 1 ? "page" : undefined} title={crumb.label}>{crumb.label}</span>}
              </li>;
            })}
          </ol>
        </nav>
        <span
          data-live
          className="flex shrink-0 items-center gap-2 font-mono text-[11.5px] text-ink-2 tabular"
          title={sources.map((s) => `${s.name}: ${s.error ?? (s.checkedAt ? new Date(s.checkedAt).toLocaleString() : "not read yet")}`).join("\n")}
        >
          <StatusDot tone={view.source === "demo" ? "muted" : failing.length > 0 ? "warn" : waiting.length > 0 ? "muted" : "ok"} hollow={waiting.length > 0} size={7} />
          {view.source === "demo" ? "Demo data" : <>
            {failing.length > 0 && `${failing.length} failing · `}{waiting.length > 0 && `${waiting.length} not read yet · `}
            {updated ? <>Updated <TimeAgo iso={updated} /></> : "Waiting"}
          </>}
        </span>
        {/* The Overview has its own Refresh, which asks no machine. */}
        {selection.kind !== "overview" && (
          <Button small variant="primary" disabled={!isLive(view) || checking} onClick={() => check.mutate()}>
            {checking ? "Checking…" : "Check now"}
          </Button>
        )}
      </header>
      {check.isError && <div className="border-b border-line px-6 py-2"><ErrorText error={check.error} /></div>}
    </>
  );
}
