#!/usr/bin/env python3
"""Publish validated T3 server nightlies for T3's own managed updater."""

import argparse
import json
from pathlib import Path
import socket
import subprocess
import sys
import time
import urllib.request

from update_channel import make_feed_server, promote, rollback, verify_release
from update_core import DEFAULT_RELEASES_URL, UpdateError, get_platform_spec, select_newest_nightly


def alert_blocked(channel: Path, version: str, stage: str) -> None:
    # Acknowledgement belongs to this builder, never to the public snapshot.
    marker = channel / ".alerted"
    key = f"{version} {stage}"
    if marker.exists() and marker.read_text() == key:
        return
    message = (f"{socket.gethostname()} could not publish T3 {version} for {channel.name}. "
               f"Failed step: {stage}. Check the Fleet T3 nightly builder log. "
               "The desktop needs verified builds from both platforms.")
    subprocess.run([Path.home() / ".local/bin/t3route", "ping", "--bot", "homelab",
                    "--title", "Fleet T3 nightly blocked", "--message", message],
                   check=True, timeout=30)
    marker.write_text(key)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["detect", "promote", "watch", "verify", "channel-rollback", "serve"])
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
            time.sleep(3600)
    version = "unknown"
    channel = None
    try:
        spec = get_platform_spec(None)
        if args.command != "detect":
            channel = args.channel_dir.resolve() / spec.key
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
    except (UpdateError, OSError, KeyError, ValueError, TypeError, subprocess.CalledProcessError) as exc:
        print(f"Nightly update failed: {exc}", file=sys.stderr)
        if args.command == "promote" and channel is not None:
            stage = exc.step if isinstance(exc, UpdateError) else ("detection" if version == "unknown" else "build")
            try:
                alert_blocked(channel, version, stage)
            except (OSError, subprocess.SubprocessError) as alert_error:
                print(f"ALERT DELIVERY FAILED: {alert_error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
