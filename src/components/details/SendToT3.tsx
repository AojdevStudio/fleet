import type { FleetView } from "../../bindings/FleetView";
import type { QueuedJobView } from "../../bindings/QueuedJobView";
import { commands } from "../../lib/tauri";
import { sendKey, stuckJobBrief, t3Title, useT3Sends, type T3Send } from "../../lib/t3";
import { CopyValue } from "../CopyValue";
import { Button } from "../ui";

/** Hands a stuck job to a T3 Code agent thread, once. */
export function SendToT3({ view, q }: { view: FleetView; q: QueuedJobView }) {
  const key = sendKey(q);
  const state = useT3Sends((s) => s.sends[key]);
  const send = useT3Sends((s) => s.send);
  const start = () => {
    const brief = stuckJobBrief(view, q, Date.now());
    void send(key, brief, () => commands.sendToT3(q.job.repo, t3Title(q), brief));
  };
  return <T3SendControl state={state} onSend={start} />;
}

/** The button, or what happened to the send. */
export function T3SendControl({ state, onSend: start }: { state: T3Send | undefined; onSend: () => void }) {
  if (state?.kind === "sent") {
    return <div className="flex min-w-0 items-center gap-1.5 text-[12px] text-ink-2" role="status">
      <span className="text-ok">Sent to T3.</span>
      <span>Thread</span>
      <CopyValue value={state.threadId} label="Thread id" className="font-mono" truncate />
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
  return <Button small disabled={sending} onClick={start}
    title="Start a T3 Code thread that finds why this job is stuck and fixes it">
    {sending ? "Sending…" : "Send to T3"}
  </Button>;
}
