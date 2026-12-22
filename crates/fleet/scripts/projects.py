"""Reads or prepares approved projects on one T3 machine. Argument: a JSON request. Output: JSON.

"probe" changes nothing. "setup" runs only the steps it is given. It never touches a file in an
existing checkout: a clone goes to a path that holds nothing, and a fetch adds objects without
moving a ref.
"""
import json
import mmap
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile

HOME = os.path.expanduser("~")
T3 = os.path.join(HOME, ".t3")
QUIET = dict(
    os.environ,
    GIT_TERMINAL_PROMPT="0",
    GIT_OPTIONAL_LOCKS="0",
    # Without this, asking a partial clone about a commit downloads it.
    GIT_NO_LAZY_FETCH="1",
    GIT_SSH_COMMAND="ssh -o BatchMode=yes -o ConnectTimeout=8",
)


def plain(text):
    """One line for a person, with no sign-in details from a URL."""
    lines = text.strip().splitlines()
    return re.sub(r"(\w+://)[^/\s@]*@", r"\1", lines[-1])[:300] if lines else ""


def run(*command, limit=20):
    """Exit code, stdout, and the last line of stderr."""
    try:
        done = subprocess.run(command, env=QUIET, capture_output=True, text=True, timeout=limit, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        return 124, "", f"no answer within {limit} seconds"
    except OSError as error:
        return 127, "", error.strerror or "could not start"
    return done.returncode, done.stdout.strip(), plain(done.stderr)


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


def providers():
    """Each provider T3 last saw ready to run, with its models. Raises when the cache can't be read."""
    found = {}
    folder = os.path.join(T3, "caches")
    for name in sorted(os.listdir(folder)):
        if not name.endswith(".json"):
            continue
        with open(os.path.join(folder, name)) as file:
            status = json.load(file)
        if not isinstance(status, dict) or not status.get("instanceId"):
            continue
        auth = status.get("auth") or {}
        if status.get("status") == "ready" and status.get("enabled") and auth.get("status") != "unauthenticated":
            found[status["instanceId"]] = [m["slug"] for m in status.get("models", []) if m.get("slug")]
    return found


def switches():
    """The providers someone turned on or off for one project, by T3 project ID."""
    try:
        with open(os.path.join(T3, "userdata", "settings.json")) as file:
            settings = json.load(file)
    except FileNotFoundError:
        return {}
    found = {}
    for project, override in (settings.get("projectSettingsOverrides") or {}).items():
        instances = override.get("providerInstances") or {}
        found[project] = {name: value["enabled"] for name, value in instances.items() if "enabled" in value}
    return found


def t3_projects():
    """Each project T3 has not deleted, with the repository T3 sees in its folder."""
    path = os.path.join(T3, "userdata", "statev2.sqlite")
    store = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=5)
    try:
        columns = [row[1] for row in store.execute("pragma table_info(projection_projects)")]
        archived = "archived_at" if "archived_at" in columns else "null"
        rows = store.execute(
            f"select project_id, workspace_root, {archived} from projection_projects where deleted_at is null"
        ).fetchall()
    finally:
        store.close()
    turned = switches()
    found = []
    for project, root, gone in rows:
        # T3 also sees no repository in a folder that is gone or is not a checkout.
        remotes = remotes_of(root)[0] or {}
        found.append(
            {
                "root": root,
                "archived": bool(gone),
                "canonical": canonical(remotes),
                "origin": remotes.get("origin"),
                "providers": turned.get(project, {}),
            }
        )
    return found


def remotes_of(path):
    """Remote URLs by name, as written, before any insteadOf rule. None and a reason when unread."""
    code, out, error = run("git", "-C", path, "config", "--get-regexp", r"^remote\..*\.url$")
    if code == 1 and not error:
        return {}, None
    if code != 0:
        return None, error or "git could not read its remotes"
    pairs = (line.split(" ", 1) for line in out.splitlines() if " " in line)
    return {key[len("remote.") : -len(".url")]: url for key, url in pairs}, None


def canonical(remotes):
    """The remote T3 names a repository by."""
    return remotes.get("upstream") or remotes.get("origin") or next((remotes[n] for n in sorted(remotes)), None)


def primary(remotes):
    """The remote T3 fetches a placed commit from."""
    return "origin" if "origin" in remotes else next(iter(sorted(remotes)), None)


def expand(path):
    return os.path.join(HOME, path[2:]) if path.startswith("~/") else path


def free_mb(path):
    """Free space where this path is or will be."""
    while not os.path.isdir(path):
        path = os.path.dirname(path)
    return shutil.disk_usage(path).free // 2**20


