import type { FleetView } from "../bindings/FleetView";
import type { MachineView } from "../bindings/MachineView";
import type { RunnerView } from "../bindings/RunnerView";
import { HOST_KIND_META, HOST_KINDS, hostsByKind } from "./hosts";

/** What the detail pane shows. Keys are stable across refreshes. */
export type Selection =
  | { kind: "overview" }
  | { kind: "runners" }
  | { kind: "queue" }
  | { kind: "load-balancing" }
  | { kind: "projects" }
  | { kind: "moving" }
  | { kind: "retiring" }
  | { kind: "machine"; id: string }
  | { kind: "runner"; key: string }
  | { kind: "add-machine" };

export function selectionId(s: Selection): string {
  switch (s.kind) {
    case "overview":
    case "runners":
    case "queue":
    case "load-balancing":
    case "projects":
    case "moving":
    case "retiring":
    case "add-machine":
      return s.kind;
    case "machine":
      return `machine:${s.id}`;
    case "runner":
      return `runner:${s.key}`;
  }
}

interface NavItem {
  selection: Selection;
  /** Machine id for runner rows (keyboard ← goes to the parent). */
  parent?: string;
}

/** Which collapsible sidebar groups are open. */
export interface OpenGroups {
  /** The Moving to central and Retiring pages. */
  rollout: boolean;
  /** Hosts of kind `machine`: physical computers. */
  machines: boolean;
  /** Hosts of kind `node`: servers that host VMs. */
  nodes: boolean;
  /** Hosts of kind `vps`. */
  vps: boolean;
  /** Hosts of kind `storage`. */
  storage: boolean;
  /** Runner VMs, then the central pools and the unlinked runners. */
  runners: boolean;
  /** Runners GitHub lists that aren't on any machine. */
  unlinked: boolean;
  /** Runners in a runner-up pool place. */
  pools: boolean;
}

/** Every group open, as a search shows them. */
export const ALL_OPEN: OpenGroups = { rollout: true, machines: true, nodes: true, vps: true, storage: true, runners: true, unlinked: true, pools: true };

export function findMachine(view: FleetView, id: string | null): MachineView | undefined {
  return id ? view.machines.find((m) => m.id === id) : undefined;
}

/** Every runner: those on machines, those in pool places, then those not linked to either. */
export function allRunners(view: FleetView): RunnerView[] {
  return [...view.machines.flatMap((m) => m.runners), ...view.poolRunners, ...view.unmatchedRunners];
}

export function findRunner(view: FleetView, key: string): RunnerView | undefined {
  return allRunners(view).find((r) => r.key === key);
}

/** Filter only the navigation tree; the detail pane keeps the complete live view. */
export function filterNavView(view: FleetView, query: string): FleetView {
  const q = query.trim().toLowerCase();
  if (!q) return view;
  const matches = (values: (string | null | undefined)[]) => values.some((v) => v?.toLowerCase().includes(q));
  const machineMatches = (m: MachineView) =>
    matches([m.displayName, m.description, m.host, m.desired?.host.id, m.tailnet?.hostname, m.tailnet?.dnsName, m.kind, HOST_KIND_META[m.kind].singular, HOST_KIND_META[m.kind].plural]);
  const runnerMatches = (r: RunnerView) => matches([r.name, r.org, ...r.github?.labels ?? [], ...r.desired?.desiredLabels ?? [], r.currentJob?.repo, r.currentJob?.name]);
  return {
    ...view,
    machines: view.machines.flatMap((m) => {
      if (machineMatches(m)) return [m];
      const runners = m.runners.filter(runnerMatches);
      return runners.length ? [{ ...m, runners }] : [];
    }),
    poolRunners: view.poolRunners.filter((r) => runnerMatches(r) || matches([r.place])),
    unmatchedRunners: view.unmatchedRunners.filter(runnerMatches),
    tailnetDevices: view.tailnetDevices.filter((d) => matches([d.name])),
  };
}

/**
 * Add host shows while it offers devices. With a loaded inventory it also shows after a failed
 * Tailscale poll, or when Tailscale reports MagicDNS off, so it can say why it offers none.
 */
export function showsAddMachine(view: FleetView): boolean {
  if (view.tailnetDevices.length > 0) return true;
  if (view.plan.organization === null) return false;
  return view.tailnet.error !== null || (view.tailnet.available && !view.tailnet.magicDns);
}

/**
 * Sidebar rows in visual order, honoring collapsed machines and groups: each host kind's group in
 * `HOST_KINDS` order, the central pools and unlinked runners inside the Runners group after the
 * runner VMs, then Add host.
 */
export function flattenNav(view: FleetView, collapsed: ReadonlySet<string>, open: OpenGroups): NavItem[] {
  const items: NavItem[] = (["overview", "load-balancing", "projects", "runners", "queue"] as const).map((kind) => ({ selection: { kind } }));
  if (view.rollout.length > 0 && open.rollout) items.push({ selection: { kind: "moving" } }, { selection: { kind: "retiring" } });
  const byKind = hostsByKind(view.machines);
  for (const kind of HOST_KINDS) {
    if (!open[HOST_KIND_META[kind].group]) continue;
    for (const m of byKind[kind]) {
      items.push({ selection: { kind: "machine", id: m.id } });
      if (!collapsed.has(m.id)) {
        for (const r of m.runners) items.push({ selection: { kind: "runner", key: r.key }, parent: m.id });
      }
    }
  }
  if (open.runners) {
    const runners = [...(open.pools ? view.poolRunners : []), ...(open.unlinked ? view.unmatchedRunners : [])];
    for (const r of runners) items.push({ selection: { kind: "runner", key: r.key } });
  }
  if (showsAddMachine(view)) items.push({ selection: { kind: "add-machine" } });
  return items;
}

export function moveSelection(items: NavItem[], current: Selection, delta: 1 | -1): Selection {
  if (items.length === 0) return current;
  const id = selectionId(current);
  const idx = items.findIndex((i) => selectionId(i.selection) === id);
  if (idx === -1) return items[0].selection;
  const next = Math.min(items.length - 1, Math.max(0, idx + delta));
  return items[next].selection;
}

/** If the selected thing disappeared (a machine removed from the inventory), fall back sensibly. */
export function reconcileSelection(view: FleetView, s: Selection): Selection {
  switch (s.kind) {
    case "machine":
      return findMachine(view, s.id) ? s : { kind: "overview" };
    case "runner":
      return findRunner(view, s.key) ? s : { kind: "overview" };
    case "add-machine":
      return showsAddMachine(view) ? s : { kind: "overview" };
    case "moving":
    case "retiring":
      return view.rollout.length > 0 ? s : { kind: "overview" };
    default:
      return s;
  }
}

/** True when the focused element uses arrow keys itself: a text field, or a list that scrolls, such as a job board column. */
export function keepsArrowKeys(target: EventTarget | null): boolean {
  return target !== null && "closest" in target && (target as Element).closest("input, textarea, [data-arrow-scroll]") !== null;
}
