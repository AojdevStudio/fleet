"""Answer "which machines are healthy, and which have drifted?" from receipts.

    python3 report.py task plan.json <machine> <collector commit> <plan url> [<source>=<commit> ...]   print the task for that machine
    python3 report.py answer plan.json <run folder> [--now <time>] [--json]    print the answer

A run folder holds `attempts.json`, one entry per dispatch in order, and the receipts it names.
README.md describes both.
"""

import datetime
import hashlib
import json
from pathlib import Path
import re
import shlex
import sys

import collect
from collect import MAX_FINDINGS, SCHEMA, digest, is_unread, named_tips, now, planned_commits, stamp

# An attempt ends in one of these. Only "answered" can carry a receipt.
OUTCOMES = ("answered", "denied", "unavailable")
CLEAN = {"healthy", "match"}
STATES = CLEAN | {"fault", "drift", "unknown", "denied"}
FUTURE_SECONDS = 120
LATER = ". A later attempt was ignored."
# What reading a field of a damaged receipt can raise.
DAMAGE = (AttributeError, IndexError, KeyError, TypeError, ValueError)
MARK = "receipt-sha256: "
DENIED = "FLEET-READ-DENIED"


def when(text):
    return datetime.datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=datetime.timezone.utc)


def read_receipt(text):
    """The receipt in a saved reply, or ValueError when it is missing or was changed on the way."""
    body, mark, claimed = text.rpartition(MARK)
    if not mark:
        raise ValueError("the reply has no receipt hash")
    receipt = json.loads(body[body.index("{"): body.rindex("}") + 1])
    if digest(receipt) != claimed.split()[0].strip("`"):
        raise ValueError("the receipt does not match its hash")
    return receipt


def consistent(run):
    """A clean run exited 0 and found nothing. Any other run names what it found."""
    total = run["findings_total"]
    shown = len(run["findings"]) == min(total, MAX_FINDINGS) and 0 <= run["unread"] <= total
    clean = run["state"] in CLEAN
    hashed = re.fullmatch("[0-9a-f]{64}", run["findings_sha256"])
    return run["state"] in STATES and shown and hashed and clean == (total == 0) and (not clean or run["exit"] == 0)


def refuse(plan, plan_sha256, machine, receipt, run, tips):
    """Why this receipt does not answer for this machine and plan, or None."""
    if receipt.get("schema") != SCHEMA:
        return "the receipt has another format"
    if run is not None and receipt["run"] != run:
        return "the receipt is from another run"
    if receipt["machine"] != machine:
        return f"the receipt is for {receipt['machine']}"
    if not re.fullmatch(plan["machines"][machine]["hostname"], receipt["hostname"]):
        return f"the receipt ran on {receipt['hostname']}"
    if receipt["plan_sha256"] != plan_sha256:
        return "the receipt is for another plan"
    if receipt["collector_sha256"] != hashlib.sha256(Path(collect.__file__).read_bytes()).hexdigest():
        return "the receipt came from another collector"
    if receipt["sources"] != planned_commits(plan, tips):
        return "the receipt ran other source commits"
    if set(receipt["checks"]) != set(plan["checks"]):
        return "the receipt does not hold the planned checks"
    return None


def machine_answer(plan, plan_sha256, machine, attempts, receipts, at, tips):
    """One machine's state per check. Every way of not knowing keeps its own name."""

    def every(state, detail, **extra):
        return {name: {"state": state, "detail": detail, **extra} for name in plan["checks"]}

    if not attempts:
        return every("unknown", "never asked")
    # A denial is final, for the machine or for one check. A later answer means someone went around it, so it is not used.
    denied = next((attempt for attempt in attempts if attempt["outcome"] == "denied"), None)
    if denied:
        later = " A later attempt was ignored." if denied is not attempts[-1] else ""
        return every("denied", denied["detail"] + later, asked=denied["at"])
    rows = [attempt_rows(plan, plan_sha256, machine, attempt, receipts, at, every, tips) for attempt in attempts]
    answer = rows[-1]
    for earlier in reversed(rows[:-1]):  # so the first denial is the one that stays
        for name, row in earlier.items():
            if row["state"] == "denied":
                answer[name] = row | {"detail": row["detail"].removesuffix(LATER) + LATER}
    return answer


