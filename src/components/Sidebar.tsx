import { useEffect, useRef, useState } from "react";
import type { FleetView } from "../bindings/FleetView";
import type { MachineView } from "../bindings/MachineView";
import type { OsFamily } from "../bindings/OsFamily";
import type { RunnerView } from "../bindings/RunnerView";
import { formatClock } from "../lib/format";
import { HOST_KIND_META, HOST_KINDS, hostsByKind } from "../lib/hosts";
import { ALL_OPEN, selectionId, showsAddMachine, type OpenGroups, type Selection } from "../lib/nav";
import { machineNeedsChanges, runnerNeedsChanges } from "../lib/desired";
import { busySince, hasWarning, machineDot, machineSummary, machineTooltip, runnerStatus, tailnetState } from "../lib/status";
import { movingRepos, retiringRepos } from "../lib/rollout";
import { sidebarText } from "../lib/loadBalancing";
import { LB_TEXT } from "../lib/loadBalancingText";
import { commands, emitEvent, type AppUpdate } from "../lib/tauri";
import { useUi } from "../store";
import { Icon, type IconName } from "./icons";
import { Elapsed, EmptyLine, StatusDot, TimeAgo } from "./ui";

/** `filtered` is `view` narrowed by the search query. */
export function Sidebar({ view, filtered, selection }: { view: FleetView; filtered: FleetView; selection: Selection }) {
  const expanded = useUi((s) => s.expanded);
  const stored = useUi((s) => s.open);
  const setOpen = useUi((s) => s.setOpen);
  const query = useUi((s) => s.query);
  const setQuery = useUi((s) => s.setQuery);
  const scrollRef = useRef<HTMLDivElement>(null);
  const selectedId = selectionId(selection);
  const searching = !!query.trim();
  const open = searching ? ALL_OPEN : stored;
  const fold = (group: keyof OpenGroups) => searching ? undefined : () => setOpen(group, !stored[group]);
  const orgs = view.orgs.map((o) => o.login).join(", ") || view.plan.organization?.name;
  const isSelected = (sel: Selection) => selectionId(sel) === selectedId;
  const moving = movingRepos(view.rollout).length;
  const retiring = retiringRepos(view.rollout).length;
  const byKind = hostsByKind(filtered.machines);
  const hasRunnerGroups = filtered.poolRunners.length > 0 || filtered.unmatchedRunners.length > 0;
  const showRunnersGroup = byKind.runner.length > 0 || hasRunnerGroups;
  const machineRows = (machines: MachineView[]) =>
    machines.map((m) => <MachineRows key={m.id} m={m} open={searching || expanded.has(m.id)} searching={searching} isSelected={isSelected} />);
  const nothingMatches = searching && !filtered.machines.length && !filtered.poolRunners.length && !filtered.unmatchedRunners.length && !filtered.tailnetDevices.length;

  // Scroll once per selection, when its row exists: a runner's row appears only after its machine unfolds.
  const scrolledTo = useRef<string | null>(null);
  useEffect(() => {
    if (scrolledTo.current === selectedId) return;
    const row = scrollRef.current?.querySelector(`[data-nav="${CSS.escape(selectedId)}"]`);
    if (!row) return;
    row.scrollIntoView({ block: "nearest" });
    scrolledTo.current = selectedId;
  });

  return (
    <aside aria-label="Fleet navigation" className="flex h-full w-[256px] shrink-0 flex-col border-r border-line bg-sidebar">
      <div data-tauri-drag-region="deep" className="flex h-[52px] shrink-0 items-center gap-2 pr-3 pl-[92px]">
        <span className="flex size-6 shrink-0 items-center justify-center rounded-md bg-ink text-bg shadow-sm"><Icon name="server" /></span>
        <div className="min-w-0 leading-tight">
          <div className="text-[13px] font-semibold">Runner Dashboard</div>
          <div className="mt-0.5 truncate text-[11px] text-ink-2" title={orgs}>{orgs ? `${orgs} · self-hosted` : "Self-hosted runners"}</div>
        </div>
      </div>
      <div className="px-2.5 pt-1 pb-2">
        <label className="relative block">
          <span className="sr-only">Filter machines and runners</span>
          <span className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-ink-2"><Icon name="search" /></span>
          <input
            className="input !pl-7 !pr-7 text-[13px]"
            placeholder="Filter"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => { if (e.key === "Escape") { setQuery(""); e.currentTarget.blur(); } }}
          />
        </label>
        {query && <button aria-label="Clear filter" className="float-right relative -mt-7 flex h-7 w-7 items-center justify-center text-ink-2 hover:text-ink" onClick={() => setQuery("")}><Icon name="x" size={12} /></button>}
      </div>
      <nav ref={scrollRef} className="scroll min-h-0 flex-1 px-2.5 pb-3" aria-label="Machines and runners">
        <Group label="Fleet" icon="pulse">
          <Row sel={{ kind: "overview" }} selected={isSelected({ kind: "overview" })} icon={<Icon name="grid" />} label="Fleet overview" />
          <Row sel={{ kind: "queue" }} selected={isSelected({ kind: "queue" })} icon={<Icon name="queue" />} label="Queued jobs" trailing={view.queue.jobs.length || undefined} />
          <Row sel={{ kind: "load-balancing" }} selected={isSelected({ kind: "load-balancing" })} icon={<Icon name="balance" />} label={LB_TEXT.title} trailing={sidebarText(view.broker)} />
          <Row sel={{ kind: "projects" }} selected={isSelected({ kind: "projects" })} icon={<Icon name="grid" />} label="Projects" />
          {view.rollout.length > 0 && <>
            <FoldRow icon="move" label="Rollout" count={moving + retiring} open={open.rollout} onToggle={fold("rollout")} />
            {open.rollout && <div className="tree-child">
              <Row sel={{ kind: "moving" }} selected={isSelected({ kind: "moving" })} label="Moving to central" trailing={moving} indent />
              <Row sel={{ kind: "retiring" }} selected={isSelected({ kind: "retiring" })} label="Retiring" trailing={retiring} indent />
            </div>}
          </>}
        </Group>

        {HOST_KINDS.filter((kind) => kind !== "runner").map((kind) => {
          const meta = HOST_KIND_META[kind];
          const emptyFleet = kind === "machine" && view.machines.length === 0 && !searching;
          if (byKind[kind].length === 0 && !emptyFleet) return null;
          return (
            <Group key={kind} label={meta.plural} icon={meta.icon} count={byKind[kind].length} open={open[meta.group]} onToggle={fold(meta.group)}>
              {emptyFleet && <EmptyLine>{view.plan.inventoryError ? "The inventory couldn't be loaded. The overview says why." : "Add hosts to the inventory to see them here."}</EmptyLine>}
              {machineRows(byKind[kind])}
            </Group>
          );
        })}

        {showRunnersGroup && <Group label={HOST_KIND_META.runner.plural} icon={HOST_KIND_META.runner.icon} count={byKind.runner.length || undefined} open={open.runners} onToggle={fold("runners")}>
          {machineRows(byKind.runner)}
          {byKind.runner.length > 0 && hasRunnerGroups && <div className="my-1 border-t border-line" />}
          {filtered.poolRunners.length > 0 && <>
            <FoldRow icon="layers" label="Central pools" count={filtered.poolRunners.length} open={open.pools} onToggle={fold("pools")} summary={busyText(filtered.poolRunners)} />
            {open.pools && <div className="tree-child">{filtered.poolRunners.map((r) => <RunnerRow key={r.key} r={r} label={r.place ?? r.name} isSelected={isSelected} />)}</div>}
          </>}
          {filtered.unmatchedRunners.length > 0 && <>
            <FoldRow icon="unlink" label="Not linked to a machine" count={filtered.unmatchedRunners.length} open={open.unlinked} onToggle={fold("unlinked")} />
            {open.unlinked && <div className="tree-child">{filtered.unmatchedRunners.map((r) => <RunnerRow key={r.key} r={r} isSelected={isSelected} />)}</div>}
          </>}
        </Group>}

        {showsAddMachine(filtered) && (
          <div className="mt-3 border-t border-line pt-2">
            <Row sel={{ kind: "add-machine" }} selected={isSelected({ kind: "add-machine" })} icon={<Icon name="plus" />} label="Add host" title="Tailnet devices that no inventory host names" trailing={filtered.tailnetDevices.length} muted />
          </div>
        )}

        {nothingMatches && <EmptyLine>No hosts or runners match “{query}”.</EmptyLine>}
      </nav>
      <Footer view={view} />
    </aside>
  );
}

