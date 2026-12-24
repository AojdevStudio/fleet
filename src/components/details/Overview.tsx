import { useQuery } from "@tanstack/react-query";
import type { ReactNode } from "react";
import type { FleetChecks } from "../../bindings/FleetChecks";
import type { FleetView } from "../../bindings/FleetView";
import type { MachineView } from "../../bindings/MachineView";
import type { OsFamily } from "../../bindings/OsFamily";
import { useNow } from "../../hooks";
import { checksSummary, machineCards, shownCheck, type MachineCard, type ShownCheck } from "../../lib/checks";
import { formatPercent, formatUptime, plural, timeAgo } from "../../lib/format";
import { diskUsedFraction, memoryUsedFraction, primaryDisk } from "../../lib/health";
import { boardModel, environmentMachines, shownBoard } from "../../lib/loadBalancing";
import { eventStyle, monitoringMachine } from "../../lib/monitoring";
import { allRunners, type Selection } from "../../lib/nav";
import { projectGroups } from "../../lib/projects";
import { activityCounts } from "../../lib/status";
import { commands } from "../../lib/tauri";
import { useUi } from "../../store";
import { Button, Callout, ErrorText, Meter, StatusDot } from "../ui";
import { readFor, useProjectsRead } from "./Projects";
import { InventoryProblem } from "./shared";
import { needsWelcome, Welcome } from "./Welcome";

/** The home page: what the backend knows about each machine, and how old that is. */
export function Overview({ view }: { view: FleetView }) {
  const now = useNow();
  const select = useUi((s) => s.select);
  // One local file, so reading it again every minute asks no machine. The settings number keeps
  // demo results off live machines.
  const checks = useQuery({ queryKey: ["checks", view.settingsRevision], queryFn: () => readFor(view.settingsRevision, commands.readChecks), refetchInterval: 60_000, retry: false });
  const saved = checks.data;
  const answers = saved?.state === "read" ? saved.machines : [];
  if (needsWelcome(view) && answers.length === 0) return <Welcome view={view} />;

  const cards = machineCards(view.machines, answers);
  // Machines the last check didn't cover wait below the rest, unless it covered none.
  const covered = cards.filter((c) => c.checks);
  const uncovered = covered.length > 0 ? cards.filter((c) => !c.checks) : [];
  const findings = view.summary.attention;
  return (
    <div className="@container" data-page="overview">
      <header>
        <p className="text-[11px] font-medium tracking-[0.02em] text-ink-2">Overview</p>
        <div className="mt-0.5 flex items-center justify-between gap-4">
          <h1 className="text-[22px] font-bold tracking-tight">Fleet overview</h1>
          <Button small disabled={checks.isFetching} onClick={() => void checks.refetch()} title="Reads the saved check results again. It asks no machine. Fleet's own sources update by themselves.">
            {checks.isFetching ? "Reading…" : "Refresh"}
          </Button>
        </div>
        <p className="mt-1 text-[12.5px] text-ink-2 tabular" data-summary>
          {checks.isPending ? "Reading the saved check results…" : checksSummary(cards, now)}
          {saved?.state === "read" && <> · <span title={new Date(saved.at).toLocaleString()}>checked {timeAgo(saved.at, now)}</span></>}
        </p>
      </header>
      <InventoryProblem view={view} />
      <SavedAnswerNotice saved={saved} error={checks.error} />
      {findings > 0 && (
        <p className="mt-3 text-[12.5px] text-ink-2">
          <TextButton onClick={() => select({ kind: "runners" })}>{plural(findings, "finding")} on the runner overview</TextButton>
        </p>
      )}

      {!checks.isPending && <Grid label="Machines">
        {(covered.length > 0 ? covered : cards).map((card) => <MachineTile key={card.key} card={card} now={now} />)}
      </Grid>}
      <Grid label="Fleet">
        <Placement view={view} now={now} />
        <Runners view={view} />
        <Activity view={view} now={now} />
        <Projects view={view} now={now} />
      </Grid>
      {uncovered.length > 0 && <>
        <p className="mt-7 text-[12.5px] text-ink-2">The last check didn't cover {plural(uncovered.length, "machine")}:</p>
        <Grid label="Machines without a check">
          {uncovered.map((card) => <MachineTile key={card.key} card={card} now={now} />)}
        </Grid>
      </>}
    </div>
  );
}

