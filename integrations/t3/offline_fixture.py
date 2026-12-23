"""Local Git repositories for update tests."""
from __future__ import annotations

import hashlib, json, os, pathlib, subprocess


def build_offline_repo_and_patch(root: pathlib.Path) -> tuple[pathlib.Path, pathlib.Path, dict[str, str]]:
    """Create a real local Git repository mimicking upstream T3 nightlies and a real Fleet patch."""
    repo = root / "upstream-t3"
    repo.mkdir()
    git_env = {
        **os.environ,
        "GIT_AUTHOR_NAME": "Fixture",
        "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
        "GIT_COMMITTER_NAME": "Fixture",
        "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
    }

    def git(*cmd: str) -> str:
        return subprocess.check_output(["git", *cmd], cwd=repo, env=git_env, text=True).strip()

    git("init", "-q", "-b", "main")
    target = repo / "src" / "delegation.ts"
    target.parent.mkdir(parents=True)
    base_content = "export function placeDelegate() {\n  // upstream baseline\n  return 'local';\n}\n"
    target.write_text(base_content)
    (repo / "VERSION.txt").write_text("0.1.17-nightly.20261213.6158\n")
    git("add", ".")
    git("commit", "-qm", "nightly 6158")
    commits: dict[str, str] = {"0.1.17-nightly.20261213.6158": git("rev-parse", "HEAD")}
    git("tag", "v0.1.17-nightly.20261213.6158")

    target.write_text("export function placeDelegate() {\n  // fleet placement enabled\n  return 'fleet';\n}\n")
    patch_path = root / "fleet.patch"
    patch_path.write_text(subprocess.check_output(["git", "diff"], cwd=repo, env=git_env, text=True))
    target.write_text(base_content)

    # 6171: clean upstream advance where patch still applies.
    (repo / "VERSION.txt").write_text("0.1.17-nightly.20261213.6171\n")
    (repo / "CHANGELOG.md").write_text("nightly 6171\n")
    git("add", ".")
    git("commit", "-qm", "nightly 6171")
    commits["0.1.17-nightly.20261213.6171"] = git("rev-parse", "HEAD")
    git("tag", "v0.1.17-nightly.20261213.6171")

    # 6184: patch applies cleanly, proof fails.
    (repo / "VERSION.txt").write_text("0.1.17-nightly.20261214.6184\n")
    (repo / "FAIL_PROOF").write_text("1\n")
    git("add", ".")
    git("commit", "-qm", "nightly 6184")
    commits["0.1.17-nightly.20261214.6184"] = git("rev-parse", "HEAD")
    git("tag", "v0.1.17-nightly.20261214.6184")

    # 6185: patch applies cleanly, proof passes, build fails.
    git("checkout", "-q", "v0.1.17-nightly.20261213.6171")
    (repo / "VERSION.txt").write_text("0.1.17-nightly.20261214.6185\n")
    (repo / "FAIL_BUILD").write_text("1\n")
    git("add", ".")
    git("commit", "-qm", "nightly 6185")
    commits["0.1.17-nightly.20261214.6185"] = git("rev-parse", "HEAD")
    git("tag", "v0.1.17-nightly.20261214.6185")

    # 6183: conflicting upstream edit to src/delegation.ts.
    git("checkout", "-q", "v0.1.17-nightly.20261213.6171")
    (repo / "VERSION.txt").write_text("0.1.17-nightly.20261214.6183\n")
    target.write_text("export function placeDelegate() {\n  // upstream refactored\n  return 'upstream-v2';\n}\n")
    git("add", ".")
    git("commit", "-qm", "nightly 6183 conflict")
    commits["0.1.17-nightly.20261214.6183"] = git("rev-parse", "HEAD")
    git("tag", "v0.1.17-nightly.20261214.6183")

    git("checkout", "-q", "main")
    return repo, patch_path, commits


class FleetCheckout:
    """A real Fleet Git checkout with the files a release reads. Point REPO_ROOT and PATCHES at it."""

    def __init__(self, root: pathlib.Path, commits: dict[str, str], patch_path: pathlib.Path) -> None:
        self.root, self.commits = root / "fleet", commits
        self.patch = self.root / "integrations/t3/fleet.patch"
        self.pin = self.patch.with_name("release.json")
        self.patch.parent.mkdir(parents=True)
        self.patch.write_bytes(patch_path.read_bytes())
        self.git("init", "-q", "-b", "main")
        self.settings = dict(REPO_ROOT=self.root, PATCHES=(self.patch.name,))

    def git(self, *args: str) -> str:
        identity = ("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid")
        return subprocess.check_output(["git", *identity, *args], cwd=self.root, text=True).strip()

    def commit(self) -> str:
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", "change")
        return self.git("rev-parse", "HEAD")

    def release(self, version: str, commit: str | None = None, revision: int = 0) -> str:
        """Commit a release.json for one upstream nightly and the patch as it is now."""
        patches = {self.patch.name: hashlib.sha256(self.patch.read_bytes()).hexdigest()}
        self.pin.write_text(json.dumps(dict(upstream=version, commit=commit or self.commits[version],
                                            revision=revision, patches=patches)))
        return self.commit()
