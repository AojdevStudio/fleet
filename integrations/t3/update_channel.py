"""Build the native server feed. Only T3's service launcher may switch a running server."""

from __future__ import annotations

import fcntl
from http.client import HTTPException
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import ipaddress
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time
from urllib.parse import unquote, urlsplit

from desktop_feed import desktop_response
from update_core import (
    DEFAULT_REPO_URL, REPO_ROOT, T3_DIR, PlatformSpec, UpdateError, archive_file_name, fleet_version,
    inspect_archive_executable, parse_nightly_version, parse_release, sha256_bytes, sha256_file,
)



PATCHES = ("automatic.patch", "nightly.patch")
CLONE_ATTEMPTS = 3
CLONE_RETRY_DELAYS = (2, 5)
CLONE_TIMEOUT_SECONDS = 300
CLONE_GIT_ARGS = (
    "-c", "advice.detachedHead=false",
    "-c", "http.lowSpeedLimit=1000",
    "-c", "http.lowSpeedTime=60",
)


def clone_upstream(
    url: str,
    destination: Path,
    *,
    branch: str | None = None,
    attempts: int = CLONE_ATTEMPTS,
    timeout: int = CLONE_TIMEOUT_SECONDS,
) -> None:
    cmd: list[str | Path] = ["git", *CLONE_GIT_ARGS, "clone", "--quiet", "--depth", "1"]
    if branch is not None:
        cmd.extend(["--branch", branch])
    cmd.extend([url, destination])
    last_error: subprocess.SubprocessError | None = None
    for attempt in range(attempts):
        shutil.rmtree(destination, ignore_errors=True)
        try:
            subprocess.run(cmd, check=True, timeout=timeout)
            return
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
            last_error = exc
            shutil.rmtree(destination, ignore_errors=True)
            if attempt + 1 < attempts:
                delay = CLONE_RETRY_DELAYS[min(attempt, len(CLONE_RETRY_DELAYS) - 1)]
                time.sleep(delay)
    raise UpdateError("clone", f"Could not clone upstream {url} after {attempts} attempts: {last_error}") from last_error


def prove_and_build(fleet: Path, source: Path, commit: str, version: str, spec: PlatformSpec, archive: Path) -> None:
    env = dict(os.environ, T3_SOURCE=str(source), T3_EXPECTED_COMMIT=commit,
               APP_VERSION=version, TMPDIR=str(source.parent))
    env["PATH"] = str(source / "node_modules/.bin") + os.pathsep + env["PATH"]
    # Local builds must never submit to signing or notarization services.
    env.pop("T3CODE_CLI_MAC_SIGN_IDENTITY", None)
    env.pop("APPLE_API_KEY", None)
    env.pop("CARGO_TARGET_DIR", None)
    env.pop("CARGO_BUILD_TARGET", None)

    def run(*args: str, cwd: Path = source) -> None:
        subprocess.run(args, cwd=cwd, env=env, check=True)

    run("pnpm", "install", "--frozen-lockfile")
    run("cargo", "build", "-p", "fleet-sched", cwd=fleet)
    run("sh", "integrations/t3/verify.sh", cwd=fleet)
    (source / "apps/server/src/peer/FleetProof.test.ts").unlink()
    run("vp", "test", "run", "apps/server/src/serviceLauncher.test.ts",
        "apps/server/src/cloud/bootService.test.ts",
        "apps/server/src/cli/service.test.ts", "apps/server/src/cli/up.test.ts",
        "apps/server/src/cli/update.test.ts", "apps/server/src/cloud/servicePreflight.test.ts",
        "apps/server/src/cloud/selfUpdate.test.ts", "apps/server/src/cloud/pinnedRuntime.test.ts")
    run("node", "scripts/update-release-package-versions.ts", version)
    run("vp", "test", "run", "apps/server/src/cloud/selfUpdate.test.ts",
        "apps/server/src/cloud/bootService.test.ts", "-t", "Fleet schedules|Fleet nightly CLI",
        "--testTimeout", "15000")
    run("vp", "run", "--filter", "t3", "build")
    # Automation reads stdout as one JSON document, including on managed machines.
    with tempfile.TemporaryDirectory(dir=source.parent) as home:
        policy = Path(home) / "policy.json"
        policy.write_text(json.dumps({
            "schemaVersion": 1, "organization": "Fleet",
            "limits": {"updates": {"mode": "auto", "feedUrl": "https://updates.example.test/"}},
        }))
        status = subprocess.check_output(
            ["node", source / "apps/server/dist/bin.mjs", "status", "--json"], cwd=home, timeout=30,
            env={"HOME": home, "PATH": env["PATH"], "TMPDIR": home, "T3CODE_HOME": home,
                 "T3CODE_DEV_MANAGED_POLICY_PATH": str(policy), "T3CODE_TELEMETRY_ENABLED": "false"},
        )
        document = json.loads(status)
        if not isinstance(document, dict) or not isinstance(document.get("service"), dict):
            raise UpdateError("status", "The managed T3 CLI did not report service status.")
    run("node", "scripts/apply-web-brand-assets.ts", "nightly", "apps/server/dist/client")
    run("cargo", "build", "--locked", "--release", "--manifest-path", "native/resource-monitor/Cargo.toml",
        "--target-dir", str(source.parent / "native-target"))
    monitor = source.parent / "resource-monitor" / spec.key
    monitor.mkdir(parents=True)
    shutil.copy2(source.parent / "native-target/release/t3-resource-monitor", monitor)
    run("node", "apps/server/scripts/cli.ts", "build-exe")
    run("node", "scripts/build-cli-archive.ts", "--platform", spec.build_platform, "--arch", spec.arch,
        "--version", version, "--resource-monitor-dir", str(monitor.parent), "--output-dir", str(archive.parent))
    run("node", "scripts/smoke-cli-archive.ts", "--archive", str(archive), "--expect-version", version)