function SavedAnswerNotice({ saved, error }: { saved: FleetChecks | undefined; error: unknown }) {
  if (error) {
    return <Callout tone="bad" title="The saved check results can't be read">
      {String(error).replace(/^Error: /, "")}{saved?.state === "read" && " The results below are from the last read that worked."}
    </Callout>;
  }
  if (saved?.state !== "missing") return null;
  return (
    <Callout tone="warn" title="No health or drift results are saved yet">
      Run the read checks, then save their JSON answer as <span className="break-all font-mono text-[12px]">{saved.path}</span>. Fleet never starts them by itself.
    </Callout>
  );
}

function Grid({ label, children }: { label: string; children: ReactNode }) {
  return <section aria-label={label} className="mt-[14px] grid grid-cols-1 gap-[14px] first-of-type:mt-5 @min-[540px]:grid-cols-2">{children}</section>;
}

function Tile({ title, status, footer, children, ...rest }: { title: ReactNode; status?: ReactNode; footer?: ReactNode; children: ReactNode; "data-machine"?: string; "data-tile"?: string }) {
  return (
    <article {...rest} className="panel flex min-w-0 flex-col px-4 pt-3.5 pb-2.5">
      <div className="flex min-w-0 items-center justify-between gap-3">
        <h2 className="min-w-0 truncate text-[13.5px] font-semibold">{title}</h2>
        {status}
      </div>
      <div className="flex-1">{children}</div>
      {footer && <div className="mt-3 flex min-w-0 flex-wrap justify-between gap-x-3 gap-y-0.5 border-t border-line pt-2 text-[11.5px] text-ink-2 tabular">{footer}</div>}
    </article>
  );
}

function TextButton({ onClick, children }: { onClick: () => void; children: ReactNode }) {
  return <button type="button" onClick={onClick} className="text-left text-accent hover:underline">{children}</button>;
}

function Status({ check }: { check: ShownCheck }) {
  return (
    <span className="flex shrink-0 items-center gap-1.5 text-[12px] font-medium" data-state={check.state}>
      <StatusDot tone={check.tone} hollow={check.hollow} size={7} />
      {check.label}
    </span>
  );
}

const OS_NAMES: Record<OsFamily, string> = { macos: "macOS", linux: "Linux", windows: "Windows", other: "Other system" };

function MachineTile({ card, now }: { card: MachineCard; now: number }) {
  const select = useUi((s) => s.select);
  const { machine: m, checks } = card;
  const health = shownCheck("health", checks?.health ?? null, now);
  const config = shownCheck("config", checks?.config ?? null, now);
  const checkedAt = checks?.health?.at ?? checks?.config?.at;
  const facts = m && [m.osVersion ?? (m.os ? OS_NAMES[m.os] : "System not read"), m.health?.uptimeSecs != null && `up ${formatUptime(m.health.uptimeSecs)}`].filter(Boolean).join(" · ");
  return (
    <Tile
      data-machine={card.name}
      title={m ? <button type="button" className="max-w-full truncate hover:underline" onClick={() => select({ kind: "machine", id: m.id })}>{card.name}</button> : card.name}
      status={<Status check={health} />}
      footer={<>
        <span>{m ? lastSeen(m, now) : "Not in Fleet's inventory"}</span>
        <span>{checkedAt ? `As of ${timeAgo(checkedAt, now)}` : "No saved check"}</span>
      </>}
    >
      <p className="mt-0.5 truncate text-[12px] text-ink-2">{facts ?? "Fleet reads no usage for this machine"}</p>
      <Reason text={health.reason} />
      {m && <Usage m={m} now={now} />}
      <div className="mt-3 flex items-center justify-between gap-3 text-[12px]">
        <span className="text-ink-2">Configuration</span>
        <Status check={config} />
      </div>
      {/* The same reason for both checks, such as a machine that refused, reads once. */}
      {config.reason !== health.reason && <Reason text={config.reason} />}
    </Tile>
  );
}

function Reason({ text }: { text: string | null }) {
  return text && <p className="mt-1 line-clamp-3 break-words text-[12px] selectable" title={text}>{text}</p>;
}

