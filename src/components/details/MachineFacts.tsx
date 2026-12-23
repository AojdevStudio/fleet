import type { FleetHost } from "../../bindings/FleetHost";
import type { FleetServiceMode } from "../../bindings/FleetServiceMode";
import type { MachineView } from "../../bindings/MachineView";
import { useNow } from "../../hooks";
import { formatUptime, timeAgo } from "../../lib/format";
import { HOST_KIND_META } from "../../lib/hosts";
import { EmptyLine, KeyValuePanel, Label, Section, type KeyValueRow } from "../ui";
import { CopyValue } from "../CopyValue";
import { List } from "./shared";

/** How the inventory declares the machine, and what the tailnet knows about it. */
export function MachineFacts({ m, inFleet, tailnetAsOf = null }: { m: MachineView; inFleet: boolean; tailnetAsOf?: string | null }) {
  const now = useNow();
  const h = m.desired?.host;
  const t = m.tailnet;
  const stale = m.tailnetStatus.kind === "peer" && m.tailnetStatus.stale;
  const staleSuffix = stale ? ` (cached${tailnetAsOf ? `, last checked ${timeAgo(tailnetAsOf, now)}` : ""})` : "";

  const tailnet: KeyValueRow[] = [
    ["Status", t ? `${t.online ? "Online" : `Offline${t.lastSeen ? `, last seen ${timeAgo(t.lastSeen, now)}` : ""}`}${staleSuffix}` : tailnetStatusText(m)],
  ];
  if (t) {
    tailnet.push(
      ["Hostname", t.hostname, t.hostname],
      ["MagicDNS", t.dnsName ?? "—", t.dnsName ?? undefined],
      ["Addresses", t.ips.length ? <span className="flex flex-col items-start gap-1">{t.ips.map((ip) => <CopyValue key={ip} value={ip} label="IP address" truncate />)}</span> : "—"],
      ["Tailscale SSH", m.diagnostics?.checks.find((c) => c.id === "tailscale-ssh")?.value ?? (t.sshHostKeys.length ? "Advertised" : "Not advertised")],
    );
    if (t.tags.length) tailnet.push(["Tags", t.tags.join(", "), t.tags.join(", ")]);
  }
  if (m.health?.uptimeSecs != null) tailnet.push(["Uptime", formatUptime(m.health.uptimeSecs)]);

  const inventory: KeyValueRow[] = [];
  if (h) {
    inventory.push(
      ["Host", <span className="mono">{h.id}</span>, h.id],
      ["Kind", HOST_KIND_META[m.kind].singular],
      ["Platform", h.platform, h.platform],
      ["Runners as", runnersAs(h)],
      ["SSH", `${h.sshTarget ?? `unset ${h.sshSetting}`}${h.sshTransport === "tailscale" ? " · Tailscale SSH" : ""}`, h.sshTarget ?? undefined],
      ["Root", <span className="mono">{h.root}</span>, h.root],
    );
    if (h.serviceAccount) inventory.push(["Account", h.serviceAccount, h.serviceAccount]);
    inventory.push(["Labels", <span className="flex flex-wrap gap-1">{h.labels.map((l) => <Label key={l}>{l}</Label>)}</span>]);
    if (!h.enabled) inventory.push(["SSH checks", "Off (enabled = false)"]);
  }

  return (
    <Section title="Details">
      <div className="grid grid-cols-1 gap-3 min-[1100px]:grid-cols-2">
        {h ? (
          <KeyValuePanel title="Inventory" rows={inventory} />
        ) : (
          <List>
            <EmptyLine>
              {inFleet
                ? "Not in inventory/fleet.toml, so the app can't install or reconcile runners here. Add a [[hosts]] entry (docs/FLEET.md ▸ Add a host)."
                : "Not in inventory/fleet.toml."}
            </EmptyLine>
          </List>
        )}
        <KeyValuePanel title="Tailnet" rows={tailnet} />
      </div>
    </Section>
  );
}

function runnersAs(h: FleetHost): string {
  const watched = h.runners.filter((r) => r.systemService != null).length;
  if (watched === 0) return serviceModeLabel(h.serviceMode);
  if (watched === h.runners.length) return "System services (watched only)";
  return `${serviceModeLabel(h.serviceMode)}, and ${watched} watched system service${watched === 1 ? "" : "s"}`;
}

function serviceModeLabel(mode: FleetServiceMode): string {
  switch (mode) {
    case "launchagent":
      return "LaunchAgents (start at login)";
    case "systemd":
      return "systemd services";
    case "windows-service":
      return "Windows services";
    case "windows-logon":
      return "logon tasks (desktop session)";
  }
}

function tailnetStatusText(m: MachineView): string {
  const status = m.tailnetStatus;
  switch (status.kind) {
    case "thisMac":
      return status.online === true
        ? "Online, this Mac"
        : status.online === false
          ? m.thisMac
            ? "Not used"
            : "Offline, this Mac"
          : "Unknown, this Mac";
    case "notInstalled":
      return "Not on tailnet";
    case "peer":
    case "notFound":
      return "Not found";
  }
}
