import { useMutation, useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import type { AppConfig } from "../bindings/AppConfig";
import { CopyValue } from "../components/CopyValue";
import { Icon } from "../components/icons";
import { Button, Card, ErrorText, Pill, Switch } from "../components/ui";
import { commands, isTauri } from "../lib/tauri";
import { Notifications } from "./Notifications";

export { BrokerSetting } from "./BrokerSetting";

export function GeneralSettings({ config, inventoryPath }: { config: AppConfig; inventoryPath: string }) {
  const demo = useMutation({ mutationFn: () => commands.setDemoMode(!config.demoMode) });
  const reveal = useMutation({ mutationFn: commands.revealInventoryFile });

  return (
    <>
      <Notifications enabled={config.desktopNotifications} demo={config.demoMode} />

      <SeeThroughSlider saved={config.seeThrough} />

      <h2 className="mt-5 text-[13px] font-semibold">Inventory file</h2>
      <Card className="mt-2 px-4 py-3 text-[12.5px]">
        <div className="flex flex-wrap items-center gap-3">
          <div className="min-w-0 flex-1">
            <div className="mono truncate text-[12px] selectable">
              {inventoryPath ? <CopyValue value={inventoryPath} label="Inventory path" truncate /> : "inventory/fleet.toml"}
            </div>
            <p className="mt-1 text-[12px] text-ink-2">
              Declares your machines, Proxmox nodes, and runners. Toggle SSH checks on any host from its page.
            </p>
          </div>
          <Button small disabled={!isTauri || reveal.isPending} onClick={() => reveal.mutate()}>
            <Icon name="folder" size={13} />
            Reveal file
          </Button>
        </div>
        {reveal.isError && <ErrorText error={reveal.error} className="mt-2" />}
      </Card>

      <h2 className="mt-5 text-[13px] font-semibold">Developer</h2>
      <Card className="mt-2 px-4 py-3">
        <div className="flex items-center gap-3">
          <div className="min-w-0 flex-1 text-[12.5px]">
            <p className="font-medium">Demo data</p>
            <p className="mt-0.5 text-[12px] text-ink-2">
              Show a fictional fleet instead of live data. Live polling pauses while it's on.
            </p>
          </div>
          <Switch checked={config.demoMode} label="Demo data" disabled={!isTauri || demo.isPending} onChange={() => demo.mutate()} />
        </div>
        {demo.isError && <ErrorText error={demo.error} className="mt-2" />}
      </Card>

      <h2 className="mt-5 text-[13px] font-semibold">How access works</h2>
      <ul className="mt-2 list-disc space-y-1 pl-5 text-[12px] text-ink-2">
        <li>Machines are found with the Tailscale CLI on this Mac. No Tailscale API key is used.</li>
        <li>Health and runner configuration are read over SSH. No agent needs to be installed on your machines.</li>
        <li>Busy/idle state and current jobs come from GitHub.</li>
        <li>Monitoring is read-only. Runner changes require a reviewed plan and use your existing SSH access.</li>
      </ul>
    </>
  );
}

/** T3 Code readiness and optional fallback folder override for Fix with agent. */
export function T3CodeSettings({ saved }: { saved: string | null }) {
  const [value, setValue] = useState(saved ?? "");
  const { data: status, refetch, isFetching } = useQuery({
    queryKey: ["t3-status", saved],
    queryFn: commands.getT3Status,
  });
  const save = useMutation({
    mutationFn: commands.setT3Project,
    onSuccess: () => {
      void refetch();
    },
  });
  const browse = useMutation({
    mutationFn: commands.pickFolder,
    onSuccess: (picked) => {
      if (picked) setValue(picked);
    },
  });

  useEffect(() => {
    setValue(saved ?? "");
  }, [saved]);

  const trimmed = value.trim();
  const changed = trimmed !== (saved ?? "");
  const ready = Boolean(status?.installed && status.resolvedProject && !status.problem);

  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-[13px] font-semibold">T3 Code</h2>
        {!status ? (
          <Pill tone="muted" hollow>Checking…</Pill>
        ) : ready ? (
          <Pill tone="ok">Ready</Pill>
        ) : status.installed ? (
          <Pill tone="warn">Needs folder</Pill>
        ) : (
          <Pill tone="bad">CLI not found</Pill>
        )}
        <div className="ml-auto">
          <Button small variant="ghost" disabled={!isTauri || isFetching} onClick={() => void refetch()}>
            {isFetching ? "Checking…" : "Check again"}
          </Button>
        </div>
      </div>

      <Card className="mt-3 px-4 py-3.5 text-[12.5px]">
        <div className="space-y-3">
          <div>
            {ready && status?.resolvedProject ? (
              <>
                <p className="font-medium">
                  {status.usingOverride ? "Using your fallback folder" : "Automatic project routing is active"}
                </p>
                <p className="mt-1 text-[12px] text-ink-2">
                  Repo alerts open their checkout under <code className="mono">~/projects</code>. Other alerts start in{" "}
                  <code className="mono">{status.resolvedProject}</code>.
                </p>
              </>
            ) : (
              <>
                <p className="font-medium">T3 Code needs attention</p>
                <p className="mt-1 text-[12px] text-ink-2">
                  {status?.problem ?? "Fix with agent starts threads through the local t3 command line tool."}
                </p>
              </>
            )}
            {status?.t3Path && (
              <p className="mt-1 text-[11.5px] text-ink-3">
                CLI: <code className="mono">{status.t3Path}</code>
              </p>
            )}
          </div>

          <form
            className="border-t border-line pt-3"
            onSubmit={(e) => {
              e.preventDefault();
              save.mutate(trimmed || null);
            }}
          >
            <label className="mb-1 block text-[12px] font-medium" htmlFor="t3-fallback-folder">
              Fallback folder override (optional)
            </label>
            <div className="flex items-center gap-2">
              <input
                id="t3-fallback-folder"
                type="text"
                value={value}
                onChange={(e) => setValue(e.currentTarget.value)}
                placeholder={status?.resolvedProject && !status.usingOverride ? `Auto: ${status.resolvedProject}` : "Folder or T3 project ID, such as ~/Projects/fleet"}
                aria-label="Default T3 project"
                disabled={!isTauri || save.isPending}
                className="input mono min-w-0 flex-1 text-[12px] disabled:opacity-50"
              />
              <Button small disabled={!isTauri || save.isPending || browse.isPending} onClick={() => browse.mutate()}>
                <Icon name="folder" size={13} />
                Browse
              </Button>
              <Button small variant="primary" type="submit" disabled={!isTauri || !changed || save.isPending}>
                Save
              </Button>
              {saved && (
                <Button small variant="ghost" disabled={!isTauri || save.isPending} onClick={() => { setValue(""); save.mutate(null); }}>
                  Clear
                </Button>
              )}
            </div>
            <p className="mt-1 text-[11.5px] text-ink-2">
              Leave blank to use your fleet or homelab checkout automatically.
            </p>
          </form>
        </div>
        {save.isError && <ErrorText error={save.error} className="mt-2" />}
        {browse.isError && <ErrorText error={browse.error} className="mt-2" />}
      </Card>
    </>
  );
}

