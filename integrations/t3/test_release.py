"""Fleet releases on one unchanged upstream commit, from the pin to the desktop's download."""

import io
import json
from pathlib import Path
import random
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from offline_fixture import FleetCheckout, build_offline_repo_and_patch
import desktop_feed
import update_channel
from update_channel import fleet_release, promote, rollback, verify_release
from update_core import (
    PLATFORMS, REPO_ROOT, T3_DIR, UpdateError, archive_file_name, archive_stem, fleet_version, parse_nightly_version,
    parse_release, sha256_file,
)



def build(_fleet, source, _commit, version, spec, archive):
    """Package the patched source, so the archive carries the behavior its patch gives it."""
    behavior = (source / "src/delegation.ts").read_bytes()
    member = tarfile.TarInfo(archive_stem(version, spec) + "/t3")
    member.size = len(behavior)
    with tarfile.open(archive, "w:gz") as bundle:
        bundle.addfile(member, io.BytesIO(behavior))


class TestFleetRelease(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        upstream, diff, self.commits = build_offline_repo_and_patch(self.root)
        # The second nightly has the first one's date. The third is a day later.
        self.base, self.same_day, self.next_base = list(self.commits)[:3]
        self.mac, self.linux = (self.root / name for name in ("darwin-arm64", "linux-x64"))
        self.fleet = FleetCheckout(self.root, self.commits, diff)
        self.original = diff.read_text()
        self.behave("baseline")
        settings = patch.multiple(update_channel, DEFAULT_REPO_URL=upstream.as_uri(), prove_and_build=build,
                                  **self.fleet.settings)
        settings.start()
        self.addCleanup(settings.stop)

    def behave(self, text):
        self.fleet.patch.write_text(self.original.replace("fleet placement enabled", text))

    def publish(self, channel, revision=None, upstream=None):
        if revision is not None:
            self.fleet.release(upstream or self.base, revision=revision)
        return promote(channel, PLATFORMS[channel.name], fleet_release())

    def running(self, channel, version=None):
        """What an installed server would do: the source packaged for this version."""
        spec = PLATFORMS[channel.name]
        version = version or verify_release(channel / "current", spec)["version"]
        name = archive_file_name(version, spec)
        with tarfile.open(channel / "current" / f"v{version}" / name) as bundle:
            return bundle.extractfile(archive_stem(version, spec) + "/t3").read().decode()

    def test_two_updates_and_a_recovery_share_one_upstream_commit(self):
        seen = []
        for revision, behavior in enumerate(("baseline", "update A", "update B", "update A")):
            self.behave(behavior)
            self.assertEqual(self.publish(self.mac, revision), "promoted")
            info = verify_release(self.mac / "current", PLATFORMS[self.mac.name])
            self.assertEqual((info["upstream"], info["commit"], info["revision"], info["fleetCommit"]),
                             (self.base, self.commits[self.base], revision, self.fleet.git("rev-parse", "HEAD")))
            self.assertIn(behavior, self.running(self.mac))
            seen.append(info)
        baseline, a, b, restored = seen
        # The updater installs only a higher version, so each release must outrank the last.
        order = [parse_nightly_version(info["version"]).sort_key for info in seen]
        self.assertEqual(order, sorted(set(order)))
        self.assertEqual(baseline["version"], self.base)
        self.assertEqual(restored["patches"], a["patches"])
        self.assertEqual(self.running(self.mac), self.running(self.mac, a["version"]))
        self.assertNotEqual(self.running(self.mac), self.running(self.mac, b["version"]))
        # Every published archive is still the one its manifest named.
        for info in seen:
            folder = self.mac / "current" / f"v{info['version']}"
            self.assertEqual(json.loads((folder / "manifest.json").read_text()), info)
            self.assertEqual(update_channel.sha256_file(
                folder / archive_file_name(info["version"], PLATFORMS[self.mac.name])), info["archiveSha256"])

    def test_a_revision_names_one_release_on_both_builders(self):
        for channel in (self.mac, self.linux):
            self.publish(channel, 0)
        self.assertEqual(self.publish(self.mac, 1), "promoted")
        self.assertEqual(self.publish(self.mac), "up-to-date")
        before = (self.mac / "current/manifest.json").read_bytes()
        # A patch that release.json does not name.
        self.behave("changed")
        self.fleet.commit()
        for channel in (self.mac, self.linux):
            with self.assertRaisesRegex(UpdateError, "other patches than release.json"):
                self.publish(channel)
        # The same revision for other patches. Linux never saw the first one, and refuses it too.
        for channel in (self.mac, self.linux):
            with self.assertRaisesRegex(UpdateError, "for another release"):
                self.publish(channel, 1)
        self.assertEqual((self.mac / "current/manifest.json").read_bytes(), before)
        # Without its full history, a builder cannot know that the revision was used.
        full = self.fleet.root
        with patch.object(update_channel, "REPO_ROOT", self.root / "shallow"):
            subprocess.run(["git", "clone", "-q", "--depth", "1", full.as_uri(), self.root / "shallow"], check=True)
            # The refusal names the version, so the next refused one sends its own alert.
            with self.assertRaisesRegex(UpdateError, f"{fleet_version(self.base, 1)} needs .* full Git history"):
                self.publish(self.linux)
        for channel in (self.mac, self.linux):
            self.assertEqual(self.publish(channel, 2), "promoted")

    def test_a_malformed_release_can_be_corrected(self):
        with self.assertRaisesRegex(UpdateError, "from 0 to 999"):
            self.publish(self.mac, 1000)
        self.assertEqual(self.publish(self.mac, 2), "promoted")

    def test_history_survives_a_reverted_pin(self):
        self.publish(self.mac, 1)
        self.fleet.pin.unlink()
        self.fleet.commit()
        self.behave("changed")
        with self.assertRaisesRegex(UpdateError, "for another release"):
            self.publish(self.mac, 1)
        self.assertEqual(self.publish(self.mac, 2), "promoted")

    def test_a_release_outranks_every_published_one(self):
        """T3 installs only a higher version, and a server can still run a withdrawn release."""
        spec = PLATFORMS[self.mac.name]
        for revision in (0, 1):
            self.publish(self.mac, revision)
        # Another nightly of the same day ranks below a revision, so it needs one too.
        with self.assertRaisesRegex(UpdateError, "downgrade version"):
            self.publish(self.mac, 0, self.same_day)
        self.assertEqual(self.publish(self.mac, 1, self.same_day), "promoted")
        rollback(self.mac, spec)
        with self.assertRaisesRegex(UpdateError, "withdrawn"):
            self.publish(self.mac, 1, self.same_day)
        with self.assertRaisesRegex(UpdateError, "downgrade"):
            self.publish(self.mac, 2)
        self.assertEqual(self.publish(self.mac, 2, self.same_day), "promoted")

    def test_a_revision_cannot_lift_an_older_upstream_over_a_newer_one(self):
        """An older upstream can lack a database migration that a server already ran."""
        self.publish(self.mac, 0, self.same_day)
        with self.assertRaisesRegex(UpdateError, "downgrade upstream"):
            self.publish(self.mac, 1)

    def test_a_release_is_built_from_the_commit_it_names(self):
        """Astra's case: the checkout moves to another release and back while this one builds."""
        self.publish(self.mac, 0)
        source = self.fleet.release(self.base, revision=1)
        clone = update_channel.clone_upstream

        def moved(*args, **kwargs):
            self.behave("another release")
            self.fleet.release(self.base, revision=2)
            clone(*args, **kwargs)

        def moved_back(*args):
            self.fleet.git("reset", "-q", "--hard", source)
            build(*args)

        with patch.multiple(update_channel, clone_upstream=moved, prove_and_build=moved_back):
            self.assertEqual(self.publish(self.mac), "promoted")
        info = json.loads((self.mac / "current/manifest.json").read_text())
        self.assertEqual((info["revision"], info["fleetCommit"]), (1, source))
        self.assertIn("baseline", self.running(self.mac))
        # An edit that no commit holds is not part of any release.
        self.fleet.release(self.base, revision=3)
        self.behave("uncommitted")
        self.assertEqual(self.publish(self.mac), "promoted")
        self.assertIn("baseline", self.running(self.mac))

    def test_the_desktop_gets_only_a_nightly_that_its_servers_can_get(self):
        (self.mac / "current").parent.mkdir()
        (self.mac / ".desktop-peer").write_text("https://peer.test/t3")

        def read(url):
            if url.startswith(desktop_feed.RELEASES):
                version = url.split("/v")[-1].split("/")[0]
                return (f"version: {version}\nfiles:\n  - url: T3-Code-{version}-arm64.zip\n"
                        f"    sha512: {'A' * 86}==\n    size: 7\n").encode()
            return (self.linux / "current" / url.removeprefix("https://peer.test/t3/")).read_bytes()

        def offered():
            body = desktop_feed.desktop_response(self.mac, "/desktop/nightly-mac.yml")[2].decode()
            return body.splitlines()[0].removeprefix("version: ").strip("'")

        def asset(version):
            return desktop_feed.desktop_response(self.mac, f"/desktop/v{version}/SHA256SUMS")[:2]

        class Found:
            def __enter__(self):
                return self

            def __exit__(self, *_):
                return False

        with patch.multiple(desktop_feed, read_url=read, urlopen=lambda *_, **__: Found()):
            for revision in (0, 1):
                for channel in (self.mac, self.linux):
                    self.publish(channel, revision)
            # GitHub has no release under the Fleet version.
            self.assertEqual(offered(), self.base)
            self.assertEqual(asset(self.base), (302, f"{desktop_feed.RELEASES}/v{self.base}/SHA256SUMS"))
            self.assertEqual(asset(fleet_version(self.base, 1)), (404, ""))
            # Published only as a revision, so a server could not follow the desktop to it.
            for channel in (self.mac, self.linux):
                self.publish(channel, 1, self.same_day)
            self.assertEqual((offered(), asset(self.same_day)[0]), (self.base, 404))
            # A new nightly reaches the desktop only when both builders publish it.
            self.publish(self.mac, 0, self.next_base)
            self.assertEqual((offered(), asset(self.next_base)[0]), (self.base, 404))
            self.publish(self.linux, 0, self.next_base)
            self.assertEqual((offered(), asset(self.next_base)[0]), (self.next_base, 302))

    def test_version_order_follows_base_then_revision(self):
        rng = random.Random(2777)
        for _ in range(500):
            date, build_number = rng.randint(20261201, 20261231), rng.randint(1, 9999)
            pins = [(date, build_number + rng.randint(0, 2), rng.randint(1, 999)) for _ in range(2)]
            versions = [fleet_version(f"0.1.18-nightly.{d}.{b}", r) for d, b, r in pins]
            keys = [parse_nightly_version(v).sort_key for v in versions]
            self.assertEqual(keys[0] < keys[1], pins[0] < pins[1])
            self.assertEqual(keys[0] == keys[1], pins[0] == pins[1])
        self.assertEqual(fleet_version("0.1.18-nightly.20261223.6670", 0), "0.1.18-nightly.20261223.6670")
        self.assertEqual(fleet_version("0.1.18-nightly.20261223.6670", 1), "0.1.18-nightly.20261223.6670001")

    def test_a_malformed_pin_is_refused(self):
        good = dict(upstream=self.base, commit="a" * 40, revision=1, patches={})
        for change in (dict(upstream="v" + self.base), dict(upstream="0.1.18"), dict(commit="main"),
                       dict(revision=-1), dict(revision=1000), dict(revision=True), dict(revision="1"),
                       dict(patches=None)):
            with self.subTest(change), self.assertRaises(UpdateError):
                parse_release(json.dumps(good | change).encode())

    def test_the_tracked_pin_names_the_tracked_patches(self):
        """A patch change that leaves release.json alone fails here, before it merges."""
        folder = REPO_ROOT / T3_DIR
        release = parse_release((folder / "release.json").read_bytes())
        self.assertEqual(release["patches"], {p.name: sha256_file(p) for p in folder.glob("*.patch")})


if __name__ == "__main__":
    unittest.main()