def settled(plan, name, row, last, tips):
    """What one row is worth beside the rest of the report. A refusal stays in every case."""
    if row["state"] == "denied":
        return row
    if last.get("tips", {}) != tips:
        return {"state": "unknown", "detail": "this machine was asked about other commits than the first one"}
    moved = last.get("moved", {source: "nobody looked at the branch again after the run" for source in tips})
    for source, reason in moved.items():
        used = any(f"{{src_{source.replace('-', '_')}}}" in arg for arg in plan["checks"][name]["argv"])
        if used and row["state"] == "drift":  # against the commit before, or against the one after: nobody can tell
            return row | {"state": "unknown", "detail": f"{reason}. It had read drift: {row['detail']}", "only_unread": False}
    return row


def attempt_rows(plan, plan_sha256, machine, last, receipts, at, every, tips):
    """What one attempt says about each check."""
    if last["outcome"] != "answered":
        return every("unavailable", last["detail"], asked=last["at"])
    try:
        receipt = read_receipt(receipts(last["receipt"]))
        problem = refuse(plan, plan_sha256, machine, receipt, last.get("run"), last.get("tips", {}))
        if not problem:
            return {name: settled(plan, name, check_answer(plan, receipt, name, at), last, tips) for name in plan["checks"]}
    except OSError:
        problem = "the saved reply is missing"
    except DAMAGE as error:
        problem = f"the receipt cannot be read: {error}"
    return every("unknown", problem, asked=last["at"])


def check_answer(plan, receipt, name, at):
    """One check's answer. A damaged result costs only its own check."""
    try:
        check = receipt["checks"][name]
        if not consistent(check) or not consistent(check["baseline"]):
            return {"state": "unknown", "detail": "the result or its baseline contradicts itself"}
        if check["guard"] not in ("kernel", "path") or not isinstance(check["ssh_attempts"], list):
            return {"state": "unknown", "detail": "the result does not say how SSH was blocked"}
        return current_row(plan, receipt, name, at)
    except DAMAGE as error:
        return {"state": "unknown", "detail": f"the result cannot be read: {error}"}


def current_row(plan, receipt, name, at):
    """One consistent check's state now."""
    check = receipt["checks"][name]
    # Only the config check can finish with facts unread, and then it exits 3.
    finished_unread = plan["checks"][name]["reader"] == "config-sync" and check["exit"] == 3 and all(map(is_unread, check["findings"]))
    age = (at - when(check["ended"])).total_seconds()
    baseline = check["baseline"]
    row = {
        "state": check["state"],
        "detail": "; ".join(check["findings"]),
        "ran": " ".join(check["argv"]),
        "on": receipt["hostname"],
        "at": check["ended"],
        "guard": check["guard"],
        "ssh_attempts": check["ssh_attempts"],
        "baseline": baseline["state"],
        "unread": check["unread"],
        "only_unread": check["state"] == "unknown" and finished_unread and 0 < check["unread"] == check["findings_total"],
        "same_as_baseline": all(check[key] == baseline[key] for key in ("state", "findings_sha256")),
    }
    if check["state"] == "denied":
        return row  # Neither age nor a wrong clock undoes a refusal.
    if age < -FUTURE_SECONDS:
        row |= {"state": "unknown", "detail": "the receipt is from the future", "only_unread": False}
    elif age > plan["max_age_minutes"] * 60:
        row |= {"state": "stale", "detail": f"was {check['state']} {int(age // 60)} minutes ago"}
    elif check["ssh_attempts"] and check["state"] in CLEAN:
        row |= {"state": "unknown", "detail": ssh_calls(check["ssh_attempts"])}
    return row


def build_answer(plan_bytes, attempts, receipts, at):
    """`receipts` reads one saved reply by name. It is not called for a machine that was denied."""
    plan = json.loads(plan_bytes)
    for attempt in attempts:
        if attempt["outcome"] not in OUTCOMES or attempt["machine"] not in plan["machines"]:
            raise ValueError(f"attempts.json has an entry the plan does not allow: {attempt}")
    plan_sha256 = hashlib.sha256(plan_bytes).hexdigest()
    # One report is about one set of commits, the first one asked about.
    tips = next((attempt["tips"] for attempt in attempts if "tips" in attempt), {})
    try:
        sources = planned_commits(plan, tips)
    except DAMAGE:
        sources = None  # and then no receipt fits
    machines = {
        machine: machine_answer(plan, plan_sha256, machine, [a for a in attempts if a["machine"] == machine], receipts, at, tips)
        for machine in plan["machines"]
    }
    return {"schema": "fleet-read-answer/v1", "at": stamp(at), "plan_sha256": plan_sha256, "sources": sources, "machines": machines}