const OS_ICON: Record<OsFamily, IconName> = { macos: "apple", linux: "linux", windows: "windows", other: "machine" };

function busyText(runners: RunnerView[]): string | undefined {
  const busy = runners.filter((r) => runnerStatus(r).tone === "busy").length;
  return busy ? `${busy} working` : undefined;
}

/** A labelled sidebar group. With `onToggle` its label folds the group. */
function Group({ label, icon, count, open = true, onToggle, children }: {
  label: string; icon: IconName; count?: number; open?: boolean; onToggle?: () => void; children: React.ReactNode;
}) {
  const content = <>
    <Icon name={icon} size={12} />
    <span className="truncate">{label}</span>
    {count !== undefined && <span className="ml-auto font-normal tabular">{count}</span>}
    {onToggle && <span className={`text-ink-3 transition-transform ${count === undefined ? "ml-auto" : ""}`} style={{ transform: open ? "rotate(90deg)" : undefined }}><Icon name="chevron" size={11} /></span>}
  </>;
  const className = "flex h-7 w-full items-center gap-1.5 rounded-md px-2 text-left text-[11px] font-semibold tracking-[0.04em] text-ink-2 uppercase";
  return (
    <section className="mt-3 first:mt-0" aria-label={label}>
      {onToggle
        ? <button type="button" onClick={onToggle} aria-expanded={open} className={`${className} hover:text-ink`}>{content}</button>
        : <div className={className}>{content}</div>}
      {open && <div className="space-y-px">{children}</div>}
    </section>
  );
}

