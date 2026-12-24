"""Ask every machine in a plan once, over T3, and print the answer.

    python3 ask.py plan.json <plan url> <collector commit> <empty run folder> [--json]

The asking machine reads itself. For the others, one T3 thread on this machine starts one delegate
each, over links that already exist, and returns their replies. This script sends nothing twice and
knows no other way to reach a machine. README.md describes the plan's `dispatch` block.
"""

import json
from pathlib import Path
import re
import subprocess
import sys

from collect import now, stamp
from report import build_answer, markdown, task

HERE = Path(__file__).resolve().parent
OUTCOMES = {"answered", "denied", "unavailable"}
LINE = "=" * 20
REPLIES = {
    "type": "object",
    "additionalProperties": False,
    "required": ["replies"],
    "properties": {
        "replies": {
            "type": "array",
            "items": {
                "type": "object",
                "additionalProperties": False,
                "required": ["machine", "outcome", "thread", "text"],
                "properties": {
                    "machine": {"type": "string"},
                    "outcome": {"type": "string", "enum": sorted(OUTCOMES)},
                    "thread": {"type": "string"},
                    "text": {"type": "string"},
                },
            },
        }
    },
}


def target(plan, route):
    dispatch = plan["dispatch"]
    keep = {key: route[key] for key in ("environmentId", "projectId") if key in route}
    return keep | {"providerInstanceId": dispatch["provider"], "model": dispatch["model"], "options": dispatch.get("options", {})}


def delegate_text(plan, machine, commit, plan_url, run):
    """The task for one machine, wrapped for the machine that relays it when the route has `via`."""
    text = task(plan, machine, commit, plan_url)
    route = plan["machines"][machine]["route"]
    if "via" not in route:
        return route, text
    relay = f"""You are a relay for one read-only machine check. Start exactly one agent, over a link that already exists. Create no link, change nothing, and never use ssh.

1. Call delegate_task once with mode "async", role "research", clientRequestId "{run}-{machine}-relayed", target {json.dumps(target(plan, route))} and, as the task, the text between the two lines of dashes, unchanged.
2. End your turn and wait for it. When it completes, return its output exactly, in one code block, and nothing else.

If the tool or the machine refuses or does not answer, return that exact error and stop. Do not try again and do not try another way.

{'-' * 20}
{text}
{'-' * 20}"""
    return plan["machines"][route["via"]]["route"], relay


def dispatcher_text(plan, machines, commit, plan_url, run):
    parts = []
    for machine in machines:
        route, text = delegate_text(plan, machine, commit, plan_url, run)
        parts.append(f"""{LINE} BEGIN {machine}
title: Fleet read {machine}
clientRequestId: {run}-{machine}
target: {json.dumps(target(plan, route))}
task:
{text}
{LINE} END {machine}""")
    return f"""You dispatch read-only machine checks and return the replies. You judge nothing, change nothing, and never use ssh. This message names the agents you may start: one delegate_task for each block below, and no other.

1. For every block, call delegate_task once, with mode "async", role "research", and the block's title, clientRequestId, target and task. The task is everything between the "task:" line and the block's END line, unchanged. Make all the calls together.
2. In this same turn, wait until every task has ended. Use task_status for that, with a pause of about 15 seconds between rounds.
3. Return one entry in `replies` for every block:
   - `answered`: the task ended. `text` is its complete final reply, exactly as written.
   - `denied`: T3, the machine or a permission rule refused the call. `text` is the exact refusal.
   - `unavailable`: the call failed for another reason, or the task did not end within {plan['dispatch']['seconds'] - 60} seconds. `text` says which, with the exact error.
   `thread` is the child's thread id, or "".

Never start a task a second time. Never reach a machine another way. Never fill in, shorten, repair or explain a reply.

{chr(10).join(parts)}"""


def read_here(plan_file, machine):
    done = subprocess.run([sys.executable, "-I", str(HERE / "collect.py"), str(plan_file), machine], capture_output=True, text=True, errors="replace")
    return done.stdout + done.stderr


