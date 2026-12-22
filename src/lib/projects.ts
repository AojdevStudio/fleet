import type { FleetProjectReadiness } from "../bindings/FleetProjectReadiness";
import type { FleetProjectStep } from "../bindings/FleetProjectStep";
import type { Tone } from "./status";

/** Each step as it reads inside a sentence. */
export const STEP_TEXT: Record<FleetProjectStep, string> = {
  clone: "clone the repository",
  fetchCommit: "fetch the current commit",
  addToT3: "add the project to T3",
};

/**
 * A row's state in a word or two, and its color. A reason outranks a missing step, since setup alone won't make it
 * ready. "Not ready" says no more than that: the reason can be a full machine or a service that did not answer.
 */
export function readinessLabel(row: FleetProjectReadiness): { text: string; tone: Tone } {
  if (row.ready) return { text: "Ready", tone: "ok" };
  if (row.blocked) return { text: "Needs attention", tone: "bad" };
  if (row.reasons.length > 0) return { text: "Not ready", tone: "warn" };
  return { text: "Needs setup", tone: "warn" };
}

export interface ProjectGroup {
  repository: string;
  ready: number;
  rows: FleetProjectReadiness[];
}

/** Rows by repository, in the order the approval file lists them. */
export function projectGroups(rows: FleetProjectReadiness[]): ProjectGroup[] {
  const groups = new Map<string, ProjectGroup>();
  for (const row of rows) {
    const group = groups.get(row.repository) ?? { repository: row.repository, ready: 0, rows: [] };
    group.rows.push(row);
    if (row.ready) group.ready += 1;
    groups.set(row.repository, group);
  }
  return [...groups.values()];
}

/** Quoted for a shell when it holds anything but plain characters. */
function quoted(text: string): string {
  return /^[\w@%+=:,./-]+$/.test(text) ? text : `'${text.replaceAll("'", "'\\''")}'`;
}

/** The command that runs a row's missing steps, from the approval file the row came from. */
export function setupCommand(row: FleetProjectReadiness, path: string): string {
  const options = ["--file", path, "--machine", row.machine, "--repository", row.repository];
  return ["cargo run -q -p fleet --example projects -- apply", ...options.map(quoted)].join(" ");
}
