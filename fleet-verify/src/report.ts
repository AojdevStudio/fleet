import type { Look, Seen, Sight } from "./sight";
import type { Judged, Outcome, Script } from "./verdict";

/** Removes private addresses, hosts, paths, emails and anything shaped like a credential. */
export function sanitize(text: string): string {
  return text
    .replace(/-----BEGIN [^-]+-----[\s\S]*?(-----END [^-]+-----|$)/g, "[removed key]")
    .replace(/\b(gh[a-z]_|github_pat_|sk-|xox[a-z]-|AKIA|eyJ)[\w.-]{8,}/g, "[removed token]")
    .replace(/\b(authorization|token|secret|password|api[-_]?key)(["']?\s*[:=]\s*["']?)(?:bearer\s+)?[^\s"',;]{6,}/gi, "$1$2[removed]")
    .replace(/https?:\/\/(?:localhost|127\.0\.0\.1|\[::1\])(?::\d+)?/g, "the app")
    .replace(/\b(?:10|127|192\.168|172\.(?:1[6-9]|2\d|3[01])|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7]))(?:\.\d{1,3}){2,3}\b/g, "[private address]")
    .replace(/\b[\w.-]+\.(?:ts\.net|internal|local|lan)\b/gi, "[private host]")
    .replace(/(?:\/Users|\/home|\/Volumes|\/root|\/srv)\/[^\s"'`<>)]*/g, "[private path]")
    .replace(/[\w.+-]+@[\w-]+\.[\w.-]+/g, "[email]")
    .replace(/\bfactory-cell-[\w-]+/g, "[disposable machine]");
}

/** Application text inside Markdown: no link, image, HTML, code or mention can start from it. */
export const markdown = (text: string) =>
  sanitize(text)
    .replace(/\s+/g, " ")
    .replace(/[\\`*_{}[\]()<>#|~!]/g, (c) => `&#${c.charCodeAt(0)};`)
    .replace(/@/g, "&#64;")
    .replace(/:\/\//g, "&#58;//")
    .slice(0, 2000);

const html = (value: unknown) =>
  sanitize(String(value)).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

export type LaneView = {
  name: string;
  model: string;
  minutes: string;
  turns: number;
  summary: string;
  sight: Sight;
  observations: Seen[];
  /** Pictures by code, for the codes the tester cited. */
  pictures: Map<string, Buffer>;
};
export type View = {
  repo: string;
  pr: number;
  head: string;
  base: string;
  jobId: string;
  outcome: Outcome;
  script: Script | string;
  recipe: string;
  lanes: LaneView[];
  frozen: { sha256: string; at: string } | undefined;
  timings: [string, string][];
  cell: string;
  videos: { name: string; url: string }[];
};

const VERDICT: Record<Judged["verdict"], string> = {
  regression: "Regression",
  existing: "Existing problem",
  test_setup: "Test setup",
  not_reproduced: "Not reproduced",
  not_judged: "Not judged",
};
const missedBy = (f: Judged) => (f.other ? "" : f.from === "explorer" ? "guided tester" : "explorer");
const where = (look: Look | undefined) => (look?.kind === "pdf" ? `${look.file}, page ${look.page} of ${look.of}` : "screen");

/** The GitHub check summary. Plain Markdown, with no picture and no private address. */
export function summary(view: View, link: string | undefined): string {
  const { outcome, script } = view;
  const row = (cells: string[]) => `| ${cells.join(" | ")} |`;
  const lines = [`Advisory result for \`${view.head}\`, compared with \`${view.base}\`. It never blocks a merge.`, ""];
  if (outcome.blocked.length) lines.push("**Blocked parts**", ...outcome.blocked.map((b) => `- ${markdown(b)}`), "");
  if (typeof script !== "string") {
    lines.push(`**Scripted checks:** ${script.head.filter((c) => c.ok).length} of ${script.head.length} pass on the new version.`);
    for (const c of outcome.checks.regressions) lines.push(`- Regression: ${markdown(`${c.id}. ${c.detail}`)}`);
    for (const c of outcome.checks.existing) lines.push(`- Existing problem: ${markdown(`${c.id}. ${c.detail}`)}`);
    const differ = script.pagesThatDiffer;
    lines.push(differ === null ? "- Page pictures could not be compared." : `- PDF pages that look different: ${differ.map((d) => d.page).join(", ") || "none"}.`, "");
  }
  if (outcome.findings.length)
    lines.push(
      row(["Finding", "Verdict", "Found by", "Missed by"]),
      row(["---", "---", "---", "---"]),
      ...outcome.findings.map((f) => row([`${f.id}: ${markdown(f.title)}`, VERDICT[f.verdict], f.from === "explorer" ? "explorer" : "guided tester", missedBy(f)])),
      "",
    );
  else lines.push("The testers reported no problems.", "");
  for (const lane of view.lanes)
    lines.push(`- ${lane.name}: ${lane.model}, ${lane.minutes} min, ${lane.sight.received.length} pictures received, ${lane.sight.cited.length} read back by code.`);
  lines.push(`- Teardown: ${view.cell}`);
  if (link) lines.push("", `[Private evidence and recording](${link})`);
  return lines.join("\n").slice(0, 60_000);
}

export function page(view: View): string {
  const { outcome, script } = view;
  const looks = new Map(view.lanes.flatMap((lane) => lane.sight.received.map((look) => [look.code, look] as const)));
  const shots = new Map(view.lanes.flatMap((lane) => [...lane.pictures]));
  const picture = (code: string) => {
    const bytes = shots.get(code);
    return bytes
      ? `<figure><img alt="Picture ${html(code)}" loading="lazy" src="data:image/png;base64,${bytes.toString("base64")}"><figcaption>${html(code)}: ${html(where(looks.get(code)))}</figcaption></figure>`
      : "";
  };
  const checkRows =
    typeof script === "string"
      ? `<p>${html(script)}</p>`
      : `<div class="wide"><table><tr><th>Check</th><th>New version</th><th>Old version</th></tr>${script.head
          .map((c) => {
            const before = script.base.find((b) => b.id === c.id);
            return `<tr><td>${html(c.id)}</td><td>${c.ok ? "pass" : "<b>FAIL</b>"}: ${html(c.detail)}</td><td>${before ? `${before.ok ? "pass" : "<b>FAIL</b>"}: ${html(before.detail)}` : "not reached"}</td></tr>`;
          })
          .join("")}</table></div><p>PDF pages that look different: ${html(script.pagesThatDiffer?.map((d) => `${d.page} (${d.percent}% of pixels)`).join(", ") || (script.pagesThatDiffer ? "none" : "not compared"))}.</p>`;
  return `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Fleet Verify ${html(view.head.slice(0, 8))}</title>
<style>body{font:16px/1.5 system-ui,sans-serif;max-width:60rem;margin:0 auto;padding:1rem;color:#111;background:#fff;overflow-wrap:anywhere}img{max-width:100%;border:1px solid #bbb}figure{margin:.75rem 0;max-width:26rem}table{border-collapse:collapse;width:100%}td,th{border:1px solid #ccc;padding:.4rem;text-align:left;vertical-align:top}.wide{overflow-x:auto}details{border-top:1px solid #ccc;padding:.5rem 0}summary{padding:.5rem 0;cursor:pointer}</style>
<h1>${html(outcome.title)}</h1>
<p>${html(view.repo)} pull request ${view.pr}. New version <code>${html(view.head)}</code>. Old version <code>${html(view.base)}</code>. Job <code>${html(view.jobId)}</code>.</p>
${outcome.blocked.length ? `<h2>Blocked parts</h2><ul>${outcome.blocked.map((b) => `<li>${html(b)}</li>`).join("")}</ul>` : ""}
<h2>Findings</h2>${
    outcome.findings
      .map(
        (f) =>
          `<details ${f.verdict === "regression" ? "open" : ""}><summary><b>${VERDICT[f.verdict]}</b> ${f.id}: ${html(f.title)}</summary><p>Found by the ${f.from === "explorer" ? "explorer" : "guided tester"}.${missedBy(f) ? ` Missed by the ${missedBy(f)}.` : ""} ${html(f.severity)}, ${html(f.certainty)}.</p><p><b>Steps:</b> ${html(f.steps)}</p><p><b>Expected:</b> ${html(f.expected)}</p><p><b>Saw:</b> ${html(f.actual)}</p>${f.pictures.map(picture).join("")}<p><b>Comparison:</b> ${html(f.reason)}</p>${f.compared.map(picture).join("")}</details>`,
      )
      .join("") || "<p>None.</p>"
  }
<h2>Scripted checks</h2>${checkRows}<p>Recipe: ${html(view.recipe)}</p>
<h2>What each tester saw</h2>${view.lanes
    .map(
      (lane) =>
        `<h3>${html(lane.name)}</h3><p>Model ${html(lane.model)}, ${html(lane.minutes)} minutes, ${lane.turns} turns. ${lane.sight.received.length} pictures received, ${lane.sight.cited.length} cited by the code drawn in them, ${lane.sight.invented.length} unknown codes, ${lane.sight.leaked.length} codes leaked as text.</p><p>${html(lane.summary)}</p>${lane.observations.map((o) => `<details><summary>${html(o.code)} (${html(where(looks.get(o.code)))}): ${html(o.seen)}</summary>${picture(o.code)}</details>`).join("")}`,
    )
    .join("")}
<h2>Recordings</h2><ul>${view.videos.map((v) => `<li><a href="${html(v.url)}">${html(v.name)}</a></li>`).join("") || "<li>None</li>"}</ul>
<h2>Run record</h2><p>${view.frozen ? `The explorer's report was frozen at ${html(view.frozen.at)}, before any comparison. SHA-256 <code>${html(view.frozen.sha256)}</code>.` : "The explorer made no report."}</p>
<ul>${view.timings.map(([what, took]) => `<li>${html(what)}: ${html(took)}</li>`).join("")}</ul><p>${html(view.cell)}</p></html>`;
}
