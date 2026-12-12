import type { MachineView } from "../../bindings/MachineView";
import { useNow } from "../../hooks";
import { timeAgo } from "../../lib/format";
import { attemptFact, cirroFact, proofFact, staleMark } from "../../lib/recording";
import { Callout, Pill, Section, Stat, StatStrip } from "../ui";

/** Whether this machine can record UI proof with Cirro, and how many of its UI PRs carry it. */
export function MachineRecording({ machine: m }: { machine: MachineView }) {
  const now = useNow();
  const r = m.recording;
  const e = r.evidence;
  const stale = staleMark(e);
  const action =
    e.kind === "current" ? (
      <span className="flex items-center gap-2 text-[12px] text-ink-2">
        {stale && <Pill tone="warn" hollow>Stale</Pill>}
        Slopalytics as {e.machine}, {timeAgo(e.generatedAt, now)}
      </span>
    ) : undefined;
  return (
    <Section title="Recording" action={action}>
      <StatStrip cols={3}>
        <Stat label="Cirro" {...cirroFact(r.cirro, m.thisMac)} />
        <Stat label="Last recording" {...attemptFact(e, now)} />
        <Stat label="PR evidence" {...proofFact(e)} />
      </StatStrip>
      {stale && <Callout tone="warn" className="mt-3">{stale} These numbers may have changed.</Callout>}
      {e.kind === "down" && (
        <Callout tone="bad" className="mt-3" title="Couldn't read Slopalytics">
          {e.reason} Checked {timeAgo(e.since, now)}, last good read {timeAgo(e.lastGoodAt, now)}. The app tries again every minute.
        </Callout>
      )}
      {e.kind === "notLinked" && (
        <p className="mt-2 text-[12px] text-ink-2">
          Not linked to Slopalytics. Add <span className="mono">slopalytics = "&lt;name&gt;"</span> to this host in the inventory (docs/FLEET.md).
        </p>
      )}
    </Section>
  );
}
