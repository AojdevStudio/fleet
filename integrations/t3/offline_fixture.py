"""A local tagged Git repository for update tests."""
import os, pathlib, subprocess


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
