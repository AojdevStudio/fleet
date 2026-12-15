import type { FleetHostKind } from "../bindings/FleetHostKind";
import type { FleetSummary } from "../bindings/FleetSummary";
import type { MachineView } from "../bindings/MachineView";
import type { IconName } from "../components/icons";
import { plural } from "./format";

/** The sidebar group each kind's hosts sit in. Runner VMs share the Runners group with pools and unlinked runners. */
export type HostGroup = "machines" | "nodes" | "vps" | "storage" | "runners";

export interface HostKindMeta {
  singular: string;
  plural: string;
  group: HostGroup;
  icon: IconName;
  /** The first column's heading in the overview table. */
  columnLabel: string;
  /** The overview section's title. */
  overviewTitle: string;
  count: (n: number) => string;
}

/** Kinds in the order the sidebar and the overview show them. */
export const HOST_KINDS = ["machine", "node", "vps", "storage", "runner"] as const satisfies readonly FleetHostKind[];

/** The one table of what each host kind is called, where it sits and how it counts. */
export const HOST_KIND_META: Record<FleetHostKind, HostKindMeta> = {
  machine: { singular: "Machine", plural: "Machines", group: "machines", icon: "machine", columnLabel: "Machine", overviewTitle: "Machines", count: (n) => plural(n, "machine") },
  node: { singular: "Node", plural: "Nodes", group: "nodes", icon: "server", columnLabel: "Node", overviewTitle: "Nodes", count: (n) => plural(n, "node") },
  vps: { singular: "VPS", plural: "VPS", group: "vps", icon: "vps", columnLabel: "VPS", overviewTitle: "VPS", count: (n) => `${n} VPS` },
  storage: { singular: "Storage", plural: "Storage", group: "storage", icon: "storage", columnLabel: "Storage", overviewTitle: "Storage", count: (n) => `${n} storage` },
  runner: { singular: "Runner", plural: "Runners", group: "runners", icon: "runner", columnLabel: "Runner VM", overviewTitle: "Runner VMs", count: (n) => plural(n, "runner VM") },
};

/** Hosts split by kind, each list in the order given. */
export function hostsByKind(machines: MachineView[]): Record<FleetHostKind, MachineView[]> {
  const byKind: Record<FleetHostKind, MachineView[]> = { machine: [], node: [], vps: [], storage: [], runner: [] };
  for (const m of machines) byKind[m.kind].push(m);
  return byKind;
}

/** "6 machines, 1 node, 1 VPS, 11 CI runners": each kind the fleet has, then its runners. */
export function fleetCountSummary(s: FleetSummary): string {
  const kinds = HOST_KINDS.filter((k) => s.hostsByKind[k] > 0).map((k) => HOST_KIND_META[k].count(s.hostsByKind[k]));
  const hosts = kinds.length ? kinds : [HOST_KIND_META.machine.count(0)];
  return [...hosts, plural(s.runners, s.hostsByKind.runner > 0 ? "CI runner" : "runner")].join(", ");
}
