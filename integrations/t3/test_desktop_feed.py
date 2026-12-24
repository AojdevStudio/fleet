"""Two real offline builders and the HTTP boundary used by the desktop."""

from contextlib import ExitStack
from http.client import HTTPConnection, IncompleteRead
import io
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import threading
import unittest
from unittest.mock import patch
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

import desktop_feed
from offline_fixture import FleetCheckout, build_offline_repo_and_patch
import update
import update_channel
from update_channel import fleet_release, make_feed_server, promote, rollback
from update_core import PLATFORMS, archive_file_name, archive_stem, fleet_version


class DesktopFeed(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        repo, diff, self.commits = build_offline_repo_and_patch(self.root)
        self.fleet = FleetCheckout(self.root, self.commits, diff)
        self.first, self.second, self.third, self.fourth, self.conflict = self.commits
        self.mac = self.root / "darwin-arm64"
        self.linux = self.root / "linux-x64"

        def build(_fleet, source, commit, version, spec, archive):
            member = tarfile.TarInfo(archive_stem(version, spec) + "/t3")
            member.size = len(commit)
            with tarfile.open(archive, "w:gz") as bundle:
                bundle.addfile(member, io.BytesIO(commit.encode()))

        stack.enter_context(patch.multiple(update_channel, DEFAULT_REPO_URL=repo.as_uri(),
                                           prove_and_build=build, **self.fleet.settings))
        stack.enter_context(patch.object(update, "REPO_ROOT", self.fleet.root))

    def publish(self, channel, version):
        self.fleet.release(version)
        promote(channel, PLATFORMS[channel.name], fleet_release())

    def serve(self, channel):
        server = make_feed_server(channel, "127.0.0.1", 0)
        self.addCleanup(server.server_close)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        return server.server_port

    def test_offer_requires_both_builds(self):
        for channel in (self.mac, self.linux):
            self.publish(channel, self.first)
        self.publish(self.mac, self.second)
        peer = f"http://127.0.0.1:{self.serve(self.linux)}"
        port = self.serve(self.mac)
        (self.mac / ".desktop-peer").write_text("https://linux.example.test\n")
        outage = None

        def fetch(request, timeout):
            request = Request(request) if isinstance(request, str) else request
            if request.full_url.startswith(desktop_feed.RELEASES):
                version = request.full_url.split("/")[-2][1:]
                return io.BytesIO((f"version: '{version}'\nfiles:\n"
                                   f"  - url: T3-Code-{version}-arm64.zip\n"
                                   f"    sha512: {'A' * 86}==\n    size: 42\n").encode())
            if outage:
                raise outage
            return urlopen(Request(peer + request.selector, method=request.get_method()), timeout=timeout)

        def get(path):
            connection = HTTPConnection("127.0.0.1", port)
            self.addCleanup(connection.close)
            connection.request("GET", path)
            response = connection.getresponse()
            return response.status, response.getheader("Location"), response.read().decode()

        def offered():
            status, _, body = get("/desktop/nightly-mac.yml?noCache=test")
            if status != 200:
                return status
            version = body.splitlines()[0].removeprefix("version: ").strip("'")
            self.assertIn(f"  - url: {desktop_feed.RELEASES}/v{version}/T3-Code-{version}-arm64.zip\n", body)
            return version

        def asset(version, name="SHA256SUMS"):
            return get(f"/desktop/v{version}/{name}")[:2]

        def linux_manifest(version):
            return self.linux / "current" / ("v" + version) / "manifest.json"

        with patch.object(desktop_feed, "urlopen", fetch):
            # Upstream and the Mac builder are ahead. Linux has never built the newer nightly.
            self.assertEqual(offered(), self.first)
            self.assertEqual(asset(self.second), (404, None))
            archive = archive_file_name(self.first, PLATFORMS["darwin-arm64"])
            for name in ("SHA256SUMS", archive):
                self.assertEqual(asset(self.first, name), (302, f"{desktop_feed.RELEASES}/v{self.first}/{name}"))
            self.assertEqual(asset(self.first, "manifest.json"), (404, None))
            self.assertEqual(get("/desktop/v0.1.17/SHA256SUMS")[0], 404)
            self.assertEqual(get("/desktop/latest-mac.yml")[0], 404)

            self.publish(self.linux, self.second)
            self.assertEqual(offered(), self.second)

            original = linux_manifest(self.second).read_text()
            for other in (dict(commit="0" * 40), dict(patches={"fleet.patch": "0" * 64})):
                linux_manifest(self.second).write_text(json.dumps(json.loads(original) | other))
                self.assertEqual(offered(), self.first)
            linux_manifest(self.second).write_text(original)
            archive = next((self.mac / "current" / ("v" + self.second)).glob("*.tar.gz"))
            archive.rename(archive.with_suffix(".away"))
            self.assertEqual(offered(), self.first)
            archive.with_suffix(".away").rename(archive)
            self.assertEqual(offered(), self.second)

            # Each builder skips a nightly that the other one built.
            self.publish(self.mac, self.third)
            self.publish(self.linux, self.fourth)
            self.assertEqual(offered(), self.second)

            for _ in range(2):
                rollback(self.mac, PLATFORMS[self.mac.name])
            self.assertEqual(offered(), self.first)
            self.assertEqual(asset(self.second), (404, None))

            # An unknown peer state is retried. It is never read as an unpublished version.
            for outage in (HTTPError(peer, 500, "down", {}, None), URLError("down"), IncompleteRead(b"")):
                self.assertEqual(offered(), 503)
                self.assertEqual(asset(self.first), (503, None))
            outage = None
            next(linux_manifest(self.first).parent.glob("*.tar.gz")).unlink()
            self.assertEqual(offered(), 503)
            self.assertEqual(asset(self.first), (404, None))

    def test_patch_failure_alert_retries_until_delivered(self):
        self.publish(self.mac, self.first)

        self.fleet.release(self.conflict)
        sender = self.root / ".local/bin/t3route"
        sender.parent.mkdir(parents=True)
        sender.write_text('#!/bin/sh\necho "$@" >> "$0.log"\ntest -f "$0.ready"\n')
        sender.chmod(0o700)
        with patch.object(Path, "home", return_value=self.root), \
                patch.object(update, "get_platform_spec", return_value=PLATFORMS[self.mac.name]), \
                patch("sys.argv", ["update.py", "promote", "--channel-dir", str(self.root)]):
            self.assertEqual(update.main(), 1)
            Path(str(sender) + ".ready").touch()
            self.assertEqual(update.main(), 1)
            self.assertEqual(update.main(), 1)
            self.assertEqual(json.loads((self.mac / "current/manifest.json").read_bytes())["version"], self.first)
            # A good build ends the incident, so the same failure later alerts again.
            self.fleet.release(self.second)
            self.assertEqual(update.main(), 0)
            self.fleet.release(self.conflict)
            self.assertEqual(update.main(), 1)
            # A missing pin blocks every release, so it alerts too.
            self.fleet.pin.unlink()
            self.fleet.commit()
            self.assertEqual(update.main(), 1)
        messages = Path(str(sender) + ".log").read_text().splitlines()
        self.assertEqual(len(messages), 4)
        self.assertIn("could not publish T3 release.json", messages.pop())
        for message in messages:
            self.assertIn(self.conflict, message)
            self.assertIn("Failed step: patch", message)

    def test_drift_alerts_once_per_failure_before_a_nightly(self):
        clean = update_channel.DEFAULT_REPO_URL
        # A copy of upstream whose default branch moved onto the conflicting commit.
        drifted = self.root / "drifted"
        shutil.copytree(self.root / "upstream-t3", drifted)
        subprocess.run(["git", "checkout", "-q", "-B", "main", self.commits[self.conflict]], cwd=drifted, check=True)
        sender = self.root / ".local/bin/t3route"
        sender.parent.mkdir(parents=True)
        # Only a delivered alert reaches the log.
        sender.write_text('#!/bin/sh\ntest -f "$0.ready" || exit 1\necho "$@" >> "$0.log"\n')
        sender.chmod(0o700)
        log = Path(str(sender) + ".log")

        def drift(url):
            update_channel.DEFAULT_REPO_URL = url
            return update.main()

        def sent():
            return log.read_text().splitlines() if log.exists() else []

        with patch.object(Path, "home", return_value=self.root), \
                patch.object(update, "get_platform_spec", return_value=PLATFORMS[self.mac.name]), \
                patch("sys.argv", ["update.py", "drift", "--channel-dir", str(self.root)]):
            self.assertEqual((drift(clean), sent()), (0, []))
            # A failed delivery is retried on the next run.
            self.assertEqual((drift(drifted.as_uri()), sent()), (1, []))
            Path(str(sender) + ".ready").touch()
            self.assertEqual((drift(drifted.as_uri()), len(sent())), (1, 1))
            self.assertEqual((drift(drifted.as_uri()), len(sent())), (1, 1))
            # A clean run ends the incident, so the same drift later alerts again.
            self.assertEqual((drift(clean), len(sent())), (0, 1))
            self.assertFalse((self.mac / ".drift").exists())
            self.assertEqual((drift(drifted.as_uri()), len(sent())), (1, 2))
            # A clone that fails says nothing about drift.
            self.assertEqual((drift((self.root / "missing").as_uri()), len(sent())), (1, 2))
        conflict_commit = self.commits[self.conflict]
        for message in sent():
            self.assertIn("--title Fleet T3 patch drift", message)
            self.assertIn(f"upstream T3 {conflict_commit} does not take fleet.patch", message)
            self.assertIn("src/delegation.ts", message)
            self.assertIn("Rebase the patches before moving release.json to a newer one.", message)

    def test_updated_patch_needs_a_new_revision_of_the_same_nightly(self):
        self.publish(self.mac, self.first)
        manifest_path = self.mac / "current/manifest.json"
        before_bytes = manifest_path.read_bytes()
        before_patches = json.loads(before_bytes)["patches"]

        # The patch changes while Fleet stays on the same nightly.
        patch_file = self.fleet.patch
        patch_file.write_text(
            patch_file.read_text().replace("// fleet placement enabled", "// fleet placement rebased")
        )
        rebased_digest = update_channel.sha256_file(patch_file)
        self.assertNotEqual(before_patches["fleet.patch"], rebased_digest)


        upstream = self.fleet.release

        sender = self.root / ".local/bin/t3route"
        sender.parent.mkdir(parents=True)
        sender.write_text('#!/bin/sh\necho "$@" >> "$0.log"\n')
        sender.chmod(0o700)
        log = Path(str(sender) + ".log")

        def sent():
            return log.read_text().splitlines() if log.exists() else []

        with patch.object(Path, "home", return_value=self.root), \
                patch.object(update, "get_platform_spec", return_value=PLATFORMS[self.mac.name]), \
                patch("sys.argv", ["update.py", "promote", "--channel-dir", str(self.root)]):
            # Neither the patch nor the upstream commit of a published version may change. Each mistake alerts.
            for count, commit in enumerate((None, "0" * 40), 1):
                upstream(self.first, commit)
                self.assertEqual((update.main(), len(sent())), (1, count))
                self.assertIn("for another release", sent()[-1])
                self.assertEqual(manifest_path.read_bytes(), before_bytes)

            # A new revision publishes the updated patch on the same nightly and clears the alert marker.
            upstream(self.first, revision=1)
            self.assertEqual((update.main(), len(sent())), (0, 2))
            self.assertFalse((self.mac / ".alerted").exists())
            after = json.loads(manifest_path.read_bytes())
            self.assertEqual((after["upstream"], after["commit"]), (self.first, self.commits[self.first]))
            self.assertEqual(after["patches"]["fleet.patch"], rebased_digest)

            # A damaged published archive must still fail verification and alert.
            next((self.mac / "current" / ("v" + after["version"])).glob("*.tar.gz")).write_bytes(b"damaged")
            self.assertEqual((update.main(), len(sent())), (1, 3))
            self.assertIn("Failed step: verify", sent()[-1])

    def test_each_refused_release_alerts_once(self):
        """Also on a new builder, which has no channel folder yet."""
        sender = self.root / ".local/bin/t3route"
        sender.parent.mkdir(parents=True)
        sender.write_text('#!/bin/sh\necho "$@" >> "$0.log"\n')
        sender.chmod(0o700)
        original = self.fleet.patch.read_text()
        self.fleet.release(self.first, revision=0)
        self.fleet.release(self.first, revision=1)

        def reused(revision):
            self.fleet.patch.write_text(original.replace("fleet placement enabled", "reused"))
            self.fleet.release(self.first, revision=revision)

        def patch_only(revision):
            self.fleet.release(self.first, revision=revision)
            self.fleet.patch.write_text(original.replace("fleet placement enabled", f"patch only {revision}"))
            self.fleet.commit()

        def short_commit(revision):
            self.fleet.release(self.first, "abc1234", revision)

        refusals = [(mistake, revision) for mistake in (reused, patch_only, short_commit) for revision in (0, 1)]
        with patch.object(Path, "home", return_value=self.root), \
                patch.object(update, "get_platform_spec", return_value=PLATFORMS[self.mac.name]), \
                patch("sys.argv", ["update.py", "promote", "--channel-dir", str(self.root / "new")]):
            for sent, (mistake, revision) in enumerate(refusals, 1):
                mistake(revision)
                for _ in range(2):
                    self.assertEqual(update.main(), 1)
                messages = Path(str(sender) + ".log").read_text().splitlines()
                self.assertEqual(len(messages), sent, mistake.__name__)
                self.assertIn(fleet_version(self.first, revision) + " ", messages[-1])

    def test_clone_retries_transient_disconnect_and_timeout_for_both_platforms(self):
        real_run = subprocess.run
        for platform_key in ("darwin-arm64", "linux-x64"):
            with self.subTest(platform=platform_key):
                case_root = self.root / f"retry-{platform_key}"
                channel = case_root / platform_key
                self.publish(channel, self.first)

                sender = case_root / ".local/bin/t3route"
                sender.parent.mkdir(parents=True)
                sender.write_text('#!/bin/sh\necho "$@" >> "$0.log"\n')
                sender.chmod(0o700)
                log = Path(str(sender) + ".log")

                def run_with_first_clone_failure(version, failure_kind):
                    clone_calls = []

                    def wrapped_run(cmd, *args, **kwargs):
                        if isinstance(cmd, (list, tuple)) and cmd and cmd[0] == "git" and "--depth" in cmd:
                            clone_calls.append((list(cmd), kwargs.get("timeout")))
                            if len(clone_calls) == 1:
                                dest = Path(cmd[-1])
                                dest.mkdir(parents=True, exist_ok=True)
                                (dest / "partial").write_text("truncated")
                                if failure_kind == "disconnect":
                                    raise subprocess.CalledProcessError(
                                        128, cmd,
                                        stderr="error: RPC failed; curl 56 Recv failure: Operation timed out\n",
                                    )
                                raise subprocess.TimeoutExpired(cmd, kwargs.get("timeout") or 1)
                        return real_run(cmd, *args, **kwargs)

                    self.fleet.release(version)
                    with patch.object(Path, "home", return_value=case_root), \
                            patch.object(update, "get_platform_spec", return_value=PLATFORMS[platform_key]), \
                            patch.object(update_channel.subprocess, "run", side_effect=wrapped_run), \
                            patch("time.sleep"), \
                            patch("sys.argv", ["update.py", "promote", "--channel-dir", str(case_root)]):
                        rc = update.main()
                    return rc, clone_calls

                for version, failure_kind in ((self.second, "disconnect"), (self.third, "timeout")):
                    rc, calls = run_with_first_clone_failure(version, failure_kind)
                    self.assertEqual(rc, 0, f"{platform_key} {failure_kind} should recover on retry")
                    self.assertEqual(len(calls), 2)
                    cmd, timeout = calls[0]
                    self.assertTrue(isinstance(timeout, (int, float)) and timeout > 0, cmd)
                    self.assertTrue(any(str(arg).startswith("http.lowSpeedLimit=") for arg in cmd), cmd)
                    self.assertTrue(any(str(arg).startswith("http.lowSpeedTime=") for arg in cmd), cmd)
                    self.assertEqual(
                        json.loads((channel / "current/manifest.json").read_text())["version"],
                        version,
                    )
                    self.assertFalse(log.exists())
                    self.assertFalse((channel / ".alerted").exists())

    def test_exhausted_clone_failure_keeps_feed_and_alerts_clone_step_for_both_platforms(self):
        real_run = subprocess.run
        for platform_key in ("darwin-arm64", "linux-x64"):
            with self.subTest(platform=platform_key):
                case_root = self.root / f"exhausted-{platform_key}"
                channel = case_root / platform_key
                self.publish(channel, self.first)
                before_bytes = (channel / "current/manifest.json").read_bytes()
                self.fleet.release(self.second)

                sender = case_root / ".local/bin/t3route"
                sender.parent.mkdir(parents=True)
                sender.write_text('#!/bin/sh\necho "$@" >> "$0.log"\n')
                sender.chmod(0o700)
                log = Path(str(sender) + ".log")

                clone_calls = 0

                def always_fail_clone(cmd, *args, **kwargs):
                    nonlocal clone_calls
                    if isinstance(cmd, (list, tuple)) and cmd and cmd[0] == "git" and "--depth" in cmd:
                        clone_calls += 1
                        raise subprocess.CalledProcessError(
                            128, cmd,
                            stderr="error: RPC failed; curl 56 Recv failure: Operation timed out\n",
                        )
                    return real_run(cmd, *args, **kwargs)

                with patch.object(Path, "home", return_value=case_root), \
                        patch.object(update, "get_platform_spec", return_value=PLATFORMS[platform_key]), \
                        patch.object(update_channel.subprocess, "run", side_effect=always_fail_clone), \
                        patch("time.sleep"), \
                        patch("sys.argv", ["update.py", "promote", "--channel-dir", str(case_root)]):
                    rc = update.main()

                self.assertEqual(rc, 1)
                self.assertEqual(clone_calls, 3)
                self.assertEqual((channel / "current/manifest.json").read_bytes(), before_bytes)
                messages = log.read_text().splitlines()
                self.assertEqual(len(messages), 1)
                self.assertIn(self.second, messages[0])
                self.assertIn(platform_key, messages[0])
                self.assertIn("Failed step: clone", messages[0])
                self.assertNotIn("Failed step: build", messages[0])
                self.assertEqual((channel / ".alerted").read_text(), f"{self.second} clone")
