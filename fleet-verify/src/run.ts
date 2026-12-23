import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { type AgentRun, type Model, type Report, runTester, SCHEMAS, type Triage } from "./agent";
import { type CellShell, createCell, findCell, stopCell } from "./cell";
import type { Config } from "./config";
import { exec } from "./exec";
import type { CheckUpdate, Repo } from "./github";
import type { Job, PinnedJob } from "./jobs";
import { type LaneView, markdown, page, sanitize, summary, type View } from "./report";
import { picturesIn, type Seen } from "./sight";
import { decide, type Lane, numbered, type Script } from "./verdict";

const CELL_FILES = join(import.meta.dirname, "..", "cell");
const REMOTE = "/home/agent/fleet-verify";
const MINUTE = 60_000;
const reason = (error: unknown) => (error instanceof Error ? error.message : String(error));
const lane = async <T>(work: Promise<AgentRun<T>>): Promise<Lane<T>> =>
  work.then(
    (run) => ({ ok: true, run }),
    (error) => ({ ok: false, why: reason(error).split("\n")[0]?.slice(0, 300) ?? "failed" }),
  );

export const keyDirOf = (config: Config, jobId: string) => join(config.stateDir, "evidence", jobId, "key");

/** Runs one job from an empty Cell to the text of its check. It never throws: a failure becomes a blocked result. */
export async function runJob(
  config: Config,
  model: Model,
  job: PinnedJob,
  repo: Repo,
  update: (change: Partial<Job>) => void,
  log: (message: string) => void,
): Promise<CheckUpdate> {
  const dir = join(config.stateDir, "evidence", job.id);
  const keyDir = keyDirOf(config, job.id);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const timings: [string, string][] = [];
  const timed = async <T>(what: string, work: () => Promise<T>): Promise<T> => {
    const start = Date.now();
    try {
      return await work();
    } finally {
      timings.push([what, `${Math.round((Date.now() - start) / 1000)} s`]);
      log(`job ${job.id}: ${what} took ${timings.at(-1)?.[1]}`);
    }
  };
  const say = (title: string) =>
    repo
      .updateCheck(job.checkId, { status: "in_progress", title, summary: `Advisory run for \`${job.head}\`.` })
      .catch((error) => log(`job ${job.id}: ${reason(error)}`));

  let result: Awaited<ReturnType<typeof verify>> | undefined;
  let failure: string | undefined;
  try {
    await say("Preparing a disposable machine");
    const shell = await timed("Create the Cell", () => createCell(config, job.id, keyDir, (cell) => update({ cell })));
    result = await verify(config, model, job, repo, shell, dir, timed, say);
  } catch (error) {
    failure = sanitize(reason(error)).slice(0, 1000);
    log(`job ${job.id} blocked: ${failure}`);
  }

  const lost: string[] = [];
  let cell = "No disposable machine was created.";
  try {
    const made = job.cell ?? (await findCell(config, job.id));
    if (made) {
      update({ cell: made });
      update({ cell: await timed("Stop the Cell", () => stopCell(config, made, keyDir)) });
      cell = "The disposable machine is stopped. Its disk waits for a person to approve its removal.";
    }
    rmSync(keyDir, { recursive: true, force: true });
    update({ cleanup: false });
  } catch (error) {
    // The key stays, so the service can try again.
    log(`job ${job.id}: ${reason(error)}`);
    cell = "The disposable machine was not confirmed stopped, so a person must check it.";
    lost.push("cleanup: the disposable machine was not confirmed stopped");
  }

  if (!result) {
    const text = markdown(failure ?? "unknown reason");
    return {
      status: "completed",
      conclusion: "neutral",
      title: "Blocked: nothing was verified",
      summary: `The run for \`${job.head}\` stopped early: ${text}\n\n${cell}`,
    };
  }
  const { lanes, ...rest } = result;
  const judge = () => decide(rest.script, rest.explorer, rest.guide, rest.triage, lost);
  const view: View = { ...rest, lanes, outcome: judge(), repo: job.repo, pr: job.pr, head: job.head, base: job.base, jobId: job.id, timings, cell, videos: [] };
  let link: string | undefined;
  try {
    const empty = await uploadVideos(config, view, dir);
    if (empty.length) lost.push(`evidence: empty recording of: ${empty.join("; ")}`);
    const expected = VIDEOS.filter(([name]) => name !== "comparison" || rest.triage).map(([name]) => name);
    const missing = expected.filter((name) => !view.videos.some((video) => video.name === name));
    if (missing.length) lost.push(`evidence: no recording of: ${missing.join("; ")}`);
    view.outcome = judge();
    link = await uploadPage(config, view, dir);
  } catch (error) {
    log(`job ${job.id}: ${reason(error)}`);
    lost.push("evidence: it was not uploaded");
    view.outcome = judge();
  }
  const { conclusion, title } = view.outcome;
  return { status: "completed", conclusion, title, summary: summary(view, link), detailsUrl: link };
}