/** When Fleet last had contact, from its own polls. The saved checks have their own time. */
function lastSeen(m: MachineView, now: number): string {
  const c = m.connection;
  switch (c.kind) {
    case "connected":
    case "stale":
      return `Last seen ${timeAgo(c.checkedAt, now)}`;
    case "offline":
      return c.lastSeen ? `Offline, last seen ${timeAgo(c.lastSeen, now)}` : "Offline";
    case "error":
      return "Fleet couldn't connect";
    case "pending":
      return "Not read yet";
    case "disabled":
      return "Checks are off in the inventory";
  }
}

function Usage({ m, now }: { m: MachineView; now: number }) {
  const h = m.health;
  if (!h) return <p className="mt-3 text-[12px] text-ink-2">No usage read yet</p>;
  const rows: [string, number | null][] = [
    ["CPU", h.cpuPercent === null ? null : h.cpuPercent / 100],
    ["Memory", memoryUsedFraction(h)],
    ["Disk", diskUsedFraction(primaryDisk(h))],
  ];
  return (
    <div className="mt-3">
      <dl className="space-y-1.5 text-[12px]">
        {rows.map(([label, fraction]) => (
          <div key={label} className="grid grid-cols-[56px_minmax(0,1fr)_60px] items-center gap-2">
            <dt className="text-ink-2">{label}</dt>
            <dd className="contents">
              {fraction === null ? <span /> : <Meter plain fraction={fraction} stale={h.stale} />}
              <span className="text-right text-ink-2 tabular">{fraction === null ? "Not read" : formatPercent(fraction * 100)}</span>
            </dd>
          </div>
        ))}
      </dl>
      {h.stale && <p className="mt-1.5 text-[11.5px] text-warn">Old usage, read {timeAgo(h.asOf, now)}</p>}
    </div>
  );
}

function Bar({ label, used, limit, text, stale }: { label: string; used: number; limit: number; text: string; stale?: boolean }) {
  return (
    <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] items-center gap-2 text-[12px]">
      <span className="truncate" title={label}>{label}</span>
      <Meter plain fraction={limit > 0 ? used / limit : 0} stale={stale} />
      <span className="text-ink-2 tabular">{text}</span>
    </div>
  );
}

function Note({ children }: { children: ReactNode }) {
  return <p className="mt-2 text-[12px] text-ink-2">{children}</p>;
}

