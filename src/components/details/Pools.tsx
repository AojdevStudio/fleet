import type { FleetView } from "../../bindings/FleetView";
import type { MachineView } from "../../bindings/MachineView";
import type { RunnerUpPlaceView } from "../../bindings/RunnerUpPlaceView";
import type { RunnerUpPoolsView } from "../../bindings/RunnerUpPoolsView";
import { plural } from "../../lib/format";
import { findMachine } from "../../lib/nav";
import { useUi } from "../../store";
import { Card, Section, TimeAgo } from "../ui";
import { Icon } from "../icons";
import { List, RunnerLine } from "./shared";

/** runner-up central pools: ephemeral places per pool, read from the coordinator, and the runners in each place. */
export function Pools({ pools, view, fold }: { pools: RunnerUpPoolsView; view: FleetView; fold?: "open" | "closed" }) {
  const running = pools.tartVms?.filter((vm) => vm.running).length;
  const busy = pools.pools.reduce((n, p) => n + p.busy, 0);
  const free = pools.pools.reduce((n, p) => n + p.free, 0);
  return (
    <Section title="Central pools" count={pools.pools.length} icon={<Icon name="layers" />} fold={fold}
      summary={pools.error ? "Couldn't be read" : `${busy} busy · ${free} free`}>
      <Card className="overflow-x-auto">
        <table className="w-full min-w-[620px] text-[13px]">
          <thead className="border-b border-line bg-sunken/40 text-left text-[12px] text-ink-2">
            <tr>
              {["Pool", "Places", "Free", "Busy", "Unavailable", "Waiting", "Starting", "Tart VMs"].map((label, i) => (
                <th key={label} scope="col" className={`py-2 font-medium ${i === 0 ? "px-4" : "px-3"}`}>{label}</th>
              ))}
            </tr>
          </thead>
          <tbody className="divide-y divide-line">
            {pools.pools.map((p) => (
              <tr key={p.name}>
                <td className="px-4 py-2 font-medium">{p.name}</td>
                <td className="px-3 tabular-nums">{p.places}</td>
                <td className="px-3 tabular-nums">{p.free}</td>
                <td className="px-3 tabular-nums">{p.busy}</td>
                <td className="px-3 tabular-nums">{p.unavailable}</td>
                <td className="px-3 tabular-nums">{p.waitingJobs}</td>
                <td className="px-3 tabular-nums">{p.startingJobs}</td>
                <td className="px-3 tabular-nums">{p.runningVms}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </Card>
      <p className="mt-2 text-[12px] text-ink-2">
        Read-only from runner-up on {pools.coordinator}
        {pools.checkedAt ? <> · checked <TimeAgo iso={pools.checkedAt} /></> : " · not read yet"}
        {` · ${plural(pools.places.length, "place")}`}
        {running === undefined ? " · tart VMs unknown" : ` · ${running} of ${plural(pools.tartVms?.length ?? 0, "tart VM")} running`}
      </p>
      {pools.error && <p className="mt-1 break-words text-[12px] text-bad selectable">{pools.error}</p>}
      <PlaceRunners pools={pools} view={view} />
    </Section>
  );
}

/** Pool runners under the place their name names. Places render in place id order. */
function PlaceRunners({ pools, view }: { pools: RunnerUpPoolsView; view: FleetView }) {
  const select = useUi((s) => s.select);
  const places = pools.places
    .map((place) => ({ place, runners: view.poolRunners.filter((r) => r.place === place.id) }))
    .filter((p) => p.runners.length > 0);
  if (!places.length) return null;
  return (
    <div className="mt-4 space-y-3">
      {places.map(({ place, runners }) => (
        <div key={place.id}>
          <h3 className="mb-1.5 px-0.5 text-[12px] text-ink-2">
            <span className="font-mono font-medium text-ink">{place.id}</span>
            {` · ${place.provider} on `}
            <PlaceMachine name={place.machine} machine={findMachine(view, place.machineId)} open={(id) => select({ kind: "machine", id })} />
            {` · ${place.pools.join(", ")}`}
          </h3>
          <List>{runners.map((r) => <RunnerLine key={r.key} r={r} view={view} />)}</List>
        </div>
      ))}
    </div>
  );
}

/** A pool runner's place, and the machine it runs on while the place is linked. An unlinked
 * place, as after a failed coordinator read, names no machine. */
export function PoolPlace({ place, view, open }: { place: RunnerUpPlaceView; view: FleetView; open: (id: string) => void }) {
  const machine = findMachine(view, place.machineId);
  if (!machine) return <>{`Pool place ${place.id}`}</>;
  return <>{`Pool place ${place.id} on `}<PlaceMachine name={place.machine} machine={machine} open={open} /></>;
}

/** The runner-up machine a place runs on, as a link to its fleet machine when one is linked. */
export function PlaceMachine({ name, machine, open }: { name: string; machine: MachineView | undefined; open: (id: string) => void }) {
  if (!machine) return <>{name}</>;
  return <button className="underline-offset-2 hover:text-ink hover:underline" title={`Open ${machine.displayName}`} onClick={() => open(machine.id)}>{name}</button>;
}