def verify_release(root: Path, spec: PlatformSpec) -> dict:
    root = root.resolve(strict=True)
    info = json.loads((root / "manifest.json").read_text())
    version = info["version"]
    parsed = parse_nightly_version(version)
    if not parsed or parsed.version != version or info["platform"] != spec.key:
        raise UpdateError("verify", "Unexpected version or platform.")
    # Releases from before Fleet revisions name no upstream version. Theirs is the same.
    if "upstream" in info and fleet_version(info["upstream"], info["revision"]) != version:
        raise UpdateError("verify", "The version does not match its upstream nightly and revision.")
    folder = root / f"v{version}"
    name = archive_file_name(version, spec)
    digest = sha256_file(folder / name)
    if (json.loads((folder / "manifest.json").read_text()) != info or
            info["archiveSha256"] != digest or
            info["executableSha256"] != inspect_archive_executable(folder / name, version, spec) or
            (folder / "SHA256SUMS").read_text() != f"{digest}  {name}\n" or
            (root / spec.feed_file).read_text() != f"version: {version}\n"):
        raise UpdateError("verify", "The feed or archive does not match the validated release.")
    return info


def fleet_release() -> dict:
    """The release that the checked-out Fleet commit names. Uncommitted edits play no part."""
    def git(*args: str) -> bytes:
        return subprocess.check_output(["git", *args], cwd=REPO_ROOT)

    fleet, pin = git("rev-parse", "HEAD").decode().strip(), f"{T3_DIR}/release.json"
    release = parse_release(git("show", f"{fleet}:{pin}"))
    if release["patches"] != {name: sha256_bytes(git("show", f"{fleet}:{T3_DIR}/{name}")) for name in PATCHES}:
        raise UpdateError("release", f"{release['version']} has other patches than release.json names. Raise revision.")
    # One builder can miss a revision that the other published. Both read the same history,
    # so both refuse a revision that was reused for something else.
    if git("rev-parse", "--is-shallow-repository").strip() != b"false":
        raise UpdateError("checkout", f"{release['version']} needs a Fleet checkout with its full Git history.")
    # Skip commits that deleted the file. Git 2.43 lists nothing for the shorter `--diff-filter=d`.
    history = git("log", "--first-parent", "--diff-filter=AMT", "--format=%H", fleet, "--", pin).decode()
    for commit in history.splitlines():
        try:
            earlier = parse_release(git("show", f"{commit}:{pin}"))
        except (UpdateError, KeyError, ValueError, TypeError):
            continue  # No builder could publish a release it could not read.
        if earlier["version"] == release["version"] and earlier != release:
            raise UpdateError("release", f"{commit[:7]} used {release['version']} for another release. Raise revision.")
    return release | {"fleetCommit": fleet}