function Placement({ view, now }: { view: FleetView; now: number }) {
  const { broker } = view;
  const shown = shownBoard(broker);
  const model = shown && boardModel(shown, environmentMachines(view.machines));
  const status: Record<typeof broker.state, Omit<ShownCheck, "state" | "reason">> = {
    notConfigured: { label: "Not set up", tone: "muted", hollow: true },
    checking: { label: "Checking", tone: "muted", hollow: true },
    current: { label: "Current", tone: "ok", hollow: false },
    failed: { label: "Can't read", tone: "bad", hollow: true },
  };
  const { label, tone, hollow } = status[broker.state];
  return (
    <Tile
      data-tile="placement"
      title="T3 thread placement"
      status={<span className="flex shrink-0 items-center gap-1.5 text-[12px] font-medium"><StatusDot tone={tone} hollow={hollow} size={7} />{label}</span>}
      footer={<><OpenPage to={{ kind: "load-balancing" }}>Load balancing</OpenPage>{model && <span>{model.stale ? "Old board, read" : "Read"} {timeAgo(model.readAt, now)}</span>}</>}
    >
      {broker.state === "notConfigured" && <Note>No Fleet service address is set, so placement is unknown.</Note>}
      {broker.state === "checking" && <Note>The first read hasn't finished.</Note>}
      {broker.state === "failed" && <Note>{broker.error}</Note>}
      {model && <>
        <Note>{model.totals.held} held · {model.totals.waiting} waiting</Note>
        <div className="mt-2.5 space-y-1.5">
          {model.shared.map((h) => <Bar key={h.host} label={h.host} used={h.held} limit={h.limit} text={`${h.held} of ${h.limit}`} stale={model.stale} />)}
        </div>
        {model.shared.length === 0 && <Note>The service's policy names no machine.</Note>}
      </>}
    </Tile>
  );
}

function Runners({ view }: { view: FleetView }) {
  const runners = allRunners(view);
  const { busy, idle, offline } = activityCounts(runners);
  const unclear = runners.length - busy - idle - offline;
  // An unread queue is empty too, so a count needs a read. Without a GitHub account nobody reads one.
  const queued = !view.queue.asOf ? "Queue not read" : view.queue.complete ? plural(view.summary.queuedJobs, "queued job") : `${view.summary.queuedJobs}+ queued, not fully read`;
  const failed = view.orgs.some((o) => o.runnersError !== null);
  const read = view.orgs.length > 0 && view.orgs.every((o) => o.runnersAsOf !== null);
  return (
    <Tile
      data-tile="runners"
      title="CI runner capacity"
      status={<span className="text-[12px] text-ink-2 tabular">{plural(runners.length, "runner")}</span>}
      footer={<><OpenPage to={{ kind: "runners" }}>Runner overview</OpenPage><OpenPage to={{ kind: "queue" }}>{queued}</OpenPage></>}
    >
      {failed && <p className="mt-2 text-[12px] text-warn">The latest GitHub read failed, so these counts can be old.</p>}
      {!failed && !read && <Note>GitHub's runner list hasn't been read yet.</Note>}
      {runners.length > 0
        ? <div className="mt-2.5 space-y-1.5">
          <Bar label="Working" used={busy} limit={runners.length} text={String(busy)} />
          <Bar label="Idle" used={idle} limit={runners.length} text={String(idle)} />
          <Bar label="Offline" used={offline} limit={runners.length} text={String(offline)} />
          {unclear > 0 && <Bar label="Unknown" used={unclear} limit={runners.length} text={String(unclear)} />}
        </div>
        : <Note>No runner is known.</Note>}
    </Tile>
  );
}

function Activity({ view, now }: { view: FleetView; now: number }) {
  const events = view.monitoring.events.slice(0, 5);
  return (
    <Tile data-tile="activity" title="Recent activity" footer={<><OpenPage to={{ kind: "runners" }}>Event history</OpenPage><span>Seen while the app runs</span></>}>
      {view.monitoring.storageError && <p className="mt-2 text-[12px] text-warn">History isn't being saved: {view.monitoring.storageError}</p>}
      {events.length === 0 && <Note>No events yet.</Note>}
      <ul className="mt-2 space-y-1.5">
        {events.map((e) => (
          <li key={e.id} className="flex items-center gap-2 text-[12px]" title={e.detail}>
            <StatusDot tone={eventStyle[e.kind].tone} size={6} />
            <span className="min-w-0 flex-1 truncate">{eventStyle[e.kind].label} <span className="text-ink-2">{monitoringMachine(view, e.machineKey)?.displayName ?? e.machineName}</span></span>
            <time dateTime={e.at} className="shrink-0 text-ink-2 tabular">{timeAgo(e.at, now)}</time>
          </li>
        ))}
      </ul>
    </Tile>
  );
}

/** Shows the Projects page's last read. A read signs in to every approved machine, so only a click starts one. */
function Projects({ view, now }: { view: FleetView; now: number }) {
  const read = useProjectsRead(view.settingsRevision, false);
  const shown = read.data;
  const groups = shown?.state === "read" ? projectGroups(shown.rows) : [];
  return (
    <Tile
      data-tile="projects"
      title="Approved projects"
      status={<Button small variant="ghost" disabled={read.isFetching} onClick={() => void read.refetch()} title="Signs in to each approved machine. Changes nothing.">{read.isFetching ? "Checking…" : "Check"}</Button>}
      footer={<><OpenPage to={{ kind: "projects" }}>Projects</OpenPage>{shown?.state === "read" && <span>Checked {timeAgo(shown.readAt, now)}</span>}</>}
    >
      {read.error && <ErrorText error={read.error} className="mt-2" />}
      {read.error && shown?.state === "read" && <Note>The results below are from the last check that worked.</Note>}
      {!shown && !read.error && <Note>Not checked since the app opened, so readiness is unknown.</Note>}
      {shown?.state === "notSetUp" && !read.error && <Note>No projects are approved yet.</Note>}
      {shown?.state === "read" && groups.length === 0 && <Note>The approval file lists no project on any machine.</Note>}
      <div className="mt-2 space-y-1.5">
        {groups.map((g) => <Bar key={g.repository} label={g.repository.replace(/^github\.com\//, "")} used={g.ready} limit={g.rows.length} text={`${g.ready} of ${g.rows.length} ready`} />)}
      </div>
    </Tile>
  );
}

function OpenPage({ to, children }: { to: Selection; children: ReactNode }) {
  const select = useUi((s) => s.select);
  return <button type="button" className="hover:text-ink hover:underline" onClick={() => select(to)}>{children}</button>;
}
