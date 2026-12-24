"""Run a plan's read-only checks on this machine with SSH blocked, and print one receipt.

    python3 collect.py plan.json <machine> [<run id> [<source>=<commit> ...]]

The receipt says what ran, where and when, and ends with its own SHA-256. It needs only the
standard library, so a machine needs no install. README.md describes the plan and the limits.
"""

from concurrent.futures import ThreadPoolExecutor
import ctypes
import datetime
import errno
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile

SCHEMA = "fleet-read-receipt/v1"
SSH_PROGRAMS = ("ssh", "scp", "sftp", "slogin", "autossh", "mosh", "sshpass", "dbclient")
KEEP_ENV = ("HOME", "USER", "LOGNAME", "SHELL", "LANG", "TMPDIR", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS")
CHECK_SECONDS = 150
FETCH_SECONDS = 120
GUARD_FAILED = 97
MAX_FINDINGS = 20


def now():
    return datetime.datetime.now(datetime.timezone.utc)


def stamp(at):
    return at.strftime("%Y-%m-%dT%H:%M:%SZ")


def digest(receipt):
    """Hash the values, not the layout, so a re-wrapped copy still verifies and a changed one does not."""
    return hashlib.sha256(json.dumps(receipt, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


# Readers turn one command's exit code and output into (state, findings). Output a reader does not
# recognize is unknown. A clean state needs positive evidence. `asked` holds this run's hostname and window.


def answers(verdict, asked):
    """The verdict was read locally, on this machine, for the window this run asked about."""
    collected, window = verdict.get("collected", {}), verdict.get("window", {})
    return (
        collected.get("route") == "local"
        and collected.get("runner", "").split(".")[0] == asked["hostname"]
        and [str(window.get(edge)).replace(".000000Z", "Z") for edge in ("since", "until")] == [asked["since"], asked["until"]]
    )


def read_host_diagnose(exit_code, output, asked):
    try:
        verdict = json.loads(output)
    except ValueError:
        return "unknown", [f"no verdict (exit {exit_code})"]
    if not isinstance(verdict, dict) or verdict.get("schema") != "host-diagnose/v1":
        return "unknown", [f"no host-diagnose verdict (exit {exit_code})"]
    if exit_code in (0, 1) and not answers(verdict, asked):
        return "unknown", ["the verdict is for another machine, window or route"]
    coverage = verdict.get("coverage", {})
    gaps = [f"{s['name']} {s['state']}: {s['detail']}" for s in coverage.get("sources", []) if s["state"] != "ok"]
    status = verdict.get("status")
    if status == "fault" and exit_code == 1 and verdict["faults"]:
        return "fault", [f"{name} x{verdict['counts'][name]}" for name in verdict["faults"]] + gaps
    if status == "ok" and exit_code == 0 and coverage.get("state") == "full" and coverage.get("sources") and not gaps:
        return "healthy", []
    return "unknown", gaps or [str(verdict.get("error", f"status {status}, exit {exit_code}"))]


def read_swamp_host_diagnose(exit_code, output, asked):
    """The same verdict, as `swamp workflow run host-diagnose --json` records it, or Swamp's own refusal."""
    try:
        record = json.loads(output)
        if exit_code != 0 and record.get("code") == "auth_gate_blocked":
            return "denied", ["Swamp refused to run: it is not signed in here (auth_gate_blocked)"]
        steps = [step for job in record["jobs"] for step in job["steps"]]
        found = next(step["outputs"] for step in steps if step.get("name", step.get("stepName")) == "diagnose")
        return read_host_diagnose(found["exitCode"], found["stdout"], asked)
    except (AttributeError, ValueError, KeyError, TypeError, StopIteration):
        return "unknown", [f"the workflow recorded no verdict (exit {exit_code})"]


def read_config_sync(exit_code, output, asked):
    """`sync.ts --check`: `ok` lines, `unknown` lines for unread facts, and anything else is drift."""
    lines = [line.strip() for line in output.splitlines() if line.strip()]
    good = [line for line in lines if re.match(r"ok\s", line)]
    unread = [line for line in lines if re.match(r"unknown\s", line)]
    drift = [line for line in lines if line not in good and line not in unread]
    if not good or exit_code not in (0, 1, 3):
        return "unknown", [f"the check did not finish (exit {exit_code})"] + drift
    if drift and exit_code == 1:
        return "drift", drift + unread
    if unread and not drift and exit_code == 3:
        return "unknown", unread
    if not drift and not unread and exit_code == 0:
        return "match", []
    return "unknown", [f"exit {exit_code} does not fit the output"] + drift + unread


READERS = {
    "host-diagnose": read_host_diagnose,
    "swamp-host-diagnose": read_swamp_host_diagnose,
    "config-sync": read_config_sync,
}


def is_unread(finding):
    """A fact the check says it could not read without SSH."""
    return finding.startswith("unknown ")


# The guard. "kernel" stops the whole process tree from running an SSH program by any path and from
# connecting to TCP port 22. "path" only puts refusing stand-ins first on PATH.


def ssh_binaries(path):
    folders = dict.fromkeys(path.split(os.pathsep) + ["/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"])
    found = (Path(folder, name) for folder in folders if folder for name in SSH_PROGRAMS)
    return sorted({str(p.resolve()) for p in found if p.is_file()})


def sandbox_profile(binaries):
    denied = " ".join(f"(literal {json.dumps(path)})" for path in binaries)
    rules = ["(version 1)", "(allow default)", '(deny network-outbound (remote tcp "*:22"))']
    return "".join(rules + ([f"(deny process-exec* {denied})"] if denied else []))


def landlock(binaries):
    """Linux: allow every program except these binaries, and every TCP port except 22. Needs ABI 4 (Linux 6.7)."""
    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    create, add, restrict = 444, 445, 446
    execute, connect = 1, 2

    def call(*args):
        result = libc.syscall(*args)
        if result < 0:
            raise OSError(ctypes.get_errno(), "landlock")
        return result

    if call(create, None, ctypes.c_size_t(0), 1) < 4:
        raise OSError(errno.ENOSYS, "this kernel's landlock cannot block a port")
    rules = call(create, struct.pack("=QQ", execute, connect), ctypes.c_size_t(16), 0)

    def allow(path):
        fd = os.open(path, os.O_PATH | os.O_CLOEXEC)
        try:
            call(add, rules, 1, struct.pack("=Qi", execute, fd), 0)
        finally:
            os.close(fd)

    def allow_below(folder):
        if not any(path.startswith(folder.rstrip("/") + "/") for path in binaries):
            return allow(folder)
        for entry in os.scandir(folder):
            if entry.is_symlink() or entry.path in binaries:
                continue
            if entry.is_dir():
                allow_below(entry.path)
            elif entry.is_file():
                allow(entry.path)

    allow_below("/")
    for port in range(65536):
        if port != 22:
            call(add, rules, 2, struct.pack("=QQ", connect, port), 0)
    if libc.prctl(38, 1, 0, 0, 0) != 0:  # PR_SET_NO_NEW_PRIVS
        raise OSError(ctypes.get_errno(), "no_new_privs")
    call(restrict, rules, 0)


def guard_holds(kind, binaries, shims):
    """Try to break the guard from inside it."""
    if any(shutil.which(name) != str(Path(shims, name)) for name in SSH_PROGRAMS):
        return False
    if kind == "path":
        return True
    for binary in binaries:
        try:
            subprocess.run([binary, "-V"], capture_output=True, timeout=10)
            return False
        except PermissionError:
            pass
    with socket.socket() as probe:
        probe.settimeout(5)
        return probe.connect_ex(("127.0.0.1", 22)) in (errno.EPERM, errno.EACCES)


def enter_guard(kind, shims, argv):
    """Runs in the child: guard this process, prove the guard holds, then become the check."""
    path = os.environ["PATH"].split(os.pathsep, 1)[1]
    binaries = ssh_binaries(path)
    try:
        if kind == "kernel" and sys.platform == "linux":
            landlock(binaries)
        if not guard_holds(kind, binaries, shims):
            raise OSError("an SSH program or port 22 is still reachable")
    except OSError as error:
        print(f"guard failed: {error}", file=sys.stderr)
        return GUARD_FAILED
    os.execvp(argv[0], argv)


def write_shims(folder):
    folder.mkdir()
    attempts = folder.parent / f"{folder.name}.attempts"
    for name in SSH_PROGRAMS:
        shim = folder / name
        shim.write_text(f"#!/bin/sh\nprintf '%s\\n' \"{name}\" >> '{attempts}'\necho 'SSH is blocked for this check' >&2\nexit 255\n")
        shim.chmod(0o755)
    return attempts


def base_env():
    env = {key: os.environ[key] for key in KEEP_ENV if key in os.environ}
    home = env["HOME"]
    env["PATH"] = os.pathsep.join([f"{home}/.bun/bin", "/opt/homebrew/bin", f"{home}/.local/bin", "/usr/local/bin", os.environ["PATH"]])
    if sys.platform == "linux":
        env.setdefault("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
    return env


def run_group(command, folder, env):
    """Run to the end or to the limit. At the limit, stop everything the command started."""
    child = subprocess.Popen(command, cwd=folder, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, text=True, errors="replace", start_new_session=True)
    try:
        output, errors = child.communicate(timeout=CHECK_SECONDS)
    except subprocess.TimeoutExpired:
        os.killpg(child.pid, signal.SIGKILL)
        child.communicate()
        raise
    return child.returncode, output, errors


def interpret(reader, exit_code, output, errors, asked):
    """Output of the wrong shape is unknown for this check. It never costs the other checks their answers."""
    try:
        if reader == "config-sync":  # It prints drift on stderr.
            output += errors
        elif reader == "swamp-host-diagnose":  # It prints a refusal on stderr, and then nothing on stdout.
            output = output or errors
        return READERS[reader](exit_code, output, asked)
    except (AttributeError, IndexError, KeyError, TypeError, ValueError) as error:
        return "unknown", [f"the output has the wrong shape ({type(error).__name__}, exit {exit_code})"]


def run_check(name, check, values, work, guard):
    """One command, guarded or as the unguarded baseline (guard None)."""
    argv = [arg.format_map(values) for arg in (check["argv"] if guard else check.get("baseline_argv", check["argv"]))]
    env = base_env() | {key: value.format_map(values) for key, value in check.get("env", {}).items()}
    reader = check["reader"] if guard else check.get("baseline_reader", check["reader"])
    attempts = None
    command = argv
    if guard:
        shims = work / f"{name}-shims"
        attempts = write_shims(shims)
        env |= {"PATH": f"{shims}{os.pathsep}{env['PATH']}", "GIT_SSH": str(shims / "ssh"), "GIT_SSH_COMMAND": str(shims / "ssh")}
        command = [sys.executable, "-I", str(Path(__file__).resolve()), "--guarded", guard, str(shims), *argv]
        if guard == "kernel" and sys.platform == "darwin":
            command = ["/usr/bin/sandbox-exec", "-p", sandbox_profile(ssh_binaries(base_env()["PATH"])), *command]
    started = now()
    try:
        exit_code, output, errors = run_group(command, check.get("cwd", "{home}").format_map(values), env)
        if guard and exit_code == GUARD_FAILED:
            state, findings = "unknown", [f"not run: {errors.strip()}"]
        else:
            state, findings = interpret(reader, exit_code, output, errors, values)
    except subprocess.TimeoutExpired:
        exit_code, output, errors, state, findings = None, "", "", "unknown", [f"no answer in {CHECK_SECONDS} seconds"]
    except OSError as error:
        exit_code, output, errors, state, findings = None, "", "", "unknown", [f"could not start: {error}"]
    # A verdict can carry text that is not valid Unicode, and a receipt must always be printable.
    findings = [finding.replace(str(work), "<work>").encode(errors="replace").decode() for finding in findings]
    result = {
        "state": state,
        "findings": [finding[:240] for finding in findings[:MAX_FINDINGS]],
        "findings_total": len(findings),
        "unread": sum(map(is_unread, findings)) if reader == "config-sync" else 0,
        "findings_sha256": hashlib.sha256("\n".join(sorted(findings)).encode()).hexdigest(),
        "argv": [arg.replace(str(work), "<work>") for arg in argv],
        "exit": exit_code,
        "started": stamp(started),
        "ended": stamp(now()),
        "output_sha256": hashlib.sha256((output + errors).encode()).hexdigest(),
    }
    if guard:
        result["guard"] = guard
        result["ssh_attempts"] = attempts.read_text().splitlines()[:MAX_FINDINGS] if attempts.exists() else []
    return result


def planned_commits(plan, tips):
    """The exact commit of every source. A source names its `commit`, or a `branch` whose tip the asker looked up."""
    follow = {name for name, source in plan["sources"].items() if "branch" in source}
    if set(tips) != follow or any("commit" in plan["sources"][name] for name in follow):
        raise ValueError(f"the plan follows a branch for {sorted(follow)}, and the run names {sorted(tips)}")
    if not all(re.fullmatch("[0-9a-f]{40}", tip) for tip in tips.values()):
        raise ValueError("a branch tip is not a full commit")
    return {name: tips[name] if name in follow else source["commit"] for name, source in plan["sources"].items()}


def named_tips(args):
    """`<source>=<commit>` arguments, each source once."""
    tips = dict(arg.split("=", 1) for arg in args)
    if len(tips) != len(args):
        raise ValueError("a source is named twice")
    return tips


def branch_tips(plan):
    """Look up every followed branch once, so all machines of a run get the same commit."""
    tips = {}
    for name, source in plan["sources"].items():
        if "branch" not in source:
            continue
        if not source["url"].startswith(("https://", "file://")):
            raise ValueError(f"source {name} must use https")
        env = base_env() | {"GIT_TERMINAL_PROMPT": "0", "GIT_SSH_COMMAND": "false"}
        done = subprocess.run(["git", "ls-remote", source["url"], f"refs/heads/{source['branch']}"], env=env, capture_output=True, text=True, timeout=FETCH_SECONDS)
        found = re.fullmatch(r"([0-9a-f]{40})\s+\S+", done.stdout.strip())
        if done.returncode or not found:
            raise RuntimeError(f"the tip of {source['branch']} for {name} could not be read (exit {done.returncode})")
        tips[name] = found[1]
    return tips


def fetch(name, source, commit, work):
    """Materialize one source at its exact commit, over HTTPS (or a local file URL in tests)."""
    if not source["url"].startswith(("https://", "file://")):
        raise ValueError(f"source {name} must use https")
    folder = work / name
    env = base_env() | {"GIT_TERMINAL_PROMPT": "0", "GIT_SSH_COMMAND": "false"}

    def git(*args):
        done = subprocess.run(["git", "-C", str(folder), *args], env=env, capture_output=True, text=True, timeout=FETCH_SECONDS)
        if done.returncode:
            raise RuntimeError(f"git {args[0]} for {name} failed (exit {done.returncode})")
        return done.stdout.strip()

    folder.mkdir()
    git("init", "-q")
    git("remote", "add", "origin", source["url"])
    if source.get("paths"):
        git("sparse-checkout", "set", "--no-cone", *source["paths"])
    git("fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", commit)
    git("checkout", "-q", "FETCH_HEAD")
    head = git("rev-parse", "HEAD")
    if head != commit:
        raise RuntimeError(f"{name} is at {head}, not the planned commit")
    return head


def collect(plan_bytes, machine, run="", tips=None):
    plan = json.loads(plan_bytes)
    commits = planned_commits(plan, tips or {})
    spec = plan["machines"][machine]
    host = socket.gethostname().split(".")[0]
    if not re.fullmatch(spec["hostname"], host):
        raise SystemExit(f"this machine is {host}, not {machine}. Nothing ran.")
    started = now()
    receipt = {
        "schema": SCHEMA,
        "run": run,
        "machine": machine,
        "hostname": host,
        "system": f"{platform.system()} {platform.release()}",
        "plan_sha256": hashlib.sha256(plan_bytes).hexdigest(),
        "collector_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "started": stamp(started),
        "checks": {},
    }
    with tempfile.TemporaryDirectory(prefix="fleet-read-", dir=spec.get("workdir")) as folder:
        work = Path(folder).resolve()
        with ThreadPoolExecutor() as pool:
            fetched = {name: pool.submit(fetch, name, source, commits[name], work) for name, source in plan["sources"].items()}
            try:
                receipt["sources"] = {name: job.result() for name, job in fetched.items()}
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                reason = "git ran out of time" if isinstance(error, subprocess.TimeoutExpired) else error
                raise SystemExit(f"a source could not be fetched: {reason}. No check ran.") from None
            until = started - datetime.timedelta(minutes=1)
            values = {
                **spec.get("vars", {}),
                "machine": machine,
                "hostname": host,
                "home": str(Path.home()),
                "since": stamp(until - datetime.timedelta(minutes=plan["window_minutes"])),
                "until": stamp(until),
                **{f"src_{name.replace('-', '_')}": str(work / name) for name in plan["sources"]},
            }
            runs = {}
            for name, check in plan["checks"].items():
                guard = check.get("guard", {}).get(platform.system(), "kernel")
                runs[name] = (pool.submit(run_check, name, check, values, work, guard), pool.submit(run_check, name, check, values, work, None))
            for name, (guarded, baseline) in runs.items():
                known = baseline.result()
                keep = ("state", "findings", "findings_total", "unread", "findings_sha256", "argv", "exit", "ended")
                receipt["checks"][name] = {**guarded.result(), "baseline": {key: known[key] for key in keep}}
    receipt["ended"] = stamp(now())
    return receipt


if __name__ == "__main__":
    if sys.argv[1] == "--guarded":
        sys.exit(enter_guard(sys.argv[2], sys.argv[3], sys.argv[4:]))
    answer = collect(Path(sys.argv[1]).read_bytes(), *sys.argv[2:4], tips=named_tips(sys.argv[4:]))
    print(json.dumps(answer))
    print(f"receipt-sha256: {digest(answer)}")
