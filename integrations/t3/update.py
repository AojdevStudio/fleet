#!/usr/bin/env python3
"""Publish validated T3 server nightlies for T3's own managed updater."""

import argparse
import json
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

import update_channel
from update_channel import make_feed_server, promote, rollback, verify_release
from update_core import DEFAULT_RELEASES_URL, UpdateError, get_platform_spec, select_newest_nightly


def alert_once(marker: Path, key: str, title: str, message: str) -> None:
    # Acknowledgement belongs to this builder, never to the public snapshot.
    # The marker is written only after delivery, so a failed send is retried on the next run.
    if marker.exists() and marker.read_text() == key:
        return
    subprocess.run([Path.home() / ".local/bin/t3route", "ping", "--bot", "homelab",
                    "--title", title, "--message", message], check=True, timeout=30)
    marker.write_text(key)


def drift(channel: Path) -> int:
    """Apply the Fleet patches to the tip of upstream's default branch, before a nightly carries it."""
    with tempfile.TemporaryDirectory() as tmp:
        source = Path(tmp) / "source"
        try:
            subprocess.run(["git", "clone", "--quiet", "--depth", "1", update_channel.DEFAULT_REPO_URL, source],
                           check=True, timeout=600)
            head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip()
        except (OSError, subprocess.SubprocessError) as exc:
            # A failed clone says nothing about drift, so it only logs.
            print(f"Drift check could not read upstream: {exc}", file=sys.stderr)
            return 1
        for patch in update_channel.PATCHES:
            applied = subprocess.run(["git", "apply", patch], cwd=source, text=True, stderr=subprocess.PIPE)
            if applied.returncode:
                break
        else:
            (channel / ".drift").unlink(missing_ok=True)
            print(f"Upstream {head} takes the Fleet patches.")
            return 0
    error = (applied.stderr.strip().splitlines() or ["git apply failed with no message."])[0]
    print(f"Upstream {head} does not take {patch.name}: {error}", file=sys.stderr)
    message = (f"{socket.gethostname()} found that upstream T3 {head} does not take {patch.name}. "
               f"Git said: {error}. "
               "The next nightly will stop at the patch step until the patches are rebased.")
    # The line number moves with every upstream edit, so the marker keeps only the patch and the file.
    key = f"{patch.name} {re.sub(r':[0-9]+$', '', error)}"
    try:
        channel.mkdir(parents=True, exist_ok=True)
        alert_once(channel / ".drift", key, "Fleet T3 patch drift", message)
    except (OSError, subprocess.SubprocessError) as alert_error:
        print(f"ALERT DELIVERY FAILED: {alert_error}", file=sys.stderr)
    return 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["detect", "promote", "drift", "watch", "verify", "channel-rollback", "serve"])
    parser.add_argument("--channel-dir", type=Path, help="Private build directory on the native builder")
    parser.add_argument("--host", default="127.0.0.1", help="Loopback bind host for serve")
    parser.add_argument("--port", type=int, default=18451, help="Loopback bind port for serve")
    args = parser.parse_args()
    if args.command != "detect" and not args.channel_dir:
        parser.error("--channel-dir is required")
    if args.command == "watch":
        # One child per check picks up reviewed patch changes without overlapping builds.
        while True:
            result = subprocess.run([sys.executable, "-B", __file__, "promote", "--channel-dir", args.channel_dir])
            if result.returncode:
                print("Promotion failed. Retrying in one hour.", file=sys.stderr, flush=True)
            # Drift reports itself, so its result does not change this loop.
            subprocess.run([sys.executable, "-B", __file__, "drift", "--channel-dir", args.channel_dir])
            time.sleep(3600)
    version = None
    try:
        spec = get_platform_spec(None)
        channel = args.channel_dir.resolve() / spec.key if args.channel_dir else None
        if args.command == "drift":
            return drift(channel)
        if args.command in ("detect", "promote"):
            with urllib.request.urlopen(DEFAULT_RELEASES_URL, timeout=30) as response:
                releases = json.load(response)
            if not isinstance(releases, list) or not all(isinstance(r, dict) for r in releases):
                raise UpdateError("detect", "Expected the GitHub releases index.")
            picked = select_newest_nightly(releases)
            if not picked:
                raise UpdateError("detect", "No published nightly found.")
            if args.command == "detect":
                print(json.dumps(picked))
                return 0
            version = picked["version"]
        if args.command == "serve":
            server = make_feed_server(channel, args.host, args.port)
            bound_host, bound_port = server.server_address[:2]
            display_host = f"[{bound_host}]" if ":" in str(bound_host) else bound_host
            print(f"Serving {channel / 'current'} on http://{display_host}:{bound_port}", flush=True)
            try:
                server.serve_forever()
            except KeyboardInterrupt:
                pass
            finally:
                server.server_close()
            return 0
        if args.command == "channel-rollback":
            print("Restored feed", rollback(channel, spec))
        elif args.command == "promote":
            print(promote(channel, spec, picked))
        print(json.dumps(verify_release(channel / "current", spec), indent=2))
        if args.command == "promote":
            (channel / ".alerted").unlink(missing_ok=True)
        return 0
    except (UpdateError, OSError, KeyError, ValueError, TypeError, subprocess.SubprocessError) as exc:
        print(f"Nightly update failed: {exc}", file=sys.stderr)
        # A failed read of the release index blocks no build, so it only logs.
        if args.command == "promote" and version:
            stage = exc.step if isinstance(exc, UpdateError) else "build"
            message = (f"{socket.gethostname()} could not publish T3 {version} for {channel.name}. "
                       f"Failed step: {stage}. Check the Fleet T3 nightly builder log. "
                       "The desktop needs verified builds from both platforms.")
            try:
                alert_once(channel / ".alerted", f"{version} {stage}", "Fleet T3 nightly blocked", message)
            except (OSError, subprocess.SubprocessError) as alert_error:
                print(f"ALERT DELIVERY FAILED: {alert_error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
