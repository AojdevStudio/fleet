// Starts a verify run again when GitHub never gave its job a macOS runner.
//
// GitHub cancels a hosted job that finds no runner in 15 minutes. No step ran, but the run reads
// as failed and the required check blocks the merge. From 2026-11-30 to 2026-12-24 that was 50
// jobs, against 7 that ran and failed. Second attempts found no runner 8 times in 23, third
// attempts once in 6, so MAX_ATTEMPTS leaves room for three retries.
//
// It never turns a check green. Only a verify run that passes does. A failed step, a run a person
// cancelled and a run a newer push replaced are left alone.
//
// Usage: node scripts/verify-retry/verify-retry.mjs   (in .github/workflows/verify-retry.yml)
import { appendFileSync, readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export const MAX_ATTEMPTS = 4;
const NO_RUNNER = /^The job was not acquired by Runner of type hosted\b/;

/** True only when GitHub itself says it found no runner, and nothing in the job ran. */
export function starved(job, messages) {
  return job.conclusion === "cancelled" && !job.runner_id && job.steps.length === 0 && messages.some((m) => NO_RUNNER.test(m));
}

/**
 * What to do with a finished verify run.
 * @param run the run as it is now
 * @param attempt the attempt that finished
 * @param jobs that attempt's jobs, each with `starved`
 * @param newer true when a later run exists for the same branch
 */
export function decide({ run, attempt, jobs, newer }) {
  const red = jobs.filter((job) => job.conclusion !== "success" && job.conclusion !== "skipped");
  if (red.length === 0) return { retry: false, why: "No job failed." };
  const ran = red.filter((job) => !job.starved);
  if (ran.length > 0) return { retry: false, why: `This is a real result, not a missing runner: ${ran.map((j) => `${j.name} (${j.conclusion})`).join(", ")}.` };
  if (run.status !== "completed" || run.run_attempt !== attempt) return { retry: false, why: `Attempt ${run.run_attempt} was already started.` };
  if (newer) return { retry: false, why: "A newer push has its own verify run." };
  if (attempt >= MAX_ATTEMPTS) {
    // Earlier attempts were not read, and one that somebody started again may have run and failed.
    return { retry: false, exhausted: true, why: `NOT RUN. GitHub had no macOS runner in attempt ${attempt}, the last one this starts, so this attempt checked nothing. Its red result says nothing about the code. An earlier attempt may. Start it again with: gh run rerun ${run.id}` };
  }
  return { retry: true, why: `NOT RUN. GitHub had no macOS runner in attempt ${attempt}. Starting attempt ${attempt + 1} of ${MAX_ATTEMPTS}.` };
}

async function main() {
  const { GITHUB_API_URL, GITHUB_REPOSITORY, GITHUB_TOKEN, GITHUB_EVENT_PATH, GITHUB_STEP_SUMMARY } = process.env;
  const api = async (path, method = "GET") => {
    const response = await fetch(`${GITHUB_API_URL}/repos/${GITHUB_REPOSITORY}/${path}`, {
      method,
      headers: { authorization: `Bearer ${GITHUB_TOKEN}`, accept: "application/vnd.github+json", "x-github-api-version": "2022-11-28" },
      signal: AbortSignal.timeout(30_000),
    });
    // An answer it cannot read must not look like "nothing to do".
    if (!response.ok) throw new Error(`${method} ${path} answered ${response.status}: ${(await response.text()).slice(0, 300)}`);
    return method === "GET" ? response.json() : undefined;
  };

  const { id, run_attempt: attempt } = JSON.parse(readFileSync(GITHUB_EVENT_PATH, "utf8")).workflow_run;
  const { jobs, total_count: total } = await api(`actions/runs/${id}/attempts/${attempt}/jobs?per_page=100`);
  if (!jobs?.length || jobs.length !== total) throw new Error(`GitHub listed ${jobs?.length} of ${total} jobs, so the result is unknown`);
  for (const job of jobs) {
    const messages = job.conclusion === "cancelled" ? (await api(`check-runs/${job.id}/annotations`)).map((a) => a.message) : [];
    job.starved = starved(job, messages);
  }
  const run = await api(`actions/runs/${id}`);
  // A push run is alone in its group. A pull request's runs share one, and only the newest counts.
  let newer = false;
  if (run.event === "pull_request") {
    const branch = encodeURIComponent(run.head_branch);
    const { workflow_runs } = await api(`actions/workflows/${run.workflow_id}/runs?event=pull_request&branch=${branch}&per_page=50`);
    newer = workflow_runs.some((r) => r.head_repository?.id === run.head_repository?.id && r.run_number > run.run_number);
  }

  const decision = decide({ run, attempt, jobs, newer });
  if (decision.retry) await api(`actions/runs/${id}/rerun`, "POST");
  console.log(decision.why);
  if (decision.exhausted) console.log(`::error title=Verify did not run::${decision.why}`);
  if (GITHUB_STEP_SUMMARY) appendFileSync(GITHUB_STEP_SUMMARY, `${decision.why}\n`);
  // Red here too, so running out of retries is seen on its own.
  if (decision.exhausted) process.exitCode = 1;
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) await main();
