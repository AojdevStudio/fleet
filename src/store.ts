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
const DEFAULT_OPEN: OpenGroups = { rollout: false, machines: true, unlinked: false, pools: false };

function load<T>(key: string, fallback: T, parse: (raw: unknown) => T): T {
  try {
    const raw = localStorage.getItem(key);
    return raw === null ? fallback : parse(JSON.parse(raw));
  } catch {
    return fallback;
  }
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
  expanded: load(EXPANDED_KEY, new Set<string>(), (raw) => new Set(Array.isArray(raw) ? raw.map(String) : [])),
  open: load(OPEN_KEY, DEFAULT_OPEN, (raw) => ({ ...DEFAULT_OPEN, ...(raw as Partial<OpenGroups>) })),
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
