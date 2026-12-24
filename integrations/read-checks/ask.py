"""Ask every machine in a plan once, over T3, and print the answer.

    python3 ask.py plan.json <plan url> <collector commit> <empty run folder> [--json]

The asking machine reads itself. For the others, one T3 thread on this machine starts one delegate
each, over links that already exist, and returns their replies. This script sends nothing twice and
knows no other way to reach a machine. README.md describes the plan's `dispatch` block.
"""

import json
from pathlib import Path
import re
import secrets
import socket
import subprocess
import sys

from collect import branch_tips, now, stamp
from report import DENIED, MARK, build_answer, markdown, task

HERE = Path(__file__).resolve().parent
OUTCOMES = {"answered", "denied", "unavailable"}
LINE = "=" * 20
# A reply with no receipt that says it was refused, in a refusal's own words.
REFUSED = re.compile(r"permission (was )?denied|access denied|not authorized|unauthorized|forbidden|not permitted|declined by|rejected by", re.I)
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


def delegate_text(plan, machine, commit, plan_url, run, tips):
    """The task for one machine, wrapped for the machine that relays it when the route has `via`."""
    text = task(plan, machine, commit, plan_url, run, tips)
    route = plan["machines"][machine]["route"]
    if "via" not in route:
        return route, text
    relay = f"""You are a relay for one read-only machine check. Start exactly one agent, over a link that already exists. Create no link, change nothing, and never use ssh.

1. Call delegate_task once with mode "async", role "research", clientRequestId "{run}-{machine}-relayed", target {json.dumps(target(plan, route))} and, as the task, the text between the two lines of dashes, unchanged.
2. End your turn and wait for it. When it completes, return its output exactly, in one code block, and nothing else.

If the tool or the machine refuses, return a first line `{DENIED}` and then the exact refusal. If it does not answer, return the exact error. Then stop. Do not try again and do not try another way.

{'-' * 20}
{text}
{'-' * 20}"""
    return plan["machines"][route["via"]]["route"], relay


def dispatcher_text(plan, machines, commit, plan_url, run, tips):
    parts = []
    for machine in machines:
        route, text = delegate_text(plan, machine, commit, plan_url, run, tips)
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


def read_here(plan_file, machine, run, tips):
    """This machine's own reply, in the shape the dispatcher returns."""
    done = subprocess.run([sys.executable, "-I", str(HERE / "collect.py"), str(plan_file), machine, run, *(f"{name}={tip}" for name, tip in tips.items())], capture_output=True, text=True, errors="replace")
    return {"machine": machine, "outcome": "answered" if done.returncode == 0 else "unavailable", "thread": "", "text": done.stdout + done.stderr}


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
    problem = f"the dispatcher failed (exit {done.returncode}): {(done.stderr or done.stdout).strip()[:300]}"
    try:
        result = json.loads(done.stdout)
        thread, replies = str(result.get("threadId", "")), result["output"]["replies"]
    except (AttributeError, KeyError, TypeError, ValueError):
        return "", [], problem
    replies = [r for r in replies if isinstance(r, dict)] if isinstance(replies, list) else []
    return thread, replies, problem if done.returncode != 0 else None


def record(machines, replies, problem, asked, save):
    """Every reply becomes an attempt, in order, so a refusal in any of them stays final.

    A machine needs exactly one usable reply from a dispatcher that did not fail. Otherwise the last
    attempt is `unavailable`, and only a refusal survives from the replies. `asked` is what every attempt
    of this run shares: when, the run id, and the branch tips.
    """
    attempts = []
    for machine in machines:
        used = 0
        for reply in replies:
            outcome, text = reply.get("outcome"), reply.get("text")
            if outcome == "denied" and not isinstance(text, str):
                text = ""
            if reply.get("machine") != machine or not isinstance(outcome, str) or outcome not in OUTCOMES or not isinstance(text, str):
                continue
            used += 1
            attempt = {"machine": machine, **asked, "thread": str(reply.get("thread", ""))}
            # A refusal in the reply's own words counts, whatever the dispatcher called it.
            if DENIED in text or (MARK not in text and REFUSED.search(text)):
                outcome = "denied"
            if outcome == "answered":
                attempts.append(attempt | {"outcome": outcome, "receipt": save(f"{machine}-{used}", text)})
            else:
                attempts.append(attempt | {"outcome": outcome, "detail": text.replace(DENIED, "").strip()[:300] or "no reason given"})
        if used != 1 or problem:
            detail = problem or f"the dispatcher returned {used} usable replies for this machine, not 1"
            attempts.append({"machine": machine, **asked, "thread": "", "outcome": "unavailable", "detail": detail})
    return attempts


def moves(plan, tips):
    """Followed branches that are not where they were when the run began, each with the reason."""
    try:
        later = branch_tips(plan)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired):
        return {name: "the branch could not be read again after the run" for name in tips}
    return {name: f"the branch moved from {tip[:8]} to {later[name][:8]} during the run" for name, tip in tips.items() if later[name] != tip}


def ask(plan_file, plan_url, commit, folder):
    plan = json.loads(plan_file.read_bytes())
    for machine in plan["machines"]:
        if not re.fullmatch(r"[a-z0-9-]+", machine):
            raise ValueError(f"{machine!r} is not a plain machine name")
    here = plan["dispatch"]["here"]
    host = socket.gethostname().split(".")[0]
    if not re.fullmatch(plan["machines"][here]["hostname"], host):
        raise ValueError(f"this machine is {host}, not {here}. Nothing was asked.")
    if list(folder.iterdir()):
        raise ValueError(f"{folder} is not empty")

    def save(name, text):
        (folder / f"{name}.txt").write_text(text, errors="replace")
        return f"{name}.txt"

    others = [machine for machine in plan["machines"] if machine != here]
    tips = branch_tips(plan)
    started = now()
    schema_file = folder / "replies.schema.json"
    schema_file.write_text(json.dumps(REPLIES))
    # Each receipt must carry this id, so a reply from an earlier run cannot pass for this one.
    run = f"fleet-read-{started.strftime('%Y%m%dT%H%M%SZ')}-{secrets.token_hex(8)}"
    asked = {"at": stamp(started), "run": run, "tips": tips}
    local = record([here], [read_here(plan_file, here, run, tips)], None, asked, save)
    thread, replies, problem = dispatch(plan, dispatcher_text(plan, others, commit, plan_url, run, tips), schema_file)
    attempts = local + record(others, replies, problem, asked, save)
    moved = moves(plan, tips)
    if moved:
        attempts = [attempt | {"moved": moved} for attempt in attempts]
    (folder / "attempts.json").write_text(json.dumps(attempts, indent=1) + "\n")
    answer = build_answer(plan_file.read_bytes(), attempts, lambda name: (folder / name).read_text(), now())
    texts = {a["receipt"]: (folder / a["receipt"]).read_text() for a in attempts if "receipt" in a}
    return answer | {"run": run, "dispatcher": thread, "collector_commit": commit, "plan_url": plan_url, "attempts": attempts, "replies": texts}


if __name__ == "__main__":
    plan_path, url, collector_commit, run_folder = sys.argv[1:5]
    result = ask(Path(plan_path), url, collector_commit, Path(run_folder))
    print(json.dumps(result, indent=1) if "--json" in sys.argv else markdown(result))
