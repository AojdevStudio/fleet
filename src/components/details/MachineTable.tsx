import type { MachineView } from "../../bindings/MachineView";
import { diagnosticSummary, diagnosticWarnings } from "../../lib/diagnostics";
import { byteUnits, formatBytes, formatPercent, formatUptime, timeAgo } from "../../lib/format";
import { diskUsedFraction, memoryUsedFraction, primaryDisk } from "../../lib/health";
import { useNow } from "../../hooks";
import { machineDot, machineSummary, machineTooltip, THIS_MAC } from "../../lib/status";
import { useUi } from "../../store";
import { LinkRow, LinkTable } from "../Table";
import { EmptyLine, Meter, StatusDot } from "../ui";
import { List, RunnerCells } from "./shared";

const COLUMNS = [
  { label: "Runners" },
  { label: "Diagnostics" },
  { label: "CPU", className: "w-28 px-3" },
  { label: "Memory", className: "w-28 px-3" },
  { label: "Disk free", className: "w-28 px-3" },
  { label: "Uptime", className: "hidden px-3 min-[1300px]:table-cell" },
];

/**
 * `runnerLists`: whether GitHub's runner lists are read, so a machine's empty list is final, still
 * being read, or failed on the latest read.
 */
export function MachineTable({ machines, runnerLists, columnLabel = "Machine" }: {
  machines: MachineView[];
  runnerLists: "read" | "checking" | "failed";
  /** The first column's heading, which names the kind of host the table lists. */
  columnLabel?: string;
}) {
  const select = useUi((s) => s.select);
  const now = useNow();
  if (!machines.length) return <List><EmptyLine>No machines yet.</EmptyLine></List>;
  return (
    <LinkTable columns={[{ label: columnLabel }, ...COLUMNS]} minWidth="min-w-[640px]">
      {machines.map((m) => {
        const dot = machineDot(m);
        const h = m.health;
        const memory = memoryUsedFraction(h);
        const disk = primaryDisk(h);
        return (
          <LinkRow
            key={m.id}
            onOpen={() => select({ kind: "machine", id: m.id })}
            title={machineTooltip(m)}
            opener={<>
              <StatusDot tone={dot.tone} hollow={dot.hollow} />
              <span className="min-w-0">
                <span className="block truncate font-medium">{m.displayName}</span>
                <span className="block truncate font-mono text-[11px] text-ink-2">{m.desired?.host.platform ?? m.os ?? m.host}</span>
                {m.thisMac && <span className="block truncate text-[11px] text-accent">{THIS_MAC}</span>}
                {h?.stale && <span className="block text-[11px] text-warn">as of {timeAgo(h.asOf, now)}</span>}
              </span>
            </>}
          >
            <td className="px-3 py-2.5"><div className="flex flex-wrap items-center gap-2"><RunnerCells runners={m.runners} /><span className="whitespace-nowrap font-mono text-[11px] text-ink-2">{m.runners.length || m.connection.kind === "offline" ? machineSummary(m) : { read: "No runners", checking: "Checking runners…", failed: "Runners unknown" }[runnerLists]}</span></div></td>
            <td className={`px-3 py-2.5 text-[12px] ${diagnosticWarnings(m).length ? "text-warn" : "text-ink-2"}`}>{diagnosticSummary(m)}</td>
            <MetricCell value={h?.cpuPercent == null ? "—" : formatPercent(h.cpuPercent)} fraction={h?.cpuPercent == null ? null : h.cpuPercent / 100} stale={h?.stale} />
            <MetricCell value={memory == null ? "—" : formatPercent(memory * 100)} fraction={memory} stale={h?.stale} />
            <MetricCell value={disk ? formatBytes(disk.availableBytes, byteUnits("disk")) : "—"} fraction={diskUsedFraction(disk)} stale={h?.stale} />
            <td className="hidden px-3 py-2.5 font-mono text-[12px] text-ink-2 tabular min-[1300px]:table-cell">{h?.uptimeSecs == null ? "—" : formatUptime(h.uptimeSecs)}</td>
          </LinkRow>
        );
      })}
    </LinkTable>
  );
}

function MetricCell({ value, fraction, stale }: { value: string; fraction: number | null; stale?: boolean }) {
  return (
    <td className="px-3 py-2.5">
      <div className="flex min-w-[64px] flex-col gap-1.5">
        <span className={`font-mono text-[12px] tabular ${stale ? "text-ink-3" : "text-ink"}`}>{value}</span>
        {fraction != null && <Meter fraction={fraction} stale={stale} />}
      </div>
    </td>
  );
}
