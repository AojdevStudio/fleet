import { useState } from "react";
import type { FleetIssue } from "../../bindings/FleetIssue";
import type { FleetView } from "../../bindings/FleetView";
import type { QueuedJobView } from "../../bindings/QueuedJobView";
import { commands, isLive } from "../../lib/tauri";
import { issueBrief, issueRepo, issueSendKey, sendKey, stuckJobBrief, t3Title, useT3Sends, type T3Send } from "../../lib/t3";
import { CopyValue } from "../CopyValue";
import { Icon } from "../icons";
import { Button, ErrorText } from "../ui";

/** Hands a stuck job to a T3 Code agent thread, once. Demo data never starts a thread. */
export function SendToT3({ view, q }: { view: FleetView; q: QueuedJobView }) {
  const key = sendKey(q);
  const state = useT3Sends((s) => s.sends[key]);
  const send = useT3Sends((s) => s.send);
  const start = () => {
    const brief = stuckJobBrief(view, q, Date.now());
    void send(key, brief, () => isLive(view)
      ? commands.sendToT3(q.job.repo, t3Title(q), brief)
      : Promise.reject(new Error("Fleet starts T3 Code threads only from live data in the desktop app. Copy the brief instead.")));
  };
  return <T3SendControl state={state} onSend={start} />;
}

/** Hands a finding to a T3 Code agent thread, once per problem. Demo data never starts a thread. */
export function FixInT3({ view, issue }: { view: FleetView; issue: FleetIssue }) {
  const key = issueSendKey(issue);
  const state = useT3Sends((s) => s.sends[key]);
  const send = useT3Sends((s) => s.send);
  const start = () => {
    const brief = issueBrief(view, issue, Date.now());
    void send(key, brief, () => isLive(view)
      ? commands.sendIssueToT3(issueRepo(view, issue), issue.title, brief)
      : Promise.reject(new Error("Fleet starts T3 Code threads only from live data in the desktop app. Copy the brief instead.")));
  };
  return <T3SendControl state={state} onSend={start} label="Fix in T3 Code"
    title="Start a T3 Code thread that finds the cause of this item and fixes it" />;
}

/** Hands any setup or troubleshooting task to a T3 Code agent thread. */
export function FixWithAgent({
  view,
  sendKey: key,
  title,
  buildBrief,
  label = "Fix with agent",
  tooltip = "Start a T3 Code agent thread with this context",
}: {
  view: FleetView;
  sendKey: string;
  title: string;
  buildBrief: () => string;
  label?: string;
  tooltip?: string;
}) {
  const state = useT3Sends((s) => s.sends[key]);
  const send = useT3Sends((s) => s.send);
  const start = () => {
    const brief = buildBrief();
    void send(key, brief, () =>
      isLive(view)
        ? commands.sendIssueToT3(null, title, brief)
        : Promise.reject(new Error("Fleet starts T3 Code threads only from live data in the desktop app. Copy the brief instead.")),
    );
  };
  return <T3SendControl state={state} onSend={start} label={label} title={tooltip} icon={<Icon name="agent" size={13} />} />;
}

/** The button, or what happened to the send. */
export function T3SendControl({ state, onSend: start, label = "Send to T3", title = "Start a T3 Code thread that finds why this job is stuck and fixes it", icon }: {
  state: T3Send | undefined;
  onSend: () => void;
  label?: string;
  title?: string;
  icon?: React.ReactNode;
}) {
  if (state?.kind === "sent") {
    return <div className="flex min-w-0 flex-wrap items-center gap-1.5 text-[12px] text-ink-2" role="status">
      <span className="text-ok">Sent to T3.</span>
      <span>Thread</span>
      <CopyValue value={state.threadId} label="Thread id" className="font-mono" truncate />
      <OpenInT3 threadUrl={state.threadUrl} projectDir={state.projectDir} />
    </div>;
  }
  if (state?.kind === "failed" || state?.kind === "unconfirmed") {
    const failed = state.kind === "failed";
    return <div className="space-y-1.5">
      <p role="alert" className={`break-words text-[12px] selectable ${failed ? "text-bad" : "text-warn"}`}>{state.message}</p>
      <div className="flex flex-wrap items-center gap-2">
        {failed && <Button small onClick={start}>Try again</Button>}
        <CopyValue value={state.brief} label="Brief" className="text-[12px] text-ink-2">Copy brief</CopyValue>
      </div>
    </div>;
  }
  const sending = state?.kind === "sending";
  return <Button small disabled={sending} onClick={start} title={title}>
    {icon}
    {sending ? "Sending…" : label}
  </Button>;
}

function OpenInT3({ threadUrl, projectDir }: { threadUrl: string | null; projectDir: string }) {
  const [error, setError] = useState<unknown>(null);
  const open = () => {
    setError(null);
    commands.openT3Thread(threadUrl, projectDir).catch(setError);
  };
  return <>
    <Button small variant="ghost" onClick={open} title={threadUrl ? "Open the thread in T3 Code" : "Open the thread's project in the T3 Code app"}>Open in T3</Button>
    {error !== null && <ErrorText error={error} className="basis-full" />}
  </>;
}
