import { useQuery } from "@tanstack/react-query";
import type { FleetProjectReadiness } from "../../bindings/FleetProjectReadiness";
import type { FleetView } from "../../bindings/FleetView";
import { STEP_TEXT, projectGroups, readinessLabel, setupCommand } from "../../lib/projects";
import { commands } from "../../lib/tauri";
import { CopyValue } from "../CopyValue";
import { Icon } from "../icons";
import { Button, Callout, EmptyLine, Pill, Section, TimeAgo } from "../ui";
import { List, PageHeader } from "./shared";

/** One read, refused when the app answers for other settings than the page shows. */
export async function readFor<T>(revision: number, read: () => Promise<{ settingsRevision: number; view: T }>): Promise<T> {
  const answer = await read();
  if (answer.settingsRevision !== revision) throw new Error("The settings changed during the check. Check again.");
  return answer.view;
}

/** The app's one projects answer. Each read signs in to every machine, so with `auto` off only `refetch` starts one. */
export function useProjectsRead(revision: number, auto: boolean) {
  // The view's number names the settings on screen, so an answer read under any others never shows. It comes with the
  // same update as the demo banner.
  return useQuery({
    queryKey: ["projects", revision], queryFn: () => readFor(revision, commands.readProjects), enabled: auto,
    staleTime: 5 * 60_000, gcTime: Infinity, retry: false, refetchOnWindowFocus: false,
  });
}

/** Which machines can take placed work for each approved project, and why not. A first version: the layout will change. */
export function ProjectsDetail({ view }: { view: FleetView }) {
  // It reads when the page opens or someone asks, never on a timer.
  const read = useProjectsRead(view.settingsRevision, true);
  const shown = read.data;
  const checking = read.isFetching;
  return (
    <div>
      <PageHeader
        title="Projects"
        icon={<Icon name="layers" size={18} />}
        subtitle={
          checking ? "Checking every machine…"
          : shown?.state === "read" ? <>Last checked <TimeAgo iso={shown.readAt} /></>
          : "Machines that can take T3 work for each project"
        }
        actions={<Button small onClick={() => void read.refetch()} disabled={checking}>Check again</Button>}
      />
      {read.error && (
        <Callout tone="bad" title="The last check failed">
          <span className="selectable">{String(read.error)}</span>
          {shown?.state === "read" && <> The rows below are from the check before it.</>}
        </Callout>
      )}
      {shown?.state === "notSetUp" && !read.error && (
        <Callout tone="warn" title="No projects are approved yet">
          List the projects and machines in <span className="selectable break-all font-mono text-[12px]">{shown.path}</span>. Copy{" "}
          <span className="font-mono text-[12px]">projects.example.toml</span> to start.
        </Callout>
      )}
      {shown?.state === "read" && shown.rows.length === 0 && <EmptyLine>The approval file lists no project on any machine.</EmptyLine>}
      {shown?.state === "read" && projectGroups(shown.rows).map((group) => (
        <Section
          key={group.repository}
          title={group.repository.replace(/^github\.com\//, "")}
          action={<span className="text-[12px] text-ink-2">{group.ready} of {group.rows.length} ready</span>}
        >
          <List>{group.rows.map((row) => <MachineRow key={row.machine} row={row} path={shown.path} />)}</List>
        </Section>
      ))}
      {shown?.state === "read" && shown.rows.length > 0 && (
        <p className="mt-4 text-[12px] text-ink-2">
          Ready means the machine is prepared and allowed. The Fleet service still checks its load when T3 places a task.
        </p>
      )}
    </div>
  );
}

function MachineRow({ row, path }: { row: FleetProjectReadiness; path: string }) {
  const { text, tone } = readinessLabel(row);
  const command = setupCommand(row, path);
  const facts = [
    row.commit && `commit ${row.commit.slice(0, 8)}`,
    row.dirty > 0 && `${row.dirty} changed ${row.dirty === 1 ? "file" : "files"}, left alone`,
    row.models.length > 0 && row.models.join(", "),
  ].filter(Boolean);
  return (
    <div className="flex flex-col gap-1.5 border-b border-line px-3.5 py-3 text-[13px] last:border-b-0" data-project-row={`${row.repository} ${row.machine}`}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium selectable">{row.machine}</span>
        <Pill tone={tone}>{text}</Pill>
        {facts.length > 0 && <span className="min-w-0 break-words text-[12px] text-ink-2">{facts.join(" · ")}</span>}
      </div>
      {row.explanation.map((reason) => <p key={reason} className="break-words text-ink-2 selectable">{reason}</p>)}
      {row.steps.length > 0 && (
        <div className="text-ink-2">
          <p>Missing: {row.steps.map((step) => STEP_TEXT[step]).join(", then ")}.</p>
          <CopyValue value={command} label="setup command" className="mt-1"><span className="break-all font-mono text-[12px]">{command}</span></CopyValue>
        </div>
      )}
    </div>
  );
}
