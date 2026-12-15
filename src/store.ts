import { create } from "zustand";
import type { OpenGroups, Selection } from "./lib/nav";

/** UI-only state. Server data lives in TanStack Query. */
interface UiStore {
  selection: Selection;
  query: string;
  setQuery: (query: string) => void;
  /** Machines whose runners show in the sidebar. Machines start folded. */
  expanded: Set<string>;
  /** Collapsible sidebar groups. */
  open: OpenGroups;
  select: (s: Selection) => void;
  toggleExpanded: (machineId: string, expand?: boolean) => void;
  setOpen: (group: keyof OpenGroups, open: boolean) => void;
}

const EXPANDED_KEY = "rd.expanded";
const OPEN_KEY = "rd.groups";
const DEFAULT_OPEN: OpenGroups = { rollout: false, machines: true, nodes: true, vps: true, storage: true, runners: true, unlinked: false, pools: false };

function load<T>(key: string, fallback: T, parse: (raw: unknown) => T): T {
  try {
    const raw = localStorage.getItem(key);
    return raw === null ? fallback : parse(JSON.parse(raw));
  } catch {
    return fallback;
  }
}

/** Only true or false for a known group counts. Anything else keeps that group's default. */
function parseOpen(raw: unknown): OpenGroups {
  const stored = typeof raw === "object" && raw !== null ? (raw as Record<string, unknown>) : {};
  const pick = (key: keyof OpenGroups) => (typeof stored[key] === "boolean" ? stored[key] : DEFAULT_OPEN[key]);
  return {
    rollout: pick("rollout"),
    machines: pick("machines"),
    nodes: pick("nodes"),
    vps: pick("vps"),
    storage: pick("storage"),
    runners: pick("runners"),
    unlinked: pick("unlinked"),
    pools: pick("pools"),
  };
}

function save(key: string, value: unknown) {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Non-essential: the sidebar opens at its defaults next time.
  }
}

export const useUi = create<UiStore>((set, get) => ({
  selection: { kind: "overview" },
  query: "",
  setQuery: (query) => set({ query }),
  expanded: load(EXPANDED_KEY, new Set<string>(), (raw) => new Set(Array.isArray(raw) ? raw.filter((id) => typeof id === "string") : [])),
  open: load(OPEN_KEY, DEFAULT_OPEN, parseOpen),
  select: (selection) => set({ selection }),
  toggleExpanded: (id, expand) => {
    const next = new Set(get().expanded);
    if (expand ?? !next.has(id)) next.add(id);
    else next.delete(id);
    save(EXPANDED_KEY, [...next]);
    set({ expanded: next });
  },
  setOpen: (group, open) => {
    const next = { ...get().open, [group]: open };
    save(OPEN_KEY, next);
    set({ open: next });
  },
}));

/** Machine ids whose runners are hidden, for keyboard navigation. */
export function collapsedMachines(machineIds: string[], expanded: ReadonlySet<string>): Set<string> {
  return new Set(machineIds.filter((id) => !expanded.has(id)));
}