def ssh_calls(names):
    """What the stand-ins on PATH recorded. A receipt holds at most MAX_FINDINGS, and blocked absolute paths and dials are not in it."""
    more = " or more" if len(names) >= MAX_FINDINGS else ""
    return f"{len(names)}{more} SSH calls recorded through PATH"


def cell(row):
    """The state, and for a check that only left facts unread, how many, so it does not look like a failure."""
    only_unread = row["state"] == "unknown" and row.get("only_unread")
    return f"**{row['state']}**" + (f", nothing found, {row['unread']} not read" if only_unread else "")


def markdown(answer):
    names = list(next(iter(answer["machines"].values())))
    commits = ", ".join(f"{name} {commit[:8]}" for name, commit in (answer.get("sources") or {}).items()) or "no commits that fit the plan"
    lines = [f"Answered {answer['at']}, plan {answer['plan_sha256'][:12]}, compared with {commits}.", "", f"| Machine | {' | '.join(names)} |", "| --- |" + " --- |" * len(names)]
    for machine, checks in answer["machines"].items():
        lines.append(f"| {machine} | " + " | ".join(cell(checks[name]) for name in names) + " |")
    lines.append("")
    for machine, checks in answer["machines"].items():
        for name, row in checks.items():
            proof = f" Ran `{row['ran']}` on {row['on']}, ended {row['at']}, SSH guard {row['guard']}, {ssh_calls(row['ssh_attempts'])}." if "ran" in row else ""
            parity = f" Unguarded baseline: {row['baseline']}{', same findings' if row['same_as_baseline'] else ', findings differ'}{', ' + str(row['unread']) + ' left unread' if row['unread'] else ''}." if "ran" in row else ""
            lines.append(f"- {machine} {name}: {row['state']}. {row['detail'].rstrip('.') + '.' if row['detail'] else ''}{proof}{parity}")
    return "\n".join(lines)


def task(plan, machine, commit, plan_url, run="", tips=None):
    """The whole task text for one machine. Both downloads name a commit and use GitHub's HTTPS API."""
    planned_commits(plan, tips or {})
    named = [f"{name}={tip}" for name, tip in (tips or {}).items()]
    workdir = plan["machines"][machine].get("workdir")
    collector = f"repos/AojdevStudio/fleet/contents/integrations/read-checks/collect.py?ref={commit}"
    if any(not value.isprintable() for value in (machine, collector, plan_url, run, workdir or "", *named)):
        raise ValueError("a plan value or address holds a line break or control character")
    folder = shlex.quote(workdir) if workdir else '"${TMPDIR:-/tmp}"'
    return f"""Read-only machine check. Start no agent, never use ssh, and change nothing. Run this as one shell command. It can take 3 minutes.

sh <<'EOS'
set -eu
PATH="$HOME/.bun/bin:/opt/homebrew/bin:$HOME/.local/bin:$HOME/.local/share/mise/shims:$PATH"
d=$(mktemp -d {folder}/fleet-read-task.XXXXXX)
trap 'rm -rf "$d"' EXIT
gh api -H 'Accept: application/vnd.github.raw' {shlex.quote(collector)} > "$d/collect.py"
gh api -H 'Accept: application/vnd.github.raw' {shlex.quote(plan_url)} > "$d/plan.json"
python3 -I "$d/collect.py" "$d/plan.json" {shlex.join([machine, run, *named])}
EOS

Return its complete output exactly, in one code block, and nothing else. If it is denied, return a first line `{DENIED}` and then that exact text. If it fails, return that exact text. Do not try again and do not try another way."""


if __name__ == "__main__":
    plan_file = Path(sys.argv[2]).read_bytes()
    if sys.argv[1] == "task":
        print(task(json.loads(plan_file), *sys.argv[3:6], tips=named_tips(sys.argv[6:])))
    else:
        folder = Path(sys.argv[3])
        entries = json.loads((folder / "attempts.json").read_text())
        moment = when(sys.argv[sys.argv.index("--now") + 1]) if "--now" in sys.argv else now()
        result = build_answer(plan_file, entries, lambda name: (folder / name).read_text(), moment)
        print(json.dumps(result, indent=1) if "--json" in sys.argv else markdown(result))