async function verify(
  config: Config,
  model: Model,
  job: PinnedJob,
  repo: Repo,
  shell: CellShell,
  dir: string,
  timed: <T>(what: string, work: () => Promise<T>) => Promise<T>,
  say: (title: string) => Promise<void>,
) {
  const target = config.targets[job.repo];
  if (!target) throw new Error("The repository has no recipe.");
  // Only the commit the PR branched from can supply test guidance. The PR's own copy is never read.
  const skill = await repo.fileAt(job.base, `${target.skill}/SKILL.md`);
  const recipe = `${basename(target.recipe)}${skill ? `, with the verification skill at ${job.base.slice(0, 8)}` : " (the old version has no verification skill)"}`;

  await timed("Build both versions", async () => {
    const stage = join(dir, "stage");
    cpSync(CELL_FILES, stage, { recursive: true, filter: (path) => basename(path) !== "node_modules" });
    cpSync(target.recipe, join(stage, "tester", "recipe"), { recursive: true });
    const files = await exec("tar", ["--no-xattrs", "--no-mac-metadata", "-C", stage, "-cf", "-", "."]);
    rmSync(stage, { recursive: true });
    await shell.run(`mkdir ${REMOTE} && tar -xf - -C ${REMOTE} && ${REMOTE}/cell.sh prepare`, { input: files, timeoutMs: 5 * MINUTE });
    for (const [name, sha] of [["base", job.base], ["head", job.head]] as const) {
      const unpacked = await shell.run(`${REMOTE}/cell.sh build ${name}`, { input: await repo.tarball(sha), timeoutMs: 10 * MINUTE });
      if (unpacked.toString().trim() !== sha) throw new Error(`The Cell unpacked another commit than ${sha}.`);
    }
  });

  // Each tester gets its own copy of the app with an empty database, so no one sees another's work.
  const start = async (build: "base" | "head", session: string, port: number) => {
    await shell.run(`${REMOTE}/cell.sh start ${build} ${session} ${port}`, { timeoutMs: 2 * MINUTE });
    return `http://localhost:${port}`;
  };
  const read = (name: string) => readFileSync(join(target.recipe, name), "utf8");
  const tester = <T extends { observations: Seen[] }>(session: string, sites: Record<string, string>, prompt: string, schema: object, minutes: number) =>
    lane(runTester<T>({ shell, model, session, sites, prompt, schema, outDir: join(dir, session), timeoutMs: minutes * MINUTE }));

  await say("Testing: scripted checks and independent exploration");
  const explore = async (): Promise<Lane<Report>> => {
    const site = await start("head", "explore", 3001);
    return tester("explore", { app: site }, read("goal.md").replaceAll("{{SITE}}", site), SCHEMAS.explore, 30);
  };
  const guided = async (): Promise<{ script: Script | string; guide: Lane<Report> }> => {
    const base = await start("base", "guided", 3011);
    const head = await start("head", "guided", 3012);
    let script: Script | string;
    try {
      await timed("Scripted checks", () =>
        shell.run(`cd ${REMOTE}/tester && node recipe/guided.mjs recipe/goal.md ${REMOTE}/sessions/guided ${base} ${head}`, { timeoutMs: 8 * MINUTE }),
      );
      // Copied now, before a tester opens the app: a later download could take a name of the old version.
      await shell.run(`cd ${REMOTE}/sessions && mkdir -p triage/files && cp guided/files/*.pdf triage/files/ 2>/dev/null; true`);
      script = JSON.parse((await shell.run(`cat ${REMOTE}/sessions/guided/results.json`)).toString()) as Script;
    } catch (error) {
      script = sanitize(reason(error)).slice(0, 500);
    }
    const prompt = [
      read("guide.md").replaceAll("{{HEAD}}", head).replaceAll("{{BASE}}", base),
      skill ? `The project's own verification notes, from the old version:\n\n${skill}` : "",
      `The script's results:\n\n${JSON.stringify(script, null, 1)}`,
    ].join("\n\n");
    return { script, guide: await tester("guided", { base, head }, prompt, SCHEMAS.guided, 20) };
  };
  const [explorer, { script, guide }] = await Promise.all([
    timed("Independent exploration", explore),
    timed("Guided testing", guided),
  ]);

  // Freeze the explorer's report before anything compares it with the guided results.
  let frozen: View["frozen"];
  if (explorer.ok) {
    const bytes = JSON.stringify(explorer.run.answer, null, 1);
    frozen = { sha256: createHash("sha256").update(bytes).digest("hex"), at: new Date().toISOString() };
    writeFileSync(join(dir, "explorer-frozen.json"), bytes, { mode: 0o400 });
    writeFileSync(join(dir, "explorer-frozen.sha256"), `${frozen.sha256}  explorer-frozen.json\n${frozen.at}\n`, { mode: 0o400 });
  }

  const findings = numbered(explorer.ok ? explorer.run.answer : undefined, guide.ok ? guide.run.answer : undefined);
  let triage: Lane<Triage> | undefined;
  if (findings.length) {
    await say("Comparing findings with the old version");
    triage = await timed("Comparison", async () => {
      const sites = { old: await start("base", "triage", 3021), new: await start("head", "triage", 3022) };
      await shell.run(
        `cd ${REMOTE}/sessions && mkdir -p triage/files; for f in explore/files/*.pdf; do test -f "$f" && cp "$f" "triage/files/explorer-$(basename "$f")"; done; true`,
      );
      const prompt = `Two testers reported problems in a new version of a web app. Decide for each report whether the problem is new.

The old version runs at ${sites.old} and the new version at ${sites.new}. Files named base-* were made by the old version and head-* by the new version, from identical input. Files named explorer-* are what the explorer downloaded from the new version.

For every report, look at the matching picture or repeat the steps in both versions, then answer with its id in \`finding\`:
- regression: the new version has it and the old version does not.
- existing: both versions have it.
- test_setup: it comes from the sample data or this test machine, not from the app.
- not_reproduced: you could not see it in the new version.
For regression and existing, cite at least one picture of the old version and one of the new version. For the others, cite one of the new version. A verdict without them does not count.
Set also_found_by_other_tester to true only when the other tester reported the same problem. Judge only from what you see, never from how sure the report sounds.

${JSON.stringify(findings, null, 1)}`;
      return tester<Triage>("triage", sites, prompt, SCHEMAS.triage, 30);
    });
  }

  const lanes: LaneView[] = [];
  const add = (name: string, session: string, from: Lane<Report> | Lane<Triage> | undefined) => {
    if (!from?.ok) return;
    const { run } = from;
    const pictures = picturesIn(readFileSync(join(dir, session, "transcript.jsonl"), "utf8"));
    const cited = new Set(run.sight.cited);
    lanes.push({
      name,
      model: run.model,
      minutes: ((Date.parse(run.endedAt) - Date.parse(run.startedAt)) / MINUTE).toFixed(1),
      turns: run.turns,
      summary: "summary" in run.answer ? run.answer.summary : "",
      sight: run.sight,
      observations: run.answer.observations,
      pictures: new Map(run.sight.received.filter((look) => cited.has(look.code)).map((look) => [look.code, pictures.get(look.sha256) as Buffer])),
    });
  };
  add("Independent explorer", "explore", explorer);
  add("Guided tester", "guided", guide);
  add("Comparison", "triage", triage);
  return { explorer, guide, triage, script, recipe, lanes, frozen };
}

