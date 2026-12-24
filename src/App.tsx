import { useEffect, useLayoutEffect, useMemo } from "react";
import { DetailPane } from "./components/DetailPane";
import { Sidebar } from "./components/Sidebar";
import { TopBar } from "./components/TopBar";
import { ErrorText } from "./components/ui";
import { useConfig, useFleet } from "./hooks";
import { HOST_KIND_META } from "./lib/hosts";
import { ALL_OPEN, filterNavView, findMachine, findRunner, flattenNav, keepsArrowKeys, moveSelection, reconcileSelection, selectionId } from "./lib/nav";
import { emitEvent } from "./lib/tauri";
import { Settings } from "./settings/Settings";
import { collapsedMachines, useUi } from "./store";
import { CopyFeedback } from "./components/CopyValue";

export function App() {
  const isSettings = window.location.hash === "#settings";
  const seeThrough = useConfig().data?.seeThrough;
  useLayoutEffect(() => {
    if (seeThrough !== undefined) document.documentElement.style.setProperty("--see-through", String(seeThrough));
  }, [seeThrough]);
  const levelSet = seeThrough !== undefined;
  useEffect(() => {
    // Show the native window once the first frame is painted at the saved see-through level, so the glass never jumps.
    if (levelSet) requestAnimationFrame(() => emitEvent("frontend-ready"));
  }, [levelSet]);
  return <CopyFeedback>{isSettings ? <Settings /> : <Main />}</CopyFeedback>;
}

function Main() {
  const { data: view, error } = useFleet();
  const stored = useUi((s) => s.selection);
  const select = useUi((s) => s.select);
  const expanded = useUi((s) => s.expanded);
  const toggleExpanded = useUi((s) => s.toggleExpanded);
  const open = useUi((s) => s.open);
  const query = useUi((s) => s.query);

  const filtered = useMemo(() => (view ? filterNavView(view, query) : undefined), [view, query]);
  const searching = !!query.trim();
  const collapsed = useMemo(() => collapsedMachines(view?.machines.map((m) => m.id) ?? [], expanded), [view, expanded]);
  const nav = useMemo(
    () => (filtered ? flattenNav(filtered, searching ? new Set() : collapsed, searching ? ALL_OPEN : open) : []),
    [filtered, searching, collapsed, open],
  );
  // Machines and runners come and go; a vanished selection shows the overview.
  const selection = view ? reconcileSelection(view, stored) : stored;

  // A page opened from the overview (a job's runner, a machine) unfolds its sidebar row so it stays in sight.
  const runnerMachine = view && selection.kind === "runner" ? findRunner(view, selection.key)?.machineId : undefined;
  const shownMachine = selection.kind === "machine" ? selection.id : runnerMachine;
  const shownKind = view ? findMachine(view, shownMachine ?? null)?.kind : undefined;
  const hostGroup = shownKind ? HOST_KIND_META[shownKind].group : null;
  const runnerKey = selection.kind === "runner" ? selection.key : null;
  const runnerGroup = view && runnerKey && !runnerMachine
    ? view.poolRunners.some((r) => r.key === runnerKey) ? "pools" : "unlinked"
    : null;
  // Runs when the selection changes only, so folding a group by hand afterwards sticks.
  // A search shows everything open for the moment, so it saves no folds. When it ends, only the
  // selected row's place unfolds, so the selection stays in sight.
  useEffect(() => {
    const ui = useUi.getState();
    if (searching) return;
    if (hostGroup && !ui.open[hostGroup]) ui.setOpen(hostGroup, true);
    if (runnerMachine && !ui.expanded.has(runnerMachine)) ui.toggleExpanded(runnerMachine, true);
    if (runnerGroup) {
      if (!ui.open.runners) ui.setOpen("runners", true);
      if (!ui.open[runnerGroup]) ui.setOpen(runnerGroup, true);
    }
  }, [shownMachine, hostGroup, runnerMachine, runnerGroup, searching]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (keepsArrowKeys(e.target) || e.metaKey || e.ctrlKey || e.altKey) return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        select(moveSelection(nav, selection, e.key === "ArrowDown" ? 1 : -1));
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        if (selection.kind === "machine" && !searching && !collapsed.has(selection.id)) toggleExpanded(selection.id, false);
        else if (selection.kind === "runner") {
          const parent = nav.find((n) => selectionId(n.selection) === selectionId(selection))?.parent;
          if (parent) select({ kind: "machine", id: parent });
        }
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        if (selection.kind === "machine" && !searching && collapsed.has(selection.id)) toggleExpanded(selection.id, true);
      } else if (e.key === "Home") {
        select({ kind: "overview" });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [nav, selection, select, collapsed, toggleExpanded, searching]);

  if (error) {
    return (
      <div className="p-8 text-[13px]">
        <p className="font-medium">Couldn't load the fleet.</p>
        <ErrorText error={error} className="mt-1" />
      </div>
    );
  }
  if (!view || !filtered) return <div className="h-full bg-bg" />;
  return (
    <div className="flex h-full flex-col">
      <TopBar view={view} selection={selection} />
      <div className="flex min-h-0 flex-1">
        <Sidebar view={view} filtered={filtered} selection={selection} />
        <DetailPane view={view} selection={selection} />
      </div>
    </div>
  );
}
