"""Answer "which machines are healthy, and which have drifted?" from receipts.

    python3 report.py task plan.json <machine> <collector commit> <plan url>   print the task for that machine
    python3 report.py answer plan.json <run folder> [--now <time>] [--json]    print the answer

A run folder holds `attempts.json`, one entry per dispatch in order, and the receipts it names.
README.md describes both.
"""

import datetime
import hashlib
import json
from pathlib import Path
import sys

from collect import SCHEMA, digest, now, stamp

# An attempt ends in one of these. Only "answered" can carry a receipt.
OUTCOMES = ("answered", "denied", "unavailable")
CLEAN = {"healthy", "match"}
FUTURE_SECONDS = 120
MARK = "receipt-sha256: "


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


def refuse(plan, plan_sha256, machine, receipt):
    """Why this receipt does not answer for this machine and plan, or None."""
    if receipt.get("schema") != SCHEMA:
        return "the receipt has another format"
    if receipt["machine"] != machine:
        return f"the receipt is for {receipt['machine']}"
    if receipt["plan_sha256"] != plan_sha256:
        return "the receipt is for another plan"
    if receipt["sources"] != {name: source["commit"] for name, source in plan["sources"].items()}:
        return "the receipt ran other source commits"
    if set(receipt["checks"]) != set(plan["checks"]):
        return "the receipt does not hold the planned checks"
    return None


def is_unread(finding):
    """A fact the check says it could not read without SSH."""
    return finding.startswith("unknown ")


def same_facts(check, baseline):
    """The guarded run found what the unguarded one did, apart from the facts it names as unread."""
    found, known = ([f for f in run["findings"] if not is_unread(f)] for run in (check, baseline))
    only_unread = check["state"] == "unknown" and bool(check["findings"]) and not found
    return found == known and (check["state"] == baseline["state"] or only_unread)


def machine_answer(plan, plan_sha256, machine, attempts, receipts, at):
    """One machine's state per check. Every way of not knowing keeps its own name."""

    def every(state, detail, **extra):
        return {name: {"state": state, "detail": detail, **extra} for name in plan["checks"]}

    if not attempts:
        return every("unknown", "never asked")
    # A denial is final. A later answer means someone went around it, so it is not used.
    denied = next((attempt for attempt in attempts if attempt["outcome"] == "denied"), None)
    if denied:
        later = " A later attempt was ignored." if denied is not attempts[-1] else ""
        return every("denied", denied["detail"] + later, asked=denied["at"])
    last = attempts[-1]
    if last["outcome"] != "answered":
        return every("unavailable", last["detail"], asked=last["at"])
    try:
        receipt = read_receipt(receipts[last["receipt"]])
        problem = refuse(plan, plan_sha256, machine, receipt)
    except (KeyError, ValueError, IndexError, TypeError) as error:
        problem = str(error)
    if problem:
        return every("unknown", problem, asked=last["at"])

    answer = {}
    for name, check in receipt["checks"].items():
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
            "unread": sum(map(is_unread, check["findings"])),
            "same_as_baseline": same_facts(check, baseline),
        }
        if age < -FUTURE_SECONDS:
            row |= {"state": "unknown", "detail": "the receipt is from the future"}
        elif age > plan["max_age_minutes"] * 60:
            row |= {"state": "stale", "detail": f"was {check['state']} {int(age // 60)} minutes ago"}
        elif check["ssh_attempts"] and check["state"] in CLEAN:
            row |= {"state": "unknown", "detail": f"the check tried SSH {len(check['ssh_attempts'])} times"}
        answer[name] = row
    return answer


def build_answer(plan_bytes, attempts, receipts, at):
    plan = json.loads(plan_bytes)
    for attempt in attempts:
        if attempt["outcome"] not in OUTCOMES or attempt["machine"] not in plan["machines"]:
            raise ValueError(f"attempts.json has an entry the plan does not allow: {attempt}")
    plan_sha256 = hashlib.sha256(plan_bytes).hexdigest()
    machines = {
        machine: machine_answer(plan, plan_sha256, machine, [a for a in attempts if a["machine"] == machine], receipts, at)
        for machine in plan["machines"]
    }
    return {"schema": "fleet-read-answer/v1", "at": stamp(at), "plan_sha256": plan_sha256, "machines": machines}


def markdown(answer):
    names = list(next(iter(answer["machines"].values())))
    lines = [f"Answered {answer['at']}, plan {answer['plan_sha256'][:12]}.", "", f"| Machine | {' | '.join(names)} |", "| --- |" + " --- |" * len(names)]
    for machine, checks in answer["machines"].items():
        lines.append(f"| {machine} | " + " | ".join(f"**{checks[name]['state']}**" for name in names) + " |")
    lines.append("")
    for machine, checks in answer["machines"].items():
        for name, row in checks.items():
            proof = f" Ran `{row['ran']}` on {row['on']}, ended {row['at']}, SSH guard {row['guard']}, {len(row['ssh_attempts'])} SSH attempts." if "ran" in row else ""
            parity = f" Unguarded baseline: {row['baseline']}{', same facts' if row['same_as_baseline'] else ', facts differ'}{', ' + str(row['unread']) + ' left unread' if row['unread'] else ''}." if "ran" in row else ""
            lines.append(f"- {machine} {name}: {row['state']}. {row['detail'].rstrip('.') + '.' if row['detail'] else ''}{proof}{parity}")
    return "\n".join(lines)


def task(plan, machine, commit, plan_url):
    """The whole task text for one machine. Both downloads name a commit and use GitHub's HTTPS API."""
    workdir = plan["machines"][machine].get("workdir", "${TMPDIR:-/tmp}")
    collector = f"repos/AojdevStudio/fleet/contents/integrations/read-checks/collect.py?ref={commit}"
    return f"""Read-only machine check. Start no agent, never use ssh, and change nothing. Run this as one shell command. It can take 3 minutes.

sh <<'EOS'
set -eu
PATH="$HOME/.bun/bin:/opt/homebrew/bin:$HOME/.local/bin:$HOME/.local/share/mise/shims:$PATH"
d=$(mktemp -d "{workdir}/fleet-read-task.XXXXXX")
trap 'rm -rf "$d"' EXIT
gh api -H 'Accept: application/vnd.github.raw' '{collector}' > "$d/collect.py"
gh api -H 'Accept: application/vnd.github.raw' '{plan_url}' > "$d/plan.json"
python3 -I "$d/collect.py" "$d/plan.json" {machine}
EOS

Return its complete output exactly, in one code block, and nothing else. If it is denied or fails, return that exact text. Do not try again and do not try another way."""


if __name__ == "__main__":
    plan_file = Path(sys.argv[2]).read_bytes()
    if sys.argv[1] == "task":
        print(task(json.loads(plan_file), *sys.argv[3:6]))
    else:
        folder = Path(sys.argv[3])
        entries = json.loads((folder / "attempts.json").read_text())
        saved = {a["receipt"]: (folder / a["receipt"]).read_text() for a in entries if "receipt" in a}
        moment = when(sys.argv[sys.argv.index("--now") + 1]) if "--now" in sys.argv else now()
        result = build_answer(plan_file, entries, saved, moment)
        print(json.dumps(result, indent=1) if "--json" in sys.argv else markdown(result))
