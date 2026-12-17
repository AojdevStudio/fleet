import type { ReactNode } from "react";
import type { MachineView } from "../../bindings/MachineView";
import { useNow } from "../../hooks";
import { changes } from "../../lib/desired";
import { plural, timeAgo } from "../../lib/format";
import { hasTailscaleSsh, THIS_MAC, type Tone } from "../../lib/status";
import { Stat, StatStrip } from "../ui";
import { CopyValue } from "../CopyValue";

interface Fact {
  tone: Tone;
  value: string;
  sub: ReactNode;
  hollow?: boolean;
}

/** Tailnet reachability, the last SSH read (a local read on this Mac), and inventory drift. */
export function MachineGlance({ m, tailnetAsOf = null }: { m: MachineView; tailnetAsOf?: string | null }) {
  const now = useNow();
  const tailnet = tailnetFact(m, tailnetAsOf, now);

  const c = m.connection;
  const ssh: Fact =
    c.kind === "connected"
      ? { tone: "ok", value: "Connected", sub: `read ${timeAgo(c.checkedAt, now)}` }
      : c.kind === "stale"
        ? { tone: "warn", value: "Stale", sub: `last read ${timeAgo(c.checkedAt, now)}`, hollow: true }
        : c.kind === "error"
          ? { tone: "bad", value: m.thisMac ? "Couldn't read" : "Couldn't connect", sub: <CopyValue value={c.detail} label={m.thisMac ? "Error" : "SSH error"} truncate /> }
          : c.kind === "offline"
            ? { tone: "muted", value: "Offline", sub: "machine is offline", hollow: true }
            : c.kind === "disabled"
              ? { tone: "muted", value: "Checks off", sub: "enabled = false in inventory", hollow: true }
              : { tone: "muted", value: "Checking…", sub: "read automatically every minute", hollow: true };

  const d = m.desired;
  const pending = d ? changes(d.plan).filter((i) => !i.blocked).length : 0;
  const inventory: Fact = !d
    ? { tone: "muted", value: "Not in inventory", sub: "no desired state", hollow: true }
    : d.error
      ? { tone: "bad", value: "Couldn't check", sub: "the machine didn't answer" }
      : !d.checkedAt
        ? { tone: "muted", value: "Not checked", sub: "Check now compares it with GitHub", hollow: true }
        : pending > 0
          ? { tone: "busy", value: plural(pending, "change"), sub: `checked ${timeAgo(d.checkedAt, now)}` }
          : changes(d.plan).length > 0
            ? { tone: "warn", value: "Needs a look", sub: `checked ${timeAgo(d.checkedAt, now)}` }
            : { tone: "ok", value: "In sync", sub: `checked ${timeAgo(d.checkedAt, now)}` };

  return (
    <StatStrip cols={3}>
      <Stat label="Tailnet" {...tailnet} />
      <Stat label={m.thisMac ? "Local read" : "SSH"} {...ssh} />
      <Stat label="Inventory" {...inventory} />
    </StatStrip>
  );
}

function tailnetFact(m: MachineView, tailnetAsOf: string | null, now: number): Fact {
  const t = m.tailnet;
  const status = m.tailnetStatus;
  if (t && status.kind === "peer") {
    if (status.stale) {
      const age = tailnetAsOf ? `last checked ${timeAgo(tailnetAsOf, now)}` : "cached tailnet state";
      return t.online
        ? { tone: "warn", value: "Online", sub: age, hollow: true }
        : { tone: "muted", value: "Offline", sub: age, hollow: true };
    }
    if (!t.online) return { tone: "muted", value: "Offline", sub: t.lastSeen ? `last seen ${timeAgo(t.lastSeen, now)}` : "not seen recently" };
    const sub = hasTailscaleSsh(m) ? "Tailscale SSH on" : status.sshOverTailnet ? "SSH over the tailnet" : (t.dnsName ?? "Online on tailnet");
    return { tone: "ok", value: "Online", sub };
  }
  if (status.kind === "thisMac") {
    if (status.online === true) return { tone: "ok", value: "Online", sub: "This Mac" };
    if (status.online === false) {
      return m.thisMac
        ? { tone: "muted", value: "Not used", sub: THIS_MAC, hollow: true }
        : { tone: "muted", value: "Offline", sub: "This Mac", hollow: true };
    }
    return { tone: "muted", value: "Unknown", sub: m.thisMac ? THIS_MAC : "This Mac", hollow: true };
  }
  if (m.thisMac) return { tone: "muted", value: "Not used", sub: THIS_MAC, hollow: true };
  if (status.kind === "notInstalled") return { tone: "muted", value: "Not on tailnet", sub: "SSH over LAN", hollow: true };
  const sshTarget = m.desired?.host.sshTarget;
  return { tone: "bad", value: "Not found", sub: sshTarget ? <CopyValue value={sshTarget} label="SSH target" truncate /> : "no tailnet match" };
}