/** Uploads one file to private storage. Raw transcripts are never uploaded. */
async function upload(config: Config, path: string): Promise<string> {
  const [program, ...args] = config.publish;
  if (!program) throw new Error("No upload command is configured.");
  const url = /https:\/\/\S+/.exec((await exec(program, [...args, path], { timeoutMs: 5 * MINUTE })).toString())?.[0];
  if (!url) throw new Error("The upload printed no address.");
  return url;
}

const VIDEOS = [
  ["explorer", "explore/session/video"],
  ["guided tester", "guided/session/video"],
  ["guided script, new version", "guided/session/video-head"],
  ["guided script, old version", "guided/session/video-base"],
  ["comparison", "triage/session/video"],
] as const;

/** Uploads every recording. Returns the names of those that are empty. */
async function uploadVideos(config: Config, view: View, dir: string): Promise<string[]> {
  const empty: string[] = [];
  const out = join(dir, "publish");
  mkdirSync(out, { recursive: true });
  for (const [name, folder] of VIDEOS) {
    const from = join(dir, folder);
    if (!existsSync(from)) continue;
    for (const [index, file] of readdirSync(from).filter((f) => f.endsWith(".webm")).entries()) {
      if (!statSync(join(from, file)).size) {
        empty.push(name);
        continue;
      }
      const path = join(out, `${view.head.slice(0, 12)}-${name.replace(/\W+/g, "-")}-${index + 1}.webm`);
      cpSync(join(from, file), path);
      view.videos.push({ name, url: await upload(config, path) });
    }
  }
  return empty;
}

async function uploadPage(config: Config, view: View, dir: string): Promise<string> {
  const path = join(dir, "publish", `fleet-verify-${view.head.slice(0, 12)}.html`);
  writeFileSync(path, page(view));
  return upload(config, path);
}
