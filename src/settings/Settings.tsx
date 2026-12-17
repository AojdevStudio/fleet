import { useId, useState, type ReactNode } from "react";
import { useConfig, useFleet } from "../hooks";
import { LB_TEXT } from "../lib/loadBalancingText";
import { Icon, type IconName } from "../components/icons";
import { Pill } from "../components/ui";
import { BrokerSetting } from "./BrokerSetting";
import { GeneralSettings, LocalApiSettings, T3CodeSettings } from "./GeneralSettings";
import { GitHubSettings } from "./GitHubSettings";
import { MachinePreferences } from "./MachinePreferences";

type SectionId = "general" | "github" | "broker" | "t3" | "machines" | "api";

interface NavItem {
  id: SectionId;
  label: string;
  icon: IconName;
  badge?: string;
}

export function Settings() {
  const { data: config } = useConfig();
  const { data: view } = useFleet();
  const [current, setCurrent] = useState<SectionId>("general");
  const navId = useId();
  if (!config || !view) return null;

  const githubIssues = view.orgs.reduce(
    (n, o) => n + (o.error ? 1 : 0) + o.jobScanIssues.length,
    0,
  );
  const brokerBadge =
    view.broker.state === "current"
      ? "Connected"
      : view.broker.state === "failed"
        ? "Error"
        : view.broker.state === "checking"
          ? "Checking"
          : "Not set up";

  const items: NavItem[] = [
    { id: "general", label: "General", icon: "settings" },
    {
      id: "github",
      label: "GitHub",
      icon: "runner",
      badge: githubIssues > 0 ? `${githubIssues} ${githubIssues === 1 ? "issue" : "issues"}` : undefined,
    },
    { id: "broker", label: LB_TEXT.title, icon: "balance", badge: brokerBadge },
    { id: "t3", label: "T3 Code", icon: "agent" },
    { id: "machines", label: "Machine labels", icon: "machine" },
    { id: "api", label: "Local API", icon: "server", badge: config.localApi ? "On" : "Off" },
  ];

  const panels: Record<SectionId, ReactNode> = {
    general: <GeneralSettings config={config} inventoryPath={view.plan.inventoryPath} />,
    github: <GitHubSettings orgs={config.orgs} status={view.orgs} view={view} />,
    broker: (
      <div>
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="text-[13px] font-semibold">{LB_TEXT.title}</h2>
          {view.broker.state === "current" ? (
            <Pill tone="ok">Connected</Pill>
          ) : view.broker.state === "failed" ? (
            <Pill tone="bad">Read failed</Pill>
          ) : view.broker.state === "checking" ? (
            <Pill tone="muted" hollow>Checking</Pill>
          ) : (
            <Pill tone="muted" hollow>Not set up</Pill>
          )}
        </div>
        <p className="mt-1 text-[12px] text-ink-2">
          Connects the Load balancing view to your Fleet thread broker. You can also set this up directly on the Load balancing page.
        </p>
        <div className="mt-3">
          <BrokerSetting saved={config.broker} view={view} embedded />
        </div>
      </div>
    ),
    t3: <T3CodeSettings saved={config.t3Project} />,
    machines: (
      <>
        <h2 className="text-[13px] font-semibold">Machine labels</h2>
        <p className="mt-1 text-[12px] text-ink-2">
          Personal nicknames and notes, saved only on this Mac. Host addresses and SSH checks live in <code className="mono">inventory/fleet.toml</code>.
        </p>
        <MachinePreferences view={view} />
      </>
    ),
    api: <LocalApiSettings enabled={config.localApi} />,
  };

  return (
    <div className="flex h-full min-w-0 bg-bg">
      <nav
        role="tablist"
        aria-orientation="vertical"
        aria-label="Settings sections"
        className="flex w-[232px] shrink-0 flex-col gap-0.5 border-r border-line bg-sidebar p-2.5"
      >
        {items.map((item, index) => {
          const selected = current === item.id;
          return (
            <button
              key={item.id}
              id={`${navId}-tab-${item.id}`}
              type="button"
              role="tab"
              aria-selected={selected}
              aria-controls={`${navId}-panel-${item.id}`}
              tabIndex={selected ? 0 : -1}
              onClick={() => setCurrent(item.id)}
              onKeyDown={(event) => {
                const next =
                  event.key === "ArrowDown"
                    ? (index + 1) % items.length
                    : event.key === "ArrowUp"
                      ? (index - 1 + items.length) % items.length
                      : event.key === "Home"
                        ? 0
                        : event.key === "End"
                          ? items.length - 1
                          : null;
                if (next === null) return;
                event.preventDefault();
                setCurrent(items[next].id);
                document.getElementById(`${navId}-tab-${items[next].id}`)?.focus();
              }}
              className={`flex h-8 w-full items-center gap-2 rounded-[6px] px-2.5 text-left text-[12.5px] focus-visible:ring-2 focus-visible:ring-accent ${
                selected ? "bg-selected font-medium text-ink" : "text-ink-2 hover:bg-hover hover:text-ink"
              }`}
            >
              <span className={`flex size-4 shrink-0 items-center justify-center ${selected ? "text-ink" : "text-ink-2"}`}>
                <Icon name={item.icon} size={13} />
              </span>
              <span className="min-w-0 flex-1 truncate">{item.label}</span>
              {item.badge && (
                <span className="shrink-0 text-[11px] text-ink-3 tabular">{item.badge}</span>
              )}
            </button>
          );
        })}
      </nav>
      <div className="min-h-0 min-w-0 flex-1">
        {items.map((item) => (
          <section
            key={item.id}
            id={`${navId}-panel-${item.id}`}
            role="tabpanel"
            aria-labelledby={`${navId}-tab-${item.id}`}
            hidden={current !== item.id}
            className="scroll h-full px-6 py-5"
          >
            {panels[item.id]}
          </section>
        ))}
      </div>
    </div>
  );
}
