import { useMutation } from "@tanstack/react-query";
import { useState, type ReactNode } from "react";
import type { FleetIssue } from "../../bindings/FleetIssue";
import type { FleetView } from "../../bindings/FleetView";
import type { MachineView } from "../../bindings/MachineView";
import { useNow } from "../../hooks";
import { operationRunning, requestTargetsMachine } from "../../lib/desired";
import { timeAgo } from "../../lib/format";
import { activityCounts, machineStatus, THIS_MAC } from "../../lib/status";
import { hostChecksBrief } from "../../lib/t3";
import { commands, isLive } from "../../lib/tauri";
import { Button, Callout, Card, ErrorText, Pill, Section } from "../ui";
import { Icon } from "../icons";
import { FixWithAgent } from "./SendToT3";
import { OperationCard, operationIssue, useChange } from "./changes";
import { ChangePanel } from "./ReviewCard";
import { HOST_KIND_META } from "../../lib/hosts";
import { HealthMeters, PageHeader } from "./shared";
import { MachineChanges } from "./MachineChanges";
import { MachineDiagnostics } from "./MachineDiagnostics";
import { MachineFacts } from "./MachineFacts";
import { MachineGlance } from "./MachineGlance";
import { MachineRecording } from "./MachineRecording";
import { MachinePreferencesForm } from "../MachinePreferencesForm";
import { MachineMonitoring } from "./Monitoring";
import { MachineLoadLine } from "./LoadBalancing";
import { RunnerChecks } from "./RunnerChecks";
import { RunnerTable } from "./RunnerTable";
import { ActionText, Attention, IssueButtons } from "./Attention";
import { CopyValue } from "../CopyValue";

const OS_NAME = { macos: "macOS", linux: "Linux", windows: "Windows", other: "Other" } as const;

export function MachineDetail({ machine: m, view }: { machine: MachineView; view: FleetView }) {
  const [editing, setEditing] = useState(false);
  const change = useChange();
  const st = machineStatus(m.connection);
  const d = m.desired;
  const op = view.plan.operation;
  const busy = operationRunning(view);
  const live = isLive(view);
  const hostname = m.tailnet?.hostname !== m.displayName ? m.tailnet?.hostname : null;
  const address = m.tailnet?.dnsName ?? m.host;
  const os = m.osVersion ?? (m.os ? OS_NAME[m.os] : null);
  const meta = HOST_KIND_META[m.kind];
  const subtitle = <>
    {m.kind !== "machine" && `${meta.singular} · `}
    {hostname && <><CopyValue value={hostname} label="Hostname" /> · </>}
    <CopyValue value={address} label="Address" />{os && ` · ${os}`}{m.thisMac && ` · ${THIS_MAC}`}
  </>;

  return (
    <div>
      <PageHeader
        titleText={m.displayName}
        icon={<Icon name={meta.icon} size={18} />}
        title={<CopyValue value={m.displayName} label="Machine name" showIcon={false} />}
        status={<>
          <Pill tone={st.tone} hollow={st.hollow}>{st.label}</Pill>
          {live && !editing && <Button small variant="ghost" aria-label={`Edit ${m.displayName}`} onClick={() => setEditing(true)}>Edit…</Button>}
        </>}
        subtitle={subtitle}
      />
      {editing && live ? <Card className="mt-4 px-4 py-3">
        <p className="text-[12px] text-ink-2">Personal name and description, saved only on this Mac.</p>
        <MachinePreferencesForm machine={m} close={() => setEditing(false)} />
      </Card> : m.description && <p className="mt-3 whitespace-pre-wrap break-words text-[12.5px] text-ink-2 selectable">{m.description}</p>}
      <div className="mt-8 space-y-3"><MachineLoadLine machine={m} broker={view.broker} />
        <MachineGlance m={m} tailnetAsOf={view.tailnet.asOf} />
        {m.health && <HealthMeters h={m.health} />}
      </div>

      {op && requestTargetsMachine(op.request, m) && <OperationCard view={view} op={op} issue={operationIssue(view)} />}
      {d && <MachineChanges d={d} change={change} live={live && !busy} />}
      <ChangePanel change={change} busy={busy} />
      <Attention view={view} machineId={m.id} issues={view.issues.filter((i) => i.machineId === m.id && i.category !== "connection")} />
      <ConnectionNotice view={view} m={m} issue={view.issues.find((i) => i.id === `${m.id}:connection` && !i.cleared)} />
      {m.connection.kind === "disabled" && d && <ChecksOffNotice view={view} m={m} hostId={d.host.id} live={live} />}
      {m.connection.kind !== "disabled" && <>
        <MachineMonitoring key={`${view.source}:${m.id}`} machine={m} view={view} />
        <MachineRecording machine={m} />
        <MachineDiagnostics machine={m} />
      </>}

      <Section title="Runners" count={m.runners.length} action={<span className="font-mono text-[12px] text-ink-2">{runnerSummary(m)}</span>}>
        <RunnerTable m={m} />
      </Section>

      <MachineFacts m={m} inFleet={view.machines.some((x) => x.id === m.id)} tailnetAsOf={view.tailnet.asOf} />
      {d && (
        <RunnerChecks
          host={d.host.id}
          checks={d.checks}
          checkedAt={d.checksAt}
          running={view.plan.doctorRunning}
          live={live}
          notRun={m.thisMac
            ? "Read-only on this Mac, without SSH: identity, prerequisites, disk and power settings."
            : "Read-only over SSH: identity, prerequisites, disk and power settings (and auto-logon for logon-task hosts)."}
        />
      )}

      {m.warnings.length > 0 && (
        <Section title={m.thisMac ? "Check notes" : "SSH check notes"} count={m.warnings.length}>
          <Card className="px-4 py-3 text-[12px] text-ink-2 selectable">
            {m.warnings.map((w) => (
              <div key={w}>{w}</div>
            ))}
          </Card>
        </Section>
      )}
    </div>
  );
}

