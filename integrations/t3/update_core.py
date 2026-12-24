"""Select official nightly releases and inspect native T3 server archives."""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import pathlib
import platform as py_platform
import re
import sys
import tarfile
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
DEFAULT_RELEASES_URL = "https://api.github.com/repos/pingdotgg/t3code/releases?per_page=100"
DEFAULT_REPO_URL = "https://github.com/pingdotgg/t3code.git"
T3_DIR = "integrations/t3"

NIGHTLY_RE = re.compile(
    r"^v?(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)"
    r"-nightly\.(?P<date>\d{8})\.(?P<build>0|[1-9]\d*)$"
)


class UpdateError(RuntimeError):
    """Expected operational or validation error surfaced cleanly to callers."""

    def __init__(self, step: str, message: str) -> None:
        super().__init__(message)
        self.step = step
        self.message = message


@dataclass(frozen=True)
class PlatformSpec:
    key: str
    build_platform: str
    arch: str
    feed_file: str


PLATFORMS: dict[str, PlatformSpec] = {
    "darwin-arm64": PlatformSpec("darwin-arm64", "mac", "arm64", "nightly-mac.yml"),
    "linux-x64": PlatformSpec("linux-x64", "linux", "x64", "nightly-linux.yml"),
    "linux-arm64": PlatformSpec("linux-arm64", "linux", "arm64", "nightly-linux-arm64.yml"),
}


@dataclass(frozen=True)
class NightlyVersion:
    version: str
    tag: str
    sort_key: tuple[int, int, int, int, int]


def parse_nightly_version(raw: str) -> NightlyVersion | None:
    match = NIGHTLY_RE.fullmatch(raw)
    if match is None:
        return None
    version = (
        f"{match.group('major')}.{match.group('minor')}.{match.group('patch')}"
        f"-nightly.{match.group('date')}.{match.group('build')}"
    )
    sort_key = (
        int(match.group("major")),
        int(match.group("minor")),
        int(match.group("patch")),
        int(match.group("date")),
        int(match.group("build")),
    )
    return NightlyVersion(version=version, tag=f"v{version}", sort_key=sort_key)


def fleet_version(upstream: str, revision: int) -> str:
    """The version of a Fleet revision of an upstream nightly.

    T3 reads only `nightly.<date>.<number>` as a nightly and installs only a higher
    version, so the revision goes in the last digits of the number. Revision 0 keeps the
    upstream version, which the desktop's Update server button requests.
    """
    parsed = parse_nightly_version(upstream)
    if not parsed or parsed.version != upstream or type(revision) is not int or not 0 <= revision <= 999:
        raise UpdateError("release", f"Expected a nightly and a revision from 0 to 999, got {upstream}, {revision}.")
    if revision == 0:
        return upstream
    prefix, build = upstream.rsplit(".", 1)
    return f"{prefix}.{int(build) * 1000 + revision}"


def parse_release(text: bytes) -> dict[str, Any]:
    """Read the upstream nightly, the Fleet revision and the patches that both builders publish."""
    pin = json.loads(text)
    upstream, commit, revision, patches = pin["upstream"], pin["commit"], pin["revision"], pin["patches"]
    if not isinstance(upstream, str):
        raise UpdateError("release", "release.json does not name an upstream nightly.")
    version = fleet_version(upstream, revision)
    if not isinstance(commit, str) or not re.fullmatch("[0-9a-f]{40}", commit) or not isinstance(patches, dict):
        raise UpdateError("release", f"{version} needs a full upstream commit and the patch digests in release.json.")
    return {"version": version, "upstream": upstream, "commit": commit, "revision": revision, "patches": patches}


def detect_host_platform_key() -> str:
    sys_name = sys.platform
    machine = py_platform.machine().lower()
    arch = "arm64" if machine in ("arm64", "aarch64") else "x64" if machine in ("x86_64", "amd64") else machine
    key = f"{sys_name}-{arch}"
    if key not in PLATFORMS:
        raise UpdateError("platform", f"Unsupported platform '{key}'. Supported: {', '.join(sorted(PLATFORMS))}.")
    return key


def get_platform_spec(platform_key: str | None) -> PlatformSpec:
    key = platform_key or detect_host_platform_key()
    spec = PLATFORMS.get(key)
    if spec is None:
        raise UpdateError("platform", f"Unsupported platform '{key}'. Supported: {', '.join(sorted(PLATFORMS))}.")
    return spec


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def archive_stem(version: str, spec: PlatformSpec) -> str:
    return f"t3-{version}-{spec.key}"


def archive_file_name(version: str, spec: PlatformSpec) -> str:
    return f"{archive_stem(version, spec)}.tar.gz"


def select_newest_nightly(
    releases: list[dict[str, Any]],
) -> dict[str, Any] | None:
    """Return metadata for the newest valid official nightly release, or None."""
    best: tuple[tuple[int, int, int, int, int], dict[str, Any]] | None = None
    for entry in releases:
        if entry.get("draft") is not False:
            continue
        tag_raw = entry.get("tag_name")
        if not isinstance(tag_raw, str) or not tag_raw.startswith("v"):
            continue
        parsed = parse_nightly_version(tag_raw)
        if parsed is None:
            continue
        commit_raw = entry.get("target_commitish")
        commit = (
            commit_raw.strip().lower()
            if isinstance(commit_raw, str) and re.fullmatch(r"[0-9a-fA-F]{40}", commit_raw.strip())
            else None
        )
        candidate = {
            "version": parsed.version,
            "tag": parsed.tag,
            "commit": commit,
            "publishedAt": entry.get("published_at") if isinstance(entry.get("published_at"), str) else None,
        }
        if best is None or parsed.sort_key > best[0]:
            best = (parsed.sort_key, candidate)
    return None if best is None else best[1]


def inspect_archive_executable(archive_path: pathlib.Path, version: str, spec: PlatformSpec) -> str:
    """Validate archive structure and return SHA-256 of the packaged t3 executable."""
    stem = archive_stem(version, spec)
    expected_member = f"{stem}/t3"
    try:
        with tarfile.open(archive_path, "r:gz") as tf:
            found: bytes | None = None
            for member in tf.getmembers():
                if member.name.startswith("/") or ".." in pathlib.PurePosixPath(member.name).parts:
                    raise UpdateError("archive", f"Unsafe archive path: {member.name}")
                if member.name == expected_member and member.isfile():
                    extracted = tf.extractfile(member)
                    if extracted is not None:
                        found = extracted.read()
            if found is None or len(found) == 0:
                raise UpdateError("archive", f"Archive {archive_path.name} is missing {expected_member}.")
            return sha256_bytes(found)
    except (tarfile.TarError, OSError) as exc:
        raise UpdateError("archive", f"Could not inspect tar archive {archive_path}: {exc}") from exc
