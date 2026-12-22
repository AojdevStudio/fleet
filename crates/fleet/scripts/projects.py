"""Reads or prepares approved projects on one T3 machine. Argument: a JSON request. Output: JSON.

"probe" changes nothing. "setup" runs only the steps it is given. It never touches a file in an
existing checkout: a clone goes to an empty path, and a fetch adds objects without moving a ref.
"""
import json
import mmap
import os
import shutil
import sqlite3
import subprocess
import sys

HOME = os.path.expanduser("~")
T3 = os.path.join(HOME, ".t3")
QUIET = dict(
    os.environ,
    GIT_TERMINAL_PROMPT="0",
    GIT_OPTIONAL_LOCKS="0",
    GIT_SSH_COMMAND="ssh -o BatchMode=yes -o ConnectTimeout=8",
)


def run(*command, limit=20):
    """Exit code, stdout, and the last line of stderr."""
    try:
        done = subprocess.run(command, env=QUIET, capture_output=True, text=True, timeout=limit, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        return 124, "", f"no answer within {limit} seconds"
    except OSError as error:
        return 127, "", error.strerror or "could not start"
    lines = done.stderr.strip().splitlines()
    return done.returncode, done.stdout.strip(), lines[-1][:300] if lines else ""


def load(*parts):
    try:
        with open(os.path.join(T3, *parts)) as file:
            return json.load(file)
    except (OSError, ValueError):
        return None


def server():
    """The running T3 server's version and whether that build has Fleet placement."""
    state = load("userdata", "server-runtime.json")
    if not isinstance(state, dict):
        return None
    try:
        os.kill(int(state["pid"]), 0)
    except PermissionError:
        pass
    except (KeyError, TypeError, ValueError, OSError):
        return None
    version = str(state.get("serverVersion") or "")
    places = None
    try:
        with open(os.path.join(T3, "runtime", "versions", version, "t3"), "rb") as file:
            with mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as data:
                places = data.find(b"t3_fleet_inspect") >= 0
    except (OSError, ValueError):
        pass
    return {"version": version, "places": places}


def models():
    """Every model T3 last saw ready to run, as provider/model."""
    found = []
    try:
        names = sorted(os.listdir(os.path.join(T3, "caches")))
    except OSError:
        return found
    for name in names:
        status = load("caches", name) if name.endswith(".json") else None
        if not isinstance(status, dict) or not status.get("instanceId"):
            continue
        auth = status.get("auth") or {}
        if status.get("status") == "ready" and status.get("enabled") and auth.get("status") != "unauthenticated":
            found += [status["instanceId"] + "/" + m["slug"] for m in status.get("models", []) if m.get("slug")]
    return found


def t3_projects():
    """Each project T3 has not deleted, with its folder's origin."""
    path = os.path.join(T3, "userdata", "statev2.sqlite")
    store = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=5)
    try:
        columns = [row[1] for row in store.execute("pragma table_info(projection_projects)")]
        archived = "archived_at" if "archived_at" in columns else "null"
        rows = store.execute(f"select workspace_root, {archived} from projection_projects where deleted_at is null").fetchall()
    finally:
        store.close()
    return [{"root": root, "archived": bool(gone), "origin": origin(root)} for root, gone in rows]


def origin(path):
    # As written, before any insteadOf rule rewrites it.
    code, out, _ = run("git", "-C", path, "config", "--get", "remote.origin.url")
    return out if code == 0 and out else None


def expand(path):
    return os.path.join(HOME, path[2:]) if path.startswith("~/") else path


def checkout(want):
    path = expand(want["path"])
    seen = {"path": path, "state": "absent", "origin": None, "dirty": 0, "commit": None, "has_commit": False, "remote_error": None}
    source = want["clone_url"]
    if os.path.lexists(path):
        code, top, _ = run("git", "-C", path, "rev-parse", "--show-toplevel")
        if code != 0 or os.path.realpath(top) != os.path.realpath(path):
            return dict(seen, state="other")
        seen.update(state="repository", origin=origin(path))
        seen["dirty"] = len(run("git", "-C", path, "status", "--porcelain")[1].splitlines())
        source = seen["origin"] or source
    # Also proves that this machine reads the repository without a prompt.
    code, out, error = run("git", "ls-remote", source, "HEAD")
    if code != 0 or not out:
        return dict(seen, remote_error=error or "the repository has no default branch")
    seen["commit"] = want.get("commit") or out.split()[0]
    if seen["state"] == "repository":
        seen["has_commit"] = run("git", "-C", path, "cat-file", "-e", seen["commit"] + "^{commit}")[0] == 0
    return seen


def probe(request):
    facts = {"environment": None, "server": server(), "models": models(), "projects": None, "projects_error": None}
    try:
        with open(os.path.join(T3, "userdata", "environment-id")) as file:
            facts["environment"] = file.read().strip() or None
    except OSError:
        pass
    try:
        facts["projects"] = t3_projects()
    except sqlite3.Error as error:
        facts["projects_error"] = str(error)
    facts["free_mb"] = shutil.disk_usage(HOME).free // 2**20
    facts["checkouts"] = {want["repository"]: checkout(want) for want in request["projects"]}
    return facts


def clone(want, path):
    if os.path.lexists(path):
        return "something is already at that path"
    os.makedirs(os.path.dirname(path), exist_ok=True)
    partial = os.path.join(os.path.dirname(path), f".{os.path.basename(path)}.fleet-{os.getpid()}")
    code, _, error = run("git", "clone", "--quiet", want["clone_url"], partial, limit=540)
    try:
        if code == 0:
            os.rename(partial, path)
    except OSError as failure:
        code, error = 1, failure.strerror
    if code != 0:
        shutil.rmtree(partial, ignore_errors=True)
        return error or "git clone failed"
    return None


def setup(request):
    want, path, done = request["project"], expand(request["project"]["path"]), []
    for step in request["steps"]:
        if step == "clone":
            error = clone(want, path)
        elif step == "fetchCommit":
            flags = ["--quiet", "--no-tags", "--no-write-fetch-head", "--no-auto-maintenance"]
            code, _, said = run("git", "-C", path, "fetch", *flags, "origin", want["commit"], limit=300)
            error = None if code == 0 else said or "git fetch failed"
        elif step == "addToT3":
            code, out, said = run(os.path.join(HOME, ".local", "bin", "t3"), "project", "add", path, limit=60)
            # Another run can add it first. The read after setup decides.
            error = None if code == 0 or "already exists" in out + said else said or "t3 project add failed"
        else:
            error = "unknown step"
        if error:
            return {"done": done, "failed": step, "error": error}
        done.append(step)
    return {"done": done, "failed": None, "error": None}


asked = json.loads(sys.argv[1])
print(json.dumps(probe(asked) if asked["op"] == "probe" else setup(asked)))