def switch(channel: Path, release: Path) -> None:
    # Publish the index, checksum and archive together. A stopped writer leaves the old link intact.
    with tempfile.TemporaryDirectory(dir=channel) as tmp:
        link = Path(tmp) / "next"
        link.symlink_to(release.name, target_is_directory=True)
        os.replace(link, channel / "current")


def promote(channel: Path, spec: PlatformSpec, release: dict) -> str:
    """Build and publish one release from `fleet_release`."""
    channel.mkdir(parents=True, exist_ok=True)
    with (channel / ".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        version, commit = release["version"], release["commit"]
        tag, upstream_tag = f"v{version}", f"v{release['upstream']}"
        current = channel / "current"
        active = verify_release(current, spec) if os.path.lexists(current) else None
        if active:
            if active["version"] == version:
                if (active["commit"], active["patches"]) != (commit, release["patches"]):
                    raise UpdateError("publish", "A published version cannot change in place.")
                return "up-to-date"
        destination = channel / tag
        if destination.exists():
            raise UpdateError("publish", "This version was withdrawn or interrupted. Keep the last good build.")
        # A server can still run a withdrawn release, and T3 installs only a higher version.
        for folder in channel.glob("v*"):
            info = json.loads((folder / "manifest.json").read_text())
            for field, ours in (("version", version), ("upstream", release["upstream"])):
                theirs = info.get(field, info["version"])
                if parse_nightly_version(ours).sort_key < parse_nightly_version(theirs).sort_key:
                    raise UpdateError("publish", f"Refusing to downgrade {field} from {theirs} to {ours}.")
        with tempfile.TemporaryDirectory(dir=channel) as tmp:
            # Build from a private copy of the named commit, so a checkout that moves changes nothing.
            fleet = Path(tmp) / "fleet"
            subprocess.run(["git", "clone", "--quiet", "--shared", "--no-checkout", REPO_ROOT, fleet], check=True)
            subprocess.run(["git", "checkout", "--quiet", "--detach", release["fleetCommit"]], cwd=fleet, check=True)
            source = Path(tmp) / "source"
            clone_upstream(DEFAULT_REPO_URL, source, branch=upstream_tag)
            actual = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip()
            if actual != commit:
                raise UpdateError("commit", f"Tag {upstream_tag} resolved to {actual}, expected {commit}.")
            for patch in PATCHES:
                applied = subprocess.run(["git", "apply", fleet / T3_DIR / patch], cwd=source, text=True, stderr=subprocess.PIPE)
                if applied.returncode:
                    raise UpdateError("patch", f"{patch}: {applied.stderr.strip()}")
            root = Path(tmp) / "feed"
            folder = root / tag
            folder.mkdir(parents=True)
            name = archive_file_name(version, spec)
            archive = folder / name
            prove_and_build(fleet, source, commit, version, spec, archive)
            info = {
                "version": version, "platform": spec.key, "commit": commit, "patches": release["patches"],
                "upstream": release["upstream"], "revision": release["revision"],
                "fleetCommit": release["fleetCommit"],
                "previous": active["version"] if active else None,
                "executableSha256": inspect_archive_executable(archive, version, spec),
                "archiveSha256": sha256_file(archive),
            }
            (folder / "SHA256SUMS").write_text(f"{info['archiveSha256']}  {name}\n")
            (root / spec.feed_file).write_text(f"version: {version}\n")
            (root / "manifest.json").write_text(json.dumps(info, indent=2) + "\n")
            shutil.copyfile(root / "manifest.json", folder / "manifest.json")
            # A desktop can request its own version after the builder advances.
            # Link only ancestors of the active snapshot, excluding withdrawn builds.
            if active:
                for old in current.glob("v*"):
                    (root / old.name).symlink_to(Path("..") / old.name / old.name, target_is_directory=True)
            verify_release(root, spec)
            root.rename(destination)
            switch(channel, destination)
        return "promoted"


def rollback(channel: Path, spec: PlatformSpec) -> str:
    with (channel / ".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        # The release being withdrawn may itself be damaged. Verify its replacement.
        previous = json.loads((channel / "current/manifest.json").read_text())["previous"]
        if not previous or not parse_nightly_version(previous):
            raise UpdateError("rollback", "No previous release available.")
        target = channel / f"v{previous}"
        if verify_release(target, spec)["version"] != previous:
            raise UpdateError("rollback", "Unexpected rollback version.")
        switch(channel, target)
        return previous


def resolve_feed_file(channel: Path, raw_path: str) -> Path | None:
    """Resolve a request path under channel/current without exposing withdrawn builds or parent state."""
    try:
        decoded = unquote(urlsplit(raw_path).path)
    except ValueError:
        return None
    if "\x00" in decoded or "\\" in decoded or decoded.endswith("/"):
        return None
    parts = [part for part in decoded.split("/") if part]
    if len(parts) not in (1, 2) or any(part.startswith(".") or part in (".", "..") for part in parts):
        return None
    try:
        channel_root = channel.resolve(strict=True)
        current_dir = (channel_root / "current").resolve(strict=True)
    except OSError:
        return None
    if not current_dir.is_relative_to(channel_root) or not current_dir.is_dir():
        return None
    if len(parts) == 1:
        entry = current_dir / parts[0]
        if entry.is_symlink():
            return None
        try:
            target = entry.resolve(strict=True)
        except OSError:
            return None
        return target if target.parent == current_dir and target.is_file() else None
    folder_name, file_name = parts
    if not folder_name.startswith("v") or not parse_nightly_version(folder_name):
        return None
    folder_entry = current_dir / folder_name
    try:
        folder = folder_entry.resolve(strict=True)
    except OSError:
        return None
    if not folder.is_relative_to(channel_root) or not folder.is_dir():
        return None
    file_entry = folder / file_name
    if file_entry.is_symlink():
        return None
    try:
        target = file_entry.resolve(strict=True)
    except OSError:
        return None
    return target if target.parent == folder and target.is_file() else None


def _content_type(path: Path) -> str:
    if path.name.endswith(".json"):
        return "application/json"
    if path.name.endswith(".yml"):
        return "text/yaml; charset=utf-8"
    if path.name == "SHA256SUMS":
        return "text/plain; charset=utf-8"
    if path.name.endswith(".tar.gz"):
        return "application/gzip"
    return "application/octet-stream"


def _validate_loopback_bind(host: str, port: int) -> tuple[str, int]:
    if not isinstance(port, int) or isinstance(port, bool) or not (0 <= port <= 65535):
        raise UpdateError("serve", f"Port must be between 0 and 65535, got {port!r}.")
    if host == "localhost":
        return "127.0.0.1", port
    try:
        addr = ipaddress.ip_address(host)
    except ValueError as exc:
        raise UpdateError("serve", f"Feed server only binds to loopback addresses, got {host!r}.") from exc
    if not addr.is_loopback:
        raise UpdateError("serve", f"Feed server only binds to loopback addresses, got {host!r}.")
    return str(addr), port


def make_feed_server(channel: Path, host: str = "127.0.0.1", port: int = 18451) -> ThreadingHTTPServer:
    bind_host, bind_port = _validate_loopback_bind(host, port)
    family = socket.AF_INET6 if ":" in bind_host else socket.AF_INET

    class FeedHandler(BaseHTTPRequestHandler):
        def _handle(self, send_body: bool) -> None:
            if self.path.startswith("/desktop/"):
                try:
                    status, location, body = desktop_response(channel, urlsplit(self.path).path)
                except (UpdateError, OSError, HTTPException, KeyError, ValueError, TypeError) as error:
                    self.log_error("Desktop release unavailable (%s)", type(error).__name__)
                    status, location, body = 503, "", b""
                self.send_response(status)
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Type", "application/yaml")
                self.send_header("Content-Length", str(len(body)))
                if location:
                    self.send_header("Location", location)
                self.end_headers()
                if send_body:
                    self.wfile.write(body)
                return
            target = resolve_feed_file(channel, self.path)
            if target is None:
                self.send_error(404)
                return
            try:
                handle = target.open("rb")
                size = os.fstat(handle.fileno()).st_size
            except OSError:
                self.send_error(404)
                return
            with handle:
                self.send_response(200)
                self.send_header("Content-Type", _content_type(target))
                self.send_header("Content-Length", str(size))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                if send_body:
                    try:
                        shutil.copyfileobj(handle, self.wfile, length=1024 * 1024)
                    except (BrokenPipeError, ConnectionResetError):
                        pass

        def do_GET(self) -> None:
            self._handle(True)

        def do_HEAD(self) -> None:
            self._handle(False)

    class Server(ThreadingHTTPServer):
        address_family = family
        allow_reuse_address = True
        daemon_threads = True

    return Server((bind_host, bind_port), FeedHandler)