/** A row that only folds what's under it: it has no page of its own. */
function FoldRow({ icon, label, count, summary, open, onToggle }: {
  icon: IconName; label: string; count: number; summary?: string; open: boolean; onToggle?: () => void;
}) {
  return (
    <button type="button" onClick={onToggle} aria-expanded={open} disabled={!onToggle}
      className="flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-[13px] hover:bg-hover disabled:hover:bg-transparent">
      <span className="flex size-4 shrink-0 items-center justify-center text-ink-2"><Icon name={icon} /></span>
      <span className="min-w-0 flex-1 truncate">{label}</span>
      {summary && <span className="shrink-0 text-[11px] text-accent">{summary}</span>}
      <span className="shrink-0 text-[11px] text-ink-2 tabular">{count}</span>
      <Chevron open={open} />
    </button>
  );
}

function Chevron({ open }: { open: boolean }) {
  return <span className="flex w-3 shrink-0 justify-center text-ink-3 transition-transform" style={{ transform: open ? "rotate(90deg)" : undefined }}><Icon name="chevron" size={11} /></span>;
}

function MachineRows({ m, open, searching, isSelected }: { m: MachineView; open: boolean; searching: boolean; isSelected: (sel: Selection) => boolean }) {
  const toggle = useUi((s) => s.toggleExpanded);
  const dot = machineDot(m);
  const sel: Selection = { kind: "machine", id: m.id };
  return (
    <div>
      <Row
        sel={sel}
        selected={isSelected(sel)}
        icon={<span className="relative flex">
          <Icon name={OS_ICON[m.os ?? "other"]} />
          <span className="absolute -right-1 -bottom-0.5"><StatusDot tone={dot.tone} hollow={dot.hollow} size={6} /></span>
        </span>}
        label={m.displayName}
        title={machineTooltip(m)}
        trailing={machineSummary(m)}
        warn={machineNeedsChanges(m)}
        disclosure={m.runners.length ? { open, onToggle: () => { if (!searching) toggle(m.id); } } : undefined}
      />
      {open && m.runners.length > 0 && <div className="tree-child">{m.runners.map((r) => <RunnerRow key={r.key} r={r} isSelected={isSelected} />)}</div>}
    </div>
  );
}

function RunnerRow({ r, label = r.name, isSelected }: { r: RunnerView; label?: string; isSelected: (sel: Selection) => boolean }) {
  const status = runnerStatus(r);
  const since = busySince(r);
  const sel: Selection = { kind: "runner", key: r.key };
  return (
    <Row
      sel={sel}
      selected={isSelected(sel)}
      icon={<StatusDot tone={status.tone} hollow={status.hollow} size={6} />}
      label={label}
      indent
      warn={hasWarning(r) || runnerNeedsChanges(r)}
      title={`${r.name}: ${status.label}${status.hollow ? " (last known state)" : ""}`}
      trailing={since
        ? <span className="text-accent" title={`Working since ${formatClock(since)}`}><Elapsed since={since} /></span>
        : status.tone === "busy" ? <span className="text-accent">{status.label}</span> : <span className="sr-only">{status.label}</span>}
    />
  );
}