def has(path, commit):
    return run("git", "-C", path, "cat-file", "-e", commit + "^{commit}")[0] == 0


def checkout(want):
    path = expand(want["path"])
    seen = {
        "path": path,
        "state": "absent",
        "canonical": None,
        "origin": None,
        "dirty": 0,
        "commit": None,
        "has_commit": False,
        "free_mb": free_mb(path),
        "error": None,
    }
    source = want["clone_url"]
    if os.path.lexists(path):
        code, top, _ = run("git", "-C", path, "rev-parse", "--show-toplevel")
        if code != 0 or os.path.realpath(top) != os.path.realpath(path):
            return dict(seen, state="other")
        remotes, error = remotes_of(path)
        code, changed, unread = run("git", "-C", path, "status", "--porcelain")
        if error or code != 0:
            return dict(seen, state="unread", error=error or unread or "git status failed")
        seen.update(state="repository", canonical=canonical(remotes), origin=remotes.get("origin"))
        seen["dirty"] = len(changed.splitlines())
        source = remotes.get(primary(remotes)) or source
    # Also proves that this machine reads the repository without a prompt.
    code, out, error = run("git", "ls-remote", source, "HEAD")
    if code != 0 or not out:
        return dict(seen, error=error or "the repository has no default branch")
    seen["commit"] = want.get("commit") or out.split()[0]
    seen["has_commit"] = seen["state"] == "repository" and has(path, seen["commit"])
    return seen


def probe(request):
    facts = {"environment": None, "server": server(), "providers": None, "projects": None, "error": None}
    try:
        with open(os.path.join(T3, "userdata", "environment-id")) as file:
            facts["environment"] = file.read().strip() or None
    except OSError:
        pass
    try:
        facts["providers"] = providers()
        facts["projects"] = t3_projects()
    except (sqlite3.Error, OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        facts["error"] = plain(str(error)) or type(error).__name__
    facts["checkouts"] = {want["repository"]: checkout(want) for want in request["projects"]}
    return facts


def clone(want, path):
    if os.path.lexists(path):
        return "something is already at that path"
    parent = os.path.dirname(path)
    os.makedirs(parent, exist_ok=True)
    # A new folder that only this run knows, so cleanup can remove nothing else.
    staging = tempfile.mkdtemp(prefix=f".{os.path.basename(path)}.fleet-", dir=parent)
    try:
        built = os.path.join(staging, "checkout")
        code, _, error = run("git", "clone", "--quiet", want["clone_url"], built, limit=540)
        if code != 0:
            return error or "git clone failed"
        error = None if has(built, want["commit"]) else fetch(built, want["commit"])
        if error:
            return error
        # Fails on a file, a link and a folder with anything in it. It can only replace an empty folder.
        os.rename(built, path)
    except OSError:
        return "something is already at that path"
    finally:
        shutil.rmtree(staging, ignore_errors=True)
    return None


def fetch(path, commit):
    remotes, error = remotes_of(path)
    if error or not primary(remotes):
        return error or "this checkout has no remote"
    flags = ["--quiet", "--no-tags", "--no-write-fetch-head", "--no-auto-maintenance"]
    code, _, error = run("git", "-C", path, "fetch", *flags, primary(remotes), commit, limit=300)
    return None if code == 0 else error or "git fetch failed"


def add(path):
    # Read again: someone may have added it, or added and archived it, since the plan.
    # `t3 project add` would bring an archived project back.
    for project in t3_projects():
        if os.path.realpath(project["root"]) == os.path.realpath(path):
            return "someone archived this project in T3" if project["archived"] else None
    code, out, error = run(os.path.join(HOME, ".local", "bin", "t3"), "project", "add", path, limit=60)
    return None if code == 0 else error or plain(out) or "t3 project add failed"


def setup(request):
    want, path, done = request["project"], expand(request["project"]["path"]), []
    for step in request["steps"]:
        try:
            if step == "clone":
                error = clone(want, path)
            elif step == "fetchCommit":
                error = fetch(path, want["commit"])
            elif step == "addToT3":
                error = add(path)
            else:
                error = "unknown step"
        except (OSError, sqlite3.Error, ValueError) as failure:
            error = plain(str(failure)) or type(failure).__name__
        if error:
            return {"done": done, "failed": step, "error": error}
        done.append(step)
    return {"done": done, "failed": None, "error": None}


asked = json.loads(sys.argv[1])
print(json.dumps(probe(asked) if asked["op"] == "probe" else setup(asked)))
