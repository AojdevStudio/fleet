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
from offline_fixture import build_offline_repo_and_patch
import update
import update_channel
from update_channel import make_feed_server, promote, rollback
from update_core import PLATFORMS, archive_file_name, archive_stem


class DesktopFeed(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        repo, diff, self.commits = build_offline_repo_and_patch(self.root)
        self.first, self.second, self.third, self.fourth, self.conflict = self.commits
        self.mac = self.root / "darwin-arm64"
        self.linux = self.root / "linux-x64"

        def build(source, commit, version, spec, archive):
            member = tarfile.TarInfo(archive_stem(version, spec) + "/t3")
            member.size = len(commit)
            with tarfile.open(archive, "w:gz") as bundle:
                bundle.addfile(member, io.BytesIO(commit.encode()))

        stack.enter_context(patch.multiple(update_channel, DEFAULT_REPO_URL=repo.as_uri(),
                                           PATCHES=(diff,), prove_and_build=build))

    def publish(self, channel, version):
        promote(channel, PLATFORMS[channel.name],
                dict(version=version, tag="v" + version, commit=self.commits[version]))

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
        releases = self.root / "index.json"

        def upstream(version):
            releases.write_text(json.dumps([dict(tag_name="v" + version, draft=False,
                                                 target_commitish=self.commits[version])]))

        upstream(self.conflict)
        sender = self.root / ".local/bin/t3route"
        sender.parent.mkdir(parents=True)
        sender.write_text('#!/bin/sh\necho "$@" >> "$0.log"\ntest -f "$0.ready"\n')
        sender.chmod(0o700)
        with patch.object(Path, "home", return_value=self.root), \
                patch.object(update, "DEFAULT_RELEASES_URL", releases.as_uri()), \
                patch.object(update, "get_platform_spec", return_value=PLATFORMS[self.mac.name]), \
                patch("sys.argv", ["update.py", "promote", "--channel-dir", str(self.root)]):
            self.assertEqual(update.main(), 1)
            Path(str(sender) + ".ready").touch()
            self.assertEqual(update.main(), 1)
            self.assertEqual(update.main(), 1)
            self.assertEqual(json.loads((self.mac / "current/manifest.json").read_bytes())["version"], self.first)
            # A good build ends the incident, so the same failure later alerts again.
            upstream(self.second)
            self.assertEqual(update.main(), 0)
            upstream(self.conflict)
            self.assertEqual(update.main(), 1)
            # A failed read of the release index blocks no build.
            releases.unlink()
            self.assertEqual(update.main(), 1)
        messages = Path(str(sender) + ".log").read_text().splitlines()
        self.assertEqual(len(messages), 3)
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
            self.assertIn("The next nightly will stop at the patch step until the patches are rebased.", message)