function runnerSummary(m: MachineView): string {
  const c = activityCounts(m.runners);
  return `${c.busy} working · ${c.idle} idle · ${c.offline} offline${c.unknown ? ` · ${c.unknown} unknown` : ""}`;
}

function ChecksOffNotice({ view, m, hostId, live }: { view: FleetView; m: MachineView; hostId: string; live: boolean }) {
  const enable = useMutation({ mutationFn: () => commands.setHostEnabled(hostId, true) });
  const online = m.tailnet?.online === true;
  return (
    <Callout tone="warn" title="SSH checks are off in your inventory">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1 basis-[280px]">
          {online ? "This machine is online on Tailnet, but " : "This machine has "}
          <code className="mono">enabled = false</code> in <code className="mono">{view.plan.inventoryPath || "inventory/fleet.toml"}</code>,
          so SSH health polling, monitoring, and diagnostics are paused.
          {enable.isError && <ErrorText error={enable.error} className="mt-2" />}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            small
            variant="primary"
            disabled={!live || enable.isPending}
            title={live ? "Set enabled = true in inventory/fleet.toml and start SSH checks" : "Available with live data in the desktop app"}
            onClick={() => enable.mutate()}
          >
            {enable.isPending ? "Enabling…" : "Enable checks"}
          </Button>
          <FixWithAgent
            view={view}
            sendKey={`host-checks:${hostId}`}
            title={`Enable checks for ${m.displayName}`}
            buildBrief={() => hostChecksBrief(view, m, Date.now())}
          />
        </div>
      </div>
    </Callout>
  );
}

/** The connection state, with what to do from its attention item. */
function ConnectionNotice({ view, m, issue }: { view: FleetView; m: MachineView; issue?: FleetIssue }) {
  const now = useNow();
  const c = m.connection;
  const body = (text: ReactNode) => <div className="flex items-start gap-3">
    <div className="min-w-0 flex-1">
      {text}
      {issue && <ActionText action={issue.action} />}
    </div>
    {issue && <IssueButtons view={view} issue={issue} />}
  </div>;
  switch (c.kind) {
    case "stale":
      return (
        <Callout tone="warn" title={`Showing the last ${m.thisMac ? "local" : "SSH"} read, from ${timeAgo(c.checkedAt, now)}`}>
          {body(`${c.reason} Health below is not current.`)}
        </Callout>
      );
    case "offline":
      return (
        <Callout tone="warn" title="Offline on the tailnet">
          {body(`${c.lastSeen ? `Last seen ${timeAgo(c.lastSeen, now)}.` : "Not seen recently."} Runners show their last known state.`)}
        </Callout>
      );
    case "error":
      // The inventory check reports the same failure above.
      if (m.desired?.error === c.detail) return null;
      return <Callout tone="bad" title={m.thisMac ? "Couldn't read this Mac" : "Couldn't read this machine over SSH"}>{body(c.detail)}</Callout>;
    default:
      return null;
  }
}
