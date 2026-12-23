"""Offline tests for nightly release detection, channel promotion, failure retention, and channel rollback."""

from __future__ import annotations

import io
import json
import pathlib
import random
import subprocess
import tarfile
import tempfile
import threading
import unittest
import urllib.error
import urllib.request

from offline_fixture import FleetCheckout, build_offline_repo_and_patch
from update_core import PLATFORMS, UpdateError, archive_stem, select_newest_nightly
from update_channel import fleet_release, make_feed_server, promote, rollback, verify_release
import update_channel
from unittest.mock import patch


class TestT3ChannelPromotion(unittest.TestCase):
    def test_detect_nightly_selection_property(self) -> None:
        rng = random.Random(20261213)
        for _ in range(200):
            valid_tuples: list[tuple[int, int, int, int, int]] = []
            releases: list[dict[str, object]] = []
            for _ in range(rng.randint(0, 6)):
                major = rng.randint(0, 2)
                minor = rng.randint(0, 5)
                patch = rng.randint(0, 20)
                date_num = rng.randint(20261201, 20261231)
                build_num = rng.randint(1, 9999)
                is_draft = rng.choice([False, False, True])
                releases.append(
                    {
                        "tag_name": f"v{major}.{minor}.{patch}-nightly.{date_num}.{build_num}",
                        "draft": is_draft,
                        "prerelease": True,
                        "target_commitish": f"{build_num:040x}",
                        "published_at": "2026-12-13T12:00:00Z",
                    }
                )
                if not is_draft:
                    valid_tuples.append((major, minor, patch, date_num, build_num))
            releases.extend(
                [
                    {"tag_name": "v9.9.9", "draft": False},
                    {"tag_name": "v9.9.9-preview.20261231.9999", "draft": False},
                    {"tag_name": "v0.1.17-nightly.20261231.9999+extra", "draft": False},
                    {"tag_name": "not-a-tag", "draft": False},
                ]
            )
            rng.shuffle(releases)
            picked = select_newest_nightly(releases)
            if not valid_tuples:
                self.assertIsNone(picked)
            else:
                expected = max(valid_tuples)
                expected_version = f"{expected[0]}.{expected[1]}.{expected[2]}-nightly.{expected[3]}.{expected[4]}"
                self.assertIsNotNone(picked)
                assert picked is not None
                self.assertEqual(picked["version"], expected_version)
                self.assertEqual(picked["tag"], f"v{expected_version}")

    def test_only_a_verified_release_can_replace_the_feed(self):
        def build(_fleet, source, commit, version, spec, archive):
            self.assertIn("return 'fleet'", (source / "src/delegation.ts").read_text())
            if (source / "FAIL_PROOF").exists():
                raise subprocess.CalledProcessError(1, "proof")
            if (source / "FAIL_BUILD").exists():
                archive.write_bytes(b"truncated")
                return
            member = tarfile.TarInfo(archive_stem(version, spec) + "/t3")
            member.size = len(commit)
            with tarfile.open(archive, "w:gz") as bundle:
                bundle.addfile(member, io.BytesIO(commit.encode()))

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            repo, diff, commits = build_offline_repo_and_patch(root)
            channel = root / "channel"
            spec = PLATFORMS["darwin-arm64"]
            first, second, proof_error, build_error, conflict = commits

            fleet = FleetCheckout(root, commits, diff)

            def publish(version, sha=None):
                fleet.release(version, sha)
                return promote(channel, spec, fleet_release())

            with patch.multiple(update_channel, DEFAULT_REPO_URL=repo.as_uri(),
                                prove_and_build=build, **fleet.settings):
                self.assertEqual(publish(first), "promoted")
                self.assertEqual(publish(second), "promoted")
                self.assertEqual(publish(second), "up-to-date")
                current = channel / "current"
                before = verify_release(current, spec)
                first_folder = current / ("v" + first)
                self.assertTrue((first_folder / "SHA256SUMS").is_file())
                self.assertTrue((first_folder / "manifest.json").is_file())
                self.assertTrue(next(first_folder.glob("*.tar.gz")).is_file())
                for version, error in [(proof_error, subprocess.CalledProcessError),
                                       (build_error, UpdateError), (conflict, UpdateError),
                                       (first, UpdateError)]:
                    with self.assertRaises(error):
                        publish(version)
                    self.assertEqual(verify_release(current, spec), before)
                with self.assertRaises(UpdateError):
                    publish(proof_error, "0" * 40)
                with self.assertRaises(UpdateError):
                    publish(second, "0" * 40)
                self.assertEqual(verify_release(current, spec), before)
                next((current / ("v" + second)).glob("*.tar.gz")).write_bytes(b"damaged")
                with self.assertRaises(UpdateError):
                    verify_release(current, spec)
                self.assertEqual(rollback(channel, spec), first)
                self.assertFalse((current / ("v" + second)).exists())
                with self.assertRaises(UpdateError):
                    publish(second)
                self.assertEqual(verify_release(current, spec)["version"], first)

                # An interrupted final rename must not expose a partial feed.
                with patch.object(update_channel.os, "replace", side_effect=OSError("disk full")):
                    with self.assertRaises(OSError):
                        update_channel.switch(channel, channel / ("v" + second))
                self.assertEqual(verify_release(current, spec)["version"], first)

    def test_feed_server_follows_current_and_hides_withdrawn_or_parent_files(self):
        def build(_fleet, source, commit, version, spec, archive):
            member = tarfile.TarInfo(archive_stem(version, spec) + "/t3")
            member.size = len(commit)
            with tarfile.open(archive, "w:gz") as bundle:
                bundle.addfile(member, io.BytesIO(commit.encode()))

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            repo, diff, commits = build_offline_repo_and_patch(root)
            channel = root / "channel"
            spec = PLATFORMS["darwin-arm64"]
            first, second, *_ = commits
            for bad_host in ("0.0.0.0", "::", "", "192.168.1.5", "example.com"):
                with self.assertRaises(UpdateError):
                    make_feed_server(channel, bad_host, 0)
            for bad_port in (-1, 65536, 99999):
                with self.assertRaises(UpdateError):
                    make_feed_server(channel, "127.0.0.1", bad_port)
            fleet = FleetCheckout(root, commits, diff)
            server = make_feed_server(channel, "127.0.0.1", 0)
            port = server.server_address[1]
            self.assertGreater(port, 0)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            base = f"http://127.0.0.1:{port}"
            def assert_not_found(url_path: str) -> None:
                with self.assertRaises(urllib.error.HTTPError) as raised:
                    urllib.request.urlopen(f"{base}{url_path}")
                self.assertEqual(raised.exception.code, 404, url_path)
                raised.exception.close()

            try:
                assert_not_found("/manifest.json")

                with patch.multiple(update_channel, DEFAULT_REPO_URL=repo.as_uri(),
                                    prove_and_build=build, **fleet.settings):
                    fleet.release(first)
                    promote(channel, spec, fleet_release())
                    fleet.release(second)
                    promote(channel, spec, fleet_release())

                    with urllib.request.urlopen(f"{base}/manifest.json") as resp:
                        self.assertEqual(json.loads(resp.read())["version"], second)
                    with urllib.request.urlopen(f"{base}/{spec.feed_file}") as resp:
                        self.assertEqual(resp.read().decode(), f"version: {second}\n")
                    with urllib.request.urlopen(f"{base}/v{first}/manifest.json") as resp:
                        self.assertEqual(json.loads(resp.read())["version"], first)

                    for bad in ("/", "/.lock", "/../channel/.lock", "/%2e%2e/.lock", f"/v{second}/../.lock"):
                        assert_not_found(bad)
                    self.assertIsNone(update_channel.resolve_feed_file(channel, "//["))

                    rollback(channel, spec)
                    with urllib.request.urlopen(f"{base}/manifest.json") as resp:
                        self.assertEqual(json.loads(resp.read())["version"], first)
                    assert_not_found(f"/v{second}/manifest.json")
            finally:
                server.shutdown()
                server.server_close()
                thread.join(timeout=5)