/** How much of the desktop shows through the main window. Each step saves, and the main window follows live. */
function SeeThroughSlider({ saved }: { saved: number }) {
  const [level, setLevel] = useState(saved);
  const save = useMutation({ mutationFn: commands.setSeeThrough });
  return (
    <>
      <h2 className="mt-5 text-[13px] font-semibold">Window translucency</h2>
      <Card className="mt-2 px-4 py-3">
        <p className="mb-2 text-[12px] text-ink-2">
          How much of your desktop shows through the sidebar (0% solid to 100% clear).
        </p>
        <div className="flex items-center gap-3">
          <input
            type="range"
            min={0}
            max={100}
            step={1}
            value={level}
            aria-label="Window translucency"
            disabled={!isTauri}
            onChange={(e) => {
              const next = e.currentTarget.valueAsNumber;
              setLevel(next);
              save.mutate(next);
            }}
            className="min-w-0 flex-1 accent-accent disabled:opacity-50"
          />
          <span className="w-10 text-right text-[12.5px] tabular">{level}%</span>
        </div>
        {save.isError && <ErrorText error={save.error} className="mt-2" />}
      </Card>
    </>
  );
}

export function LocalApiSettings({ enabled }: { enabled: boolean }) {
  const { data: status } = useQuery({ queryKey: ["local-api"], queryFn: commands.getLocalApiStatus });
  const toggle = useMutation({
    mutationFn: () => commands.setLocalApi(!enabled),
  });
  const pendingRestart = status && status.enabled !== enabled;
  return (
    <>
      <h2 className="text-[13px] font-semibold">Local API for agents</h2>
      <p className="mt-1 text-[12px] text-ink-2">
        A read-only JSON API on this Mac only (127.0.0.1) that agents and scripts can use to inspect machines,
        runners, the queue and reviewed changes. It can't change anything and never returns tokens.
      </p>
      <Card className="mt-3 px-4 py-3 text-[12.5px]">
        <div className="flex items-center gap-2">
          {status?.url ? (
            <Pill tone="ok">Listening</Pill>
          ) : status?.error ? (
            <Pill tone="bad">Not running</Pill>
          ) : (
            <Pill tone="muted">Off</Pill>
          )}
          <span className="mono min-w-0 flex-1 truncate text-ink-2 selectable">{status?.url ? <CopyValue value={status.url} label="API URL" truncate /> : status?.error ?? ""}</span>
          <Switch checked={enabled} label="Local API" disabled={!isTauri || toggle.isPending} onChange={() => toggle.mutate()} />
        </div>
        {toggle.isError && <ErrorText error={toggle.error} className="mt-1.5" />}
        {pendingRestart && <div className="mt-1.5 text-[11.5px] text-warn">Takes effect the next time the app starts.</div>}
        {status?.url && (
          <div className="mono mt-2 flex flex-col items-start gap-1 overflow-hidden rounded-[6px] bg-sunken px-2 py-1.5 text-[11.5px] text-ink">
            {["/", "/v1/summary", "/v1/runners"].map((path) => <CopyValue key={path} value={`curl -s ${status.url}${path}`} label="Command" truncate />)}
          </div>
        )}
        {status?.discoveryFile && (
          <div className="mt-1.5 truncate text-[11.5px] text-ink-3 selectable">Discovery file: <CopyValue value={status.discoveryFile} label="Discovery path" truncate /></div>
        )}
      </Card>
    </>
  );
}