function Row({ sel, selected, icon, label, trailing, indent, warn, disclosure, title, muted }: {
  sel: Selection; selected: boolean; icon?: React.ReactNode; label: string; trailing?: React.ReactNode; indent?: boolean; warn?: boolean;
  disclosure?: { open: boolean; onToggle: () => void }; title?: string; muted?: boolean;
}) {
  const select = useUi((s) => s.select);
  return (
    <div className={`group flex items-center rounded-md ${indent ? "ml-[22px] h-6" : "h-7"} ${selected ? "bg-selected shadow-[inset_0_0_0_1px_var(--border)]" : "hover:bg-hover"}`}>
      <button data-nav={selectionId(sel)} type="button" title={title} aria-current={selected ? "page" : undefined} onClick={() => select(sel)}
        className={`flex h-full min-w-0 flex-1 items-center gap-2 pl-2 text-left ${disclosure ? "pr-1" : "pr-2"} ${selected ? "font-medium" : ""} ${muted && !selected ? "text-ink-2" : ""}`}>
        {icon && <span className={`flex size-4 shrink-0 items-center justify-center ${selected ? "text-ink" : "text-ink-2"}`}>{icon}</span>}
        <span className={`min-w-0 flex-1 truncate ${indent ? "text-[12px]" : "text-[13px]"}`}>{label}</span>
        {warn && <span className="text-warn" title="Needs attention"><Icon name="alert" size={12} /></span>}
        {trailing != null && <span className="shrink-0 text-[11px] text-ink-2 tabular">{trailing}</span>}
      </button>
      {disclosure && <button type="button" aria-label={`${disclosure.open ? "Collapse" : "Expand"} ${label}`} aria-expanded={disclosure.open} onClick={disclosure.onToggle}
        className={`flex h-full w-6 shrink-0 items-center justify-center rounded-md text-ink-3 hover:text-ink focus-visible:opacity-100 group-hover:opacity-100 ${disclosure.open ? "" : "opacity-0"}`}>
        <Chevron open={disclosure.open} />
      </button>}
    </div>
  );
}

function Footer({ view }: { view: FleetView }) {
  const checked = view.orgs.map((o) => o.runnersAsOf).filter((t): t is string => !!t).sort()[0];
  const problem = view.orgs.some((o) => o.error) || !view.tailnet.available || !view.orgs.length;
  const text = view.source === "demo" ? "Demo · fictional machines"
    : !view.tailnet.available ? tailnetState(view.tailnet).text
    : checked ? <>GitHub checked <TimeAgo iso={checked} /></>
    : view.orgs.length ? "Waiting for GitHub" : "No GitHub org · using last check";
  return (
    <div className="flex h-9 shrink-0 items-center gap-2 border-t border-line px-3.5 text-[11px] text-ink-2">
      <StatusDot tone={problem ? "warn" : "ok"} size={6} />
      <span className="min-w-0 flex-1 truncate" title={typeof text === "string" ? text : undefined}>{text}</span>
      <UpdateButton />
      <button type="button" aria-label="Settings" title="Settings (⌘,)" onClick={() => emitEvent("open-settings")} className="flex size-6 shrink-0 items-center justify-center rounded-md hover:bg-hover"><Icon name="settings" /></button>
    </div>
  );
}

const UPDATE_CHECK_MS = 60 * 60 * 1000;

/** Shown only when main has a commit this build doesn't. */
function UpdateButton() {
  const [update, setUpdate] = useState<AppUpdate | null>(null);
  const [installing, setInstalling] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const check = () => commands.checkAppUpdate().then(setUpdate, (e) => console.error("Couldn't check for an update", e));
    check();
    const timer = setInterval(check, UPDATE_CHECK_MS);
    return () => clearInterval(timer);
  }, []);

  if (update?.state !== "available") return null;
  const install = async () => {
    setInstalling(true);
    setError(null);
    try {
      await commands.installAppUpdate();
      setUpdate(await commands.checkAppUpdate());
    } catch (e) {
      setError(String(e));
    } finally {
      setInstalling(false);
    }
  };
  const title = installing
    ? "Building the new version. This takes a few minutes. The app closes and opens again when it's ready."
    : error ?? `A newer version is on main (${update.latest.slice(0, 12)}). This build is ${update.current}. Update installs it and opens the app again.`;
  return (
    <button
      type="button"
      onClick={install}
      disabled={installing}
      title={title}
      className={`flex h-6 shrink-0 items-center rounded-md px-2 text-[11px] font-medium whitespace-nowrap disabled:opacity-60 ${
        error ? "border border-bad/30 text-bad hover:bg-bad/10" : "bg-accent text-white hover:brightness-110"
      }`}
    >
      {installing ? "Updating…" : error ? "Update failed · retry" : "Update"}
    </button>
  );
}
