import type { FleetView } from "../../bindings/FleetView";
import { useNow } from "../../hooks";
import { timeAgo } from "../../lib/format";
import { HOST_KIND_META, HOST_KINDS, fleetCountSummary, hostsByKind } from "../../lib/hosts";
import { sourceHealth } from "../../lib/status";
import { isLive } from "../../lib/tauri";
import { Section } from "../ui";
import { Icon } from "../icons";
import { activeAlerts } from "../../lib/monitoring";
import { Attention, ClearedList } from "./Attention";
import { OperationCard, operationIssue } from "./changes";
import { InventoryProblem, PageHeader } from "./shared";
import { JobBoard } from "./JobBoard";
import { MachineTable } from "./MachineTable";
import { ActiveAlerts, EventTimeline, MonitoringError } from "./Monitoring";
import { RunnerChecks } from "./RunnerChecks";
import { Pools } from "./Pools";
import { Unlinked } from "./Unlinked";
import { Welcome } from "./Welcome";

export function Overview({ view }: { view: FleetView }) {
  const s = view.summary;
  const machines = view.machines;

  if (view.orgs.length === 0 && machines.length === 0 && view.source === "live") {
    return <Welcome view={view} />;
  }

  const orgs = view.orgs.map((o) => o.login).join(", ");
  const alerts = activeAlerts(view, view.monitoring.alerts);
  const byKind = hostsByKind(machines);
  // Machines always show, so an empty fleet says so. Every other kind shows once it has a host.
  const kinds = HOST_KINDS.filter((k) => k === "machine" || byKind[k].length > 0);
  const runnerLists = view.orgs.some((o) => o.runnersError !== null) ? "failed" : view.orgs.every((o) => o.runnersAsOf !== null) ? "read" : "checking";
  return (
    <div>
      <PageHeader
        title="Fleet overview"
        subtitle={`${fleetCountSummary(s)}${orgs ? ` · ${orgs}` : ""}`}
      />
      <PlanLine view={view} />
      <SourceLine view={view} />

      {/* 1. Fix: what blocks the fleet right now. Each part is absent while it has nothing to say. */}
      <InventoryProblem view={view} />
      {view.plan.operation && <OperationCard view={view} op={view.plan.operation} issue={operationIssue(view)} />}
      <Attention view={view} issues={view.issues.filter((i) => i.id !== "inventory")} />
      <MonitoringError view={view} />
      {alerts.length > 0 && <Section title="Active alerts" count={alerts.length} icon={<span className="text-warn"><Icon name="pulse" /></span>}>
        <ActiveAlerts alerts={alerts} view={view} showMachine />
      </Section>}
      <ClearedList issues={view.issues} />

      {/* 2. Watch: jobs running, waiting and stuck. */}
      <JobBoard view={view} />

      {/* 3. Check: each host and its runners, one table per kind, with the central pools beside the runner VMs. */}
      {kinds.map((kind, i) => {
        const meta = HOST_KIND_META[kind];
        return (
          <Section key={kind} title={meta.overviewTitle} count={byKind[kind].length} icon={<Icon name={meta.icon} />} action={i === 0 &&
            <div className="flex items-center gap-3 text-[12px] text-ink-2">
              <Legend color="bg-busy">Working</Legend>
              <Legend color="bg-ok">Idle</Legend>
              <Legend color="border border-dashed border-bad">Offline</Legend>
              <Legend color="border border-dashed border-muted">Unknown</Legend>
            </div>
          }>
            <MachineTable machines={byKind[kind]} runnerLists={runnerLists} columnLabel={meta.columnLabel} />
          </Section>
        );
      })}
      {view.pools && <Pools pools={view.pools} view={view} fold="closed" />}

      {/* 4. Look up: reference that waits behind one click. */}
      {view.unmatchedRunners.length > 0 && <Unlinked view={view} fold="closed" />}
      <EventTimeline key={view.source} view={view} latest={view.monitoring.events} fold="closed" />
      {(view.plan.organization || view.plan.controlChecks.length > 0) && (
        <RunnerChecks
          host={null}
          checks={view.plan.controlChecks}
          checkedAt={view.plan.checksAt}
          running={view.plan.doctorRunning}
          live={isLive(view)}
          fold="closed"
          notRun="Read-only: GitHub access and the inventory here, and each machine over SSH. Each machine's results appear on its page."
        />
      )}
    </div>
  );
}

function Legend({ color, children }: { color: string; children: React.ReactNode }) {
  return <span className="flex items-center gap-1.5"><span aria-hidden className={`h-3 w-1.5 rounded-[2px] ${color}`} />{children}</span>;
}

/** When the fleet was last compared with the inventory. */
/** Each source's last good read. A failing one shows in red with its error on hover. */
function SourceLine({ view }: { view: FleetView }) {
  const now = useNow();
  return (
    <p className="mt-0.5 break-words text-[12px] text-ink-2">
      {sourceHealth(view).map((s, i) => (
        <span key={s.name}>
          {i > 0 && " · "}
          <span className={s.error ? "text-bad" : undefined} title={s.error ?? undefined}>
            {s.name} {s.error ? `failing, last good ${timeAgo(s.checkedAt, now)}` : timeAgo(s.checkedAt, now)}
          </span>
        </span>
      ))}
    </p>
  );
}

function PlanLine({ view }: { view: FleetView }) {
  const now = useNow();
  const p = view.plan;
  if (!p.organization && !p.inventoryError) return null;
  return (
    <p className="mt-1 break-words text-[12px] text-ink-2">
      {p.refreshing
        ? "Checking GitHub and each machine against the inventory…"
        : p.checkedAt
          ? `Compared with ${p.inventoryPath} ${timeAgo(p.checkedAt, now)}.`
          : "Not compared with the inventory yet. Check now reads GitHub and each machine over SSH; it never changes anything."}
    </p>
  );
}
