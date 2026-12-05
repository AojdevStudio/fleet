import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { FleetView } from "../../bindings/FleetView";
import type { JobView } from "../../bindings/JobView";
import { commands, isLive } from "../../lib/tauri";
import { ErrorText } from "../ui";
import { Icon } from "../icons";

/** Where priority applies. Shown beside lists with a Prioritize toggle. */
export const PRIORITY_NOTE =
  "Prioritize adds the fleet-priority label to a job's pull request. On the shared runner-up pools, its jobs then go ahead of other repositories' jobs. It takes up to a minute to count. Among one repository's jobs, and on per-repository runners, GitHub still picks the order.";

/** Whether any job in the list can show a Prioritize toggle. */
export function anyFromPullRequest(jobs: JobView[]): boolean {
  return jobs.some((j) => j.pullRequest.kind !== "none");
}

/**
 * The Prioritize toggle for a job from an open pull request. Pressed, it is the marker that the
 * pull request carries fleet-priority. Jobs not from a pull request show nothing.
 */
export function Priority({ view, org, job }: { view: FleetView; org: string | null; job: JobView }) {
  const qc = useQueryClient();
  const pr = job.pullRequest;
  const toggle = useMutation({
    mutationFn: ({ org, number, prioritized }: { org: string; number: number; prioritized: boolean }) =>
      commands.setPullRequestPriority(org, job.repo, number, prioritized),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["fleet"] }),
  });
  if (pr.kind === "none") return null;
  if (pr.kind === "unknown") {
    return <span className="text-[11.5px] whitespace-nowrap text-ink-3" title={pr.reason}>Priority unknown</span>;
  }
  const live = isLive(view) && org !== null;
  const title = !live
    ? `Pull request #${pr.number}${pr.prioritized ? " has the fleet-priority label" : ""}. Prioritize works in the desktop app with live data.`
    : pr.prioritized
      ? `Pull request #${pr.number} has the fleet-priority label. Click to remove it.`
      : `Add the fleet-priority label to pull request #${pr.number}. Its jobs go ahead of other repositories' jobs on the shared pools. It takes up to a minute to count.`;
  const look = pr.prioritized
    ? "border-accent/40 bg-accent/10 text-accent"
    : "border-line bg-card text-ink-2 hover:bg-hover hover:text-ink";
  return (
    <span className="inline-flex max-w-[260px] flex-col items-end gap-1">
      <button type="button" aria-pressed={pr.prioritized} title={title}
        disabled={!live || toggle.isPending}
        onClick={() => org !== null && toggle.mutate({ org, number: pr.number, prioritized: !pr.prioritized })}
        className={`inline-flex h-[22px] shrink-0 items-center gap-1 rounded-[6px] border px-1.5 text-[11.5px] font-medium whitespace-nowrap transition-colors disabled:cursor-default ${look} ${live ? "" : "opacity-80"}`}>
        <Icon name="priority" size={11} />
        {toggle.isPending ? "Saving…" : pr.prioritized ? "Prioritized" : "Prioritize"}
      </button>
      {toggle.isError && <ErrorText error={toggle.error} className="text-right" />}
    </span>
  );
}
