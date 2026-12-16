import type { FleetBroker } from "../../bindings/FleetBroker";
import type { FleetRequestState } from "../../bindings/FleetRequestState";
import type { FleetVerdict } from "../../bindings/FleetVerdict";
import type { FleetView } from "../../bindings/FleetView";
import type { MachineView } from "../../bindings/MachineView";
import { shortDuration } from "../../lib/format";
import { boardModel, environmentMachines, machineLine, shownBoard, type BoardModel, type Place, type RequestRow } from "../../lib/loadBalancing";
import { LB_TEXT, stateLabel, verdictLabel } from "../../lib/loadBalancingText";
import { emitEvent, isTauri } from "../../lib/tauri";
import { Icon } from "../icons";
import { Button, Callout, EmptyLine, Section } from "../ui";
import { List, PageHeader } from "./shared";

const T = LB_TEXT;

/** A time on this Mac's calendar and clock, to the second. */
function moment(at: string | number): string {
  return new Date(at).toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" });
}

export function LoadBalancingDetail({ view }: { view: FleetView }) {
  const { broker } = view;
  const shown = shownBoard(broker);
  return (
    <div>
      <PageHeader
        title={T.title}
        icon={<Icon name="balance" size={18} />}
        subtitle={<span className="selectable">{statusLine(broker)}</span>}
        actions={broker.state === "notConfigured" && (
          <Button small variant="primary" disabled={!isTauri} onClick={() => emitEvent("open-settings")}>{T.status.toSettings}</Button>
        )}
      />
      {broker.state === "failed" && (
        <Callout tone="bad" title={broker.error}>
          {broker.last ? T.status.lastBoard(moment(broker.last.readAt)) : T.status.noLastBoard}
        </Callout>
      )}
      {shown && <Board model={boardModel(shown, environmentMachines(view.machines))} />}
    </div>
  );
}

function statusLine(broker: FleetBroker): string {
  switch (broker.state) {
    case "notConfigured":
      return T.status.notConfigured;
    case "checking":
      return T.status.checking(broker.address);
    case "current":
      return T.status.current(broker.address, moment(broker.read.readAt));
    case "failed":
      return T.status.failed(broker.address, moment(broker.failedAt));
  }
}

function Board({ model }: { model: BoardModel }) {
  const stale = model.stale ? T.readAt(moment(model.readAt)) : null;
  const t = model.totals;
  const counts: [FleetRequestState, number][] = [["waiting", t.waiting], ["held", t.held], ["finished", t.finished], ["withdrawn", t.withdrawn], ["ranLocally", t.ranLocally]];
  return (
    <div className="grid items-start gap-x-6 lg:grid-cols-[minmax(0,1fr)_240px]">
      <Section
        title={T.requests.heading}
        count={model.requests.length}
        action={<span className="text-[12px] text-ink-2 tabular">{T.requests.listed(model.requests.length, t.requests)}{stale && `, ${stale}`}</span>}
      >
        <p className="mb-2 text-[12px] text-ink-2 tabular">
          {T.requests.totals}: {counts.map(([state, n]) => `${stateLabel(state)} ${n}`).join(", ")}
          {t.futureDated > 0 && `, ${T.requests.futureDated(t.futureDated)}`}
        </p>
        <List>
          {model.requests.length ? model.requests.map((r) => <Request key={r.key} r={r} />) : <EmptyLine>{T.requests.empty}</EmptyLine>}
        </List>
      </Section>
      <Section title={T.slots.heading} action={stale && <span className="text-[12px] text-ink-2">{stale}</span>}>
        <List>
          {model.slots.length ? model.slots.map((s) => (
            <div key={s.place.environment} data-slot={s.place.environment} className="border-b border-line px-3 py-2 last:border-b-0">
              <PlaceName place={s.place} />
              <div className="text-[12px] text-ink-2 tabular">{s.limit === null ? T.slots.heldNoLimit(s.held) : T.slots.held(s.held, s.limit)}</div>
            </div>
          )) : <EmptyLine>{T.slots.empty}</EmptyLine>}
        </List>
      </Section>
    </div>
  );
}

function Request({ r }: { r: RequestRow }) {
  return (
    <div data-request={r.key} className="border-b border-line px-4 py-3 text-[13px] last:border-b-0">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <span className={`w-[100px] shrink-0 font-medium ${STATE_CLASS[r.state]}`}>{stateLabel(r.state)}</span>
        <span className="break-all font-medium selectable">{r.project}</span>
        <span className="break-all font-mono text-[12px] text-ink-2 selectable">{r.model}</span>
        {r.place && <span className="flex items-center gap-1 text-ink-2"><Icon name="machine" size={12} /><PlaceName place={r.place} /></span>}
        <span className="ml-auto text-[12px] text-ink-2 tabular">
          {T.requests.decided(moment(r.decidedMs))}
          {r.ageMs !== null && `, ${T.requests.age(shortDuration(Math.floor(r.ageMs / 1000)))}`}
        </span>
      </div>
      <ul aria-label={T.requests.verdicts} className="mt-2 grid grid-cols-[repeat(auto-fill,minmax(260px,1fr))] gap-x-2 lg:ml-[112px]">
        {r.cells.map((c) => (
          <li key={c.place.environment} data-granted={c.granted || undefined}
            className={`flex items-baseline gap-2 rounded-[5px] px-2 py-0.5 text-[12.5px] ${c.granted ? "bg-accent/10" : ""}`}>
            <span className={`w-[120px] shrink-0 break-all ${c.granted ? "font-semibold text-accent" : ""}`}><PlaceName place={c.place} /></span>
            <span className={`whitespace-nowrap ${verdictClass(c.verdict)}`}>{verdictLabel(c.verdict)}</span>
            {c.granted && <span className="sr-only">{T.requests.granted}</span>}
          </li>
        ))}
      </ul>
    </div>
  );
}

const STATE_CLASS: Record<FleetRequestState, string> = {
  waiting: "text-warn",
  held: "text-accent",
  finished: "text-ink-2",
  withdrawn: "text-ink-2",
  ranLocally: "text-ink-2",
};

function verdictClass(v: FleetVerdict): string {
  return v.kind === "free" ? "text-[var(--ok-ink)]" : "text-ink-2";
}

/** The machine an environment maps to, or the raw environment ID when no host names it. */
function PlaceName({ place }: { place: Place }) {
  return place.machine
    ? <span title={place.environment}>{place.machine.name}</span>
    : <span className="break-all font-mono text-[12px]">{place.environment}</span>;
}

/** One line on a machine's pane: its environment's holds, when the board is current or last good. */
export function MachineLoadLine({ machine, broker }: { machine: MachineView; broker: FleetBroker }) {
  const line = machineLine(broker, machine.desired?.host.t3Environment ?? null);
  if (!line) return null;
  return (
    <p data-machine-load className="text-[12.5px] text-ink-2 tabular">
      <span className="font-medium text-ink">{T.title}</span>{" "}
      {line.limit === null ? T.slots.heldNoLimit(line.held) : T.slots.held(line.held, line.limit)}
      {line.stale && `, ${T.readAt(moment(line.readAt))}`}
    </p>
  );
}
