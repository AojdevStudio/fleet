"""Offer the stock Apple silicon desktop only a nightly that both Fleet builders published."""

from __future__ import annotations

import json
from pathlib import Path
import re
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from update_core import PLATFORMS, NightlyVersion, UpdateError, archive_file_name, parse_nightly_version

RELEASES = "https://github.com/pingdotgg/t3code/releases/download"
MAC = PLATFORMS["darwin-arm64"]
LINUX = PLATFORMS["linux-x64"]


def read_url(url: str) -> bytes:
    with urlopen(url, timeout=8) as response:
        return response.read(65536)


def identity(info: dict, version: str, platform: str) -> tuple[str, dict]:
    if (info["platform"] != platform or info["version"] != version
            or not re.fullmatch("[0-9a-f]{40}", info["commit"])
            or not info["patches"] or not isinstance(info["patches"], dict)
            or not all(re.fullmatch("[0-9a-f]{64}", digest) for digest in
                       [*info["patches"].values(), info["archiveSha256"], info["executableSha256"]])):
        raise UpdateError("desktop", "Invalid Fleet build identity.")
    return info["commit"], info["patches"]


def shared(channel: Path, peer: str, release: NightlyVersion) -> bool:
    """True when both builders serve this release from the same source and patches.

    A release that one builder lacks or built differently is not shared. A peer
    that cannot answer raises, because its state is unknown.
    """
    # Resolve only through current, including its retained versions. A withdrawn
    # folder still exists on disk but is no longer a valid update target.
    local = channel / "current" / release.tag
    remote = f"{peer}/{release.tag}/"
    version = release.version
    try:
        mac = json.loads((local / "manifest.json").read_bytes())
        linux = json.loads(read_url(remote + "manifest.json"))
        if identity(mac, version, MAC.key) != identity(linux, version, LINUX.key):
            return False
        mac_name, linux_name = archive_file_name(version, MAC), archive_file_name(version, LINUX)
        with urlopen(Request(remote + linux_name, method="HEAD"), timeout=8) as response:
            linux_size = int(response.headers["Content-Length"])
        return ((local / mac_name).stat().st_size > 0 and linux_size > 0
                and (local / "SHA256SUMS").read_bytes() == f"{mac['archiveSha256']}  {mac_name}\n".encode()
                and read_url(remote + "SHA256SUMS") == f"{linux['archiveSha256']}  {linux_name}\n".encode())
    except HTTPError as error:
        error.close()
        if error.code != 404:
            raise
        return False
    except (FileNotFoundError, UpdateError, KeyError, ValueError, TypeError):
        return False


def newest_shared(channel: Path, peer: str) -> str:
    # One builder can skip a nightly that the other built, so walk down to the
    # newest release that both hold.
    retained = sorted(filter(None, (parse_nightly_version(entry.name) for entry in (channel / "current").glob("v*"))),
                      key=lambda release: release.sort_key, reverse=True)
    for release in retained:
        if shared(channel, peer, release):
            return release.version
    raise UpdateError("desktop", "No nightly is published on both builders.")


def desktop_response(channel: Path, path: str) -> tuple[int, str, bytes]:
    peer = (channel / ".desktop-peer").read_text().strip().rstrip("/")
    parsed = urlsplit(peer)
    if parsed.scheme != "https" or not parsed.hostname or parsed.query or parsed.fragment:
        raise UpdateError("desktop", "Expected an HTTPS Linux mirror.")
    # A machine policy also governs the stock CLI. Keep it on stock archives,
    # with the same version gate as the desktop.
    if path != "/desktop/nightly-mac.yml":
        match = re.fullmatch(r"/desktop/v([^/]+)/([^/]+)", path)
        release = match and parse_nightly_version(match[1])
        # T3 reports an unpublished version only on 404. It retries other errors.
        if (not release or release.version != match[1]
                or match[2] not in ("SHA256SUMS", archive_file_name(release.version, MAC))
                or not shared(channel, peer, release)):
            return 404, "", b""
        return 302, f"{RELEASES}/{release.tag}/{match[2]}", b""

    version = newest_shared(channel, peer)
    base = f"{RELEASES}/v{version}"
    metadata = read_url(base + "/nightly-mac.yml").decode()
    # Emit a new document from the exact official ZIP record. Never forward
    # a different advertised version, URL, or arbitrary upstream YAML.
    name = f"T3-Code-{version}-arm64.zip"
    record = re.search(rf"^  - url: {re.escape(name)}\n    sha512: ([A-Za-z0-9+/]{{86}}==)\n"
                       r"    size: ([1-9][0-9]*)$", metadata, re.MULTILINE)
    if not record or metadata.splitlines()[0] not in (f"version: '{version}'", f"version: {version}"):
        raise UpdateError("desktop", "Unexpected desktop release metadata.")
    checksum, size = record.groups()
    body = (f"version: '{version}'\nfiles:\n  - url: {base}/{name}\n"
            f"    sha512: {checksum}\n    size: {size}\n")
    return 200, "", body.encode()
