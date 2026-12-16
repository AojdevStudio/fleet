import { useMutation, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import type { AppConfig } from "../bindings/AppConfig";
import type { FleetBrokerSetting } from "../bindings/FleetBrokerSetting";
import { Button, Card, ErrorText, Pill, Switch } from "../components/ui";
import { CopyValue } from "../components/CopyValue";
import { LB_TEXT } from "../lib/loadBalancingText";
import { commands, isTauri } from "../lib/tauri";
import { Notifications } from "./Notifications";

export function GeneralSettings({ config }: { config: AppConfig }) {
  const demo = useMutation({ mutationFn: () => commands.setDemoMode(!config.demoMode) });
  return (
    <>
      <h2 className="text-[13px] font-semibold">Demo data</h2>
      <Card className="mt-2 px-4 py-3">
        <div className="flex items-center gap-3">
          <div className="min-w-0 flex-1 text-[12.5px] text-ink-2">
            Show a fictional fleet instead of live data. Live polling pauses while it's on, and every screen is labeled.
          </div>
          <Switch checked={config.demoMode} label="Demo data" disabled={!isTauri || demo.isPending} onChange={() => demo.mutate()} />
        </div>
        {demo.isError && <ErrorText error={demo.error} className="mt-2" />}
      </Card>

      <SeeThroughSlider saved={config.seeThrough} />

      <Notifications enabled={config.desktopNotifications} demo={config.demoMode} />

      <T3Project saved={config.t3Project} />

      <BrokerSetting saved={config.broker} />

      <h2 className="mt-5 text-[13px] font-semibold">Local API for agents</h2>
      <p className="mt-1 text-[12px] text-ink-2">
        A read-only JSON API on this Mac only (127.0.0.1) that agents and scripts can use to inspect machines,
        runners, the queue and reviewed changes. It can't change anything and never returns tokens.
      </p>
      <LocalApi enabled={config.localApi} />

      <h2 className="mt-5 text-[13px] font-semibold">How access works</h2>
      <ul className="mt-2 list-disc space-y-1 pl-5 text-[12px] text-ink-2">
        <li>Machines are found with the Tailscale CLI on this Mac. No Tailscale API key is used.</li>
        <li>Health and runner configuration are read over SSH. No monitoring software needs to be installed on the machines.</li>
        <li>Busy/idle state and current jobs come from GitHub.</li>
        <li>Monitoring is read-only. Runner changes require a reviewed plan and use your existing SSH access.</li>
      </ul>
    </>
  );
}

/** The T3 Code project that Fix in T3 Code uses when a finding has no repository checkout. */
function T3Project({ saved }: { saved: string | null }) {
  const [value, setValue] = useState(saved ?? "");
  const save = useMutation({ mutationFn: commands.setT3Project });
  const trimmed = value.trim();
  const changed = trimmed !== (saved ?? "");
  return (
    <>
      <h2 className="mt-5 text-[13px] font-semibold">T3 Code</h2>
      <Card className="mt-2 px-4 py-3 text-[12.5px]">
        <p className="text-ink-2">
          Fix in T3 Code starts a thread for an alert. An alert about a repository uses its checkout under ~/projects.
          Other alerts use this project. Without one, Fleet uses your fleet or homelab checkout, then ~/.t3/scratch.
        </p>
        <form
          className="mt-2 flex items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            save.mutate(trimmed || null);
          }}
        >
          <input
            type="text"
            value={value}
            onChange={(e) => setValue(e.currentTarget.value)}
            placeholder="Folder or T3 project ID, such as ~/projects/ops"
            aria-label="Default T3 project"
            disabled={!isTauri}
            className="input mono min-w-0 flex-1 text-[12px] disabled:opacity-50"
          />
          <Button small type="submit" disabled={!isTauri || !changed || save.isPending}>Save</Button>
          {saved && (
            <Button small variant="ghost" disabled={!isTauri || save.isPending} onClick={() => { setValue(""); save.mutate(null); }}>
              Clear
            </Button>
          )}
        </form>
        {save.isError && <ErrorText error={save.error} className="mt-2" />}
      </Card>
    </>
  );
}

/**
 * The Fleet service address and the path of its token file. The app stores the path, not the token.
 * After a write the form shows what the app stored, and a failed write keeps the draft.
 */
export function BrokerSetting({ saved }: { saved: FleetBrokerSetting | null }) {
  const T = LB_TEXT.settings;
  const [confirmed, setConfirmed] = useState(saved);
  const [address, setAddress] = useState(saved?.address ?? "");
  const [tokenFile, setTokenFile] = useState(saved?.tokenFile ?? "");
  const save = useMutation({
    mutationFn: async (s: FleetBrokerSetting) => {
      await commands.setBrokerSetting(s.address, s.tokenFile);
      return (await commands.getConfig()).broker;
    },
    onSuccess: (stored) => {
      setConfirmed(stored);
      setAddress(stored?.address ?? "");
      setTokenFile(stored?.tokenFile ?? "");
    },
  });
  const changed = address.trim() !== (confirmed?.address ?? "") || tokenFile.trim() !== (confirmed?.tokenFile ?? "");
  return (
    <>
      <h2 className="mt-5 text-[13px] font-semibold">{T.heading}</h2>
      <Card className="mt-2 px-4 py-3 text-[12.5px]">
        <p className="text-ink-2">{T.intro}</p>
        <form
          className="mt-2 grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            save.mutate({ address, tokenFile });
          }}
        >
          <input type="text" value={address} onChange={(e) => setAddress(e.currentTarget.value)} placeholder={T.addressPlaceholder}
            aria-label={T.addressLabel} disabled={!isTauri || save.isPending} className="input mono min-w-0 text-[12px] disabled:opacity-50" />
          <input type="text" value={tokenFile} onChange={(e) => setTokenFile(e.currentTarget.value)} placeholder={T.tokenPlaceholder}
            aria-label={T.tokenLabel} disabled={!isTauri || save.isPending} className="input mono min-w-0 text-[12px] disabled:opacity-50" />
          <span className="flex gap-2">
            <Button small type="submit" disabled={!isTauri || !changed || save.isPending}>{T.save}</Button>
            {confirmed && (
              <Button small variant="ghost" disabled={!isTauri || save.isPending} onClick={() => save.mutate({ address: "", tokenFile: "" })}>
                {T.remove}
              </Button>
            )}
          </span>
        </form>
        {save.isError && <ErrorText error={save.error} className="mt-2" />}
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
      <h2 className="mt-5 text-[13px] font-semibold">See-through</h2>
      <Card className="mt-2 px-4 py-3">
        <div className="flex items-center gap-3">
          <input
            type="range"
            min={0}
            max={100}
            step={1}
            value={level}
            aria-label="See-through"
            disabled={!isTauri}
            onChange={(e) => {
              const next = e.currentTarget.valueAsNumber;
              setLevel(next);
              save.mutate(next);
            }}
            className="min-w-0 flex-1 accent-accent disabled:opacity-50"
          />
          <span className="w-8 text-right text-[12.5px] tabular">{level}</span>
        </div>
        {save.isError && <ErrorText error={save.error} className="mt-2" />}
      </Card>
    </>
  );
}

function LocalApi({ enabled }: { enabled: boolean }) {
  const { data: status } = useQuery({ queryKey: ["local-api"], queryFn: commands.getLocalApiStatus });
  const toggle = useMutation({
    mutationFn: () => commands.setLocalApi(!enabled),
  });
  const pendingRestart = status && status.enabled !== enabled;
  return (
    <Card className="mt-2 px-4 py-3 text-[12.5px]">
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
  );
}