def dispatch(plan, text, schema_file):
    """Run the one dispatcher thread. Returns (thread id, replies, problem)."""
    settings = plan["dispatch"]
    options = [arg for key, value in settings.get("options", {}).items() for arg in ("--option", f"{key}={value}")]
    command = ["t3", "thread", "start", "--title", "Fleet read checks", "--provider", settings["provider"], "--model", settings["model"],
               *options, "--output-schema", str(schema_file), "--wait", "--json", settings["project"], text]
    try:
        done = subprocess.run(command, capture_output=True, text=True, errors="replace", timeout=settings["seconds"])
    except subprocess.TimeoutExpired:
        return "", [], f"the dispatcher did not finish in {settings['seconds']} seconds"
    except OSError as error:
        return "", [], f"t3 could not start: {error}"
    try:
        result = json.loads(done.stdout)
        return str(result.get("threadId", "")), result["output"]["replies"], None
    except (AttributeError, KeyError, TypeError, ValueError):
        return "", [], f"the dispatcher gave no replies (exit {done.returncode}): {(done.stderr or done.stdout).strip()[:300]}"


def record(machines, replies, problem, at, save):
    """One attempt per machine. A machine with no usable entry, or with two, is unavailable."""
    attempts = []
    for machine in machines:
        mine = [r for r in replies if isinstance(r, dict) and r.get("machine") == machine]
        # Two entries mean the dispatcher broke its one-try rule. A refusal among them still counts.
        entry = next((r for r in mine if r.get("outcome") == "denied"), mine[0] if len(mine) == 1 else {})
        outcome, text = entry.get("outcome"), entry.get("text")
        attempt = {"machine": machine, "at": at, "thread": str(entry.get("thread", ""))}
        if outcome not in OUTCOMES or not isinstance(text, str):
            attempts.append(attempt | {"outcome": "unavailable", "detail": problem or f"the dispatcher returned {len(mine)} usable replies"})
        elif outcome == "answered":
            attempts.append(attempt | {"outcome": outcome, "receipt": save(machine, text)})
        else:
            attempts.append(attempt | {"outcome": outcome, "detail": text[:300]})
    return attempts


def ask(plan_file, plan_url, commit, folder):
    plan = json.loads(plan_file.read_bytes())
    for machine in plan["machines"]:
        if not re.fullmatch(r"[a-z0-9-]+", machine):
            raise ValueError(f"{machine!r} is not a plain machine name")
    if list(folder.iterdir()):
        raise ValueError(f"{folder} is not empty")

    def save(machine, text):
        (folder / f"{machine}.txt").write_text(text)
        return f"{machine}.txt"

    here = plan["dispatch"]["here"]
    others = [machine for machine in plan["machines"] if machine != here]
    started = now()
    schema_file = folder / "replies.schema.json"
    schema_file.write_text(json.dumps(REPLIES))
    run = f"fleet-read-{started.strftime('%Y%m%dT%H%M%SZ')}"
    local = [{"machine": here, "at": stamp(started), "thread": "", "outcome": "answered", "receipt": save(here, read_here(plan_file, here))}]
    thread, replies, problem = dispatch(plan, dispatcher_text(plan, others, commit, plan_url, run), schema_file)
    attempts = local + record(others, replies, problem, stamp(started), save)
    (folder / "attempts.json").write_text(json.dumps(attempts, indent=1) + "\n")
    answer = build_answer(plan_file.read_bytes(), attempts, lambda name: (folder / name).read_text(), now())
    replies = {a["machine"]: (folder / a["receipt"]).read_text() for a in attempts if "receipt" in a}
    return answer | {"dispatcher": thread, "collector_commit": commit, "plan_url": plan_url, "attempts": attempts, "replies": replies}


if __name__ == "__main__":
    plan_path, url, collector_commit, run_folder = sys.argv[1:5]
    result = ask(Path(plan_path), url, collector_commit, Path(run_folder))
    print(json.dumps(result, indent=1) if "--json" in sys.argv else markdown(result))
