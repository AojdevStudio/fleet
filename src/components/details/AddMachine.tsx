import { useState } from "react";
import type { FleetView } from "../../bindings/FleetView";
import { CopyValue } from "../CopyValue";
import { Icon } from "../icons";
import { Card } from "../ui";
import { List, PageHeader } from "./shared";

/** Tailnet devices outside the inventory, and the entry that adds each one. Nothing here contacts a device. */
export function AddMachine({ view }: { view: FleetView }) {
  const [open, setOpen] = useState<string | null>(view.tailnetDevices[0]?.nodeId ?? null);
  return (
    <div>
      <PageHeader
        icon={<Icon name="plus" size={18} />}
        title="Add host"
        subtitle="Devices on your tailnet that no inventory host names. Check that a device isn't already in the inventory under another name before you paste its entry. Set the optional kind to machine, node, vps, storage or runner so the host is counted in the right group."
      />
      <div className="mt-5">
        {view.tailnet.error !== null ? (
          <p className="text-[12.5px] text-ink-2">Tailscale couldn't be read just now, so no devices are listed.</p>
        ) : !view.tailnet.magicDns ? (
          <p className="text-[12.5px] text-ink-2">
            MagicDNS is off on this tailnet, so no entries are offered. Turn MagicDNS on in the Tailscale admin console, or
            add a host to the inventory by hand.
          </p>
        ) : (
          <List>
            {view.tailnetDevices.map((d) => (
              <div key={d.nodeId} className="border-b border-line last:border-b-0">
                <button
                  type="button"
                  aria-expanded={open === d.nodeId}
                  className="flex h-[40px] w-full items-center gap-3 px-3.5 text-left hover:bg-hover"
                  onClick={() => setOpen(open === d.nodeId ? null : d.nodeId)}
                >
                  <span className="text-ink-2"><Icon name="machine" /></span>
                  <span className="min-w-0 flex-1 truncate font-medium">{d.name}</span>
                  <span className="text-ink-3" style={{ transform: open === d.nodeId ? "rotate(90deg)" : undefined }}>
                    <Icon name="chevron" size={11} />
                  </span>
                </button>
                {open === d.nodeId && (
                  <div className="px-3.5 pb-3.5">
                    <p className="text-[12.5px] text-ink-2">
                      Add this entry to <span className="font-mono text-ink selectable">{view.plan.inventoryPath}</span>.
                      Check the platform and SSH target, then add runners when it should take jobs.
                    </p>
                    <Card className="mt-2 bg-sunken px-3 py-2.5">
                      <pre className="font-mono text-[12px] leading-relaxed whitespace-pre-wrap text-ink selectable">{d.inventoryEntry}</pre>
                    </Card>
                    <CopyValue value={d.inventoryEntry} label="Inventory entry" className="mt-2 text-[12.5px] font-medium text-accent">
                      Copy entry
                    </CopyValue>
                  </div>
                )}
              </div>
            ))}
          </List>
        )}
      </div>
    </div>
  );
}
