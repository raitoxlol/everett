#!/usr/bin/env python3
"""Render MCPB bundles and the MCP Registry server.json from qualified release archives.

Usage: render-mcpb.py VERSION DIST

Reads the five native archives in DIST, writes one ``everett-<target>.mcpb`` per
archive next to them, and writes ``DIST/server.json`` that points at those bundles
on the ``vVERSION`` GitHub release. Publishing that file to the registry is a
separate, authenticated step (see RELEASING.md).
"""

import hashlib
import io
import json
import re
import sys
import tarfile
import zipfile
from pathlib import Path

REPOSITORY = "https://github.com/raitoxlol/everett"
SERVER_NAME = "io.github.raitoxlol/everett"
DESCRIPTION = "MCP coordination for Claude Code, Codex and other coding agents."
REGISTRY_DESCRIPTION = (
    "MCP coordination for Claude Code, Codex and other coding agents: sessions, routing, messages."
)
LONG_DESCRIPTION = (
    "Everett lists local coding-agent sessions, routes requests to them, carries agent-to-agent "
    "messages and replies, and shares skills and memory. Local MCP tools need no account; "
    "`everett login` is only for the Cloudflare relay."
)
# Canonical product page; https://raitox.tech/everett answers with a 308 redirect to it.
WEBSITE = "https://www.raitox.tech/everett"
SCHEMA = "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json"

# target -> (archive suffix, executable name, MCPB platform)
TARGETS = {
    "aarch64-apple-darwin": ("tar.gz", "everett", "darwin"),
    "x86_64-apple-darwin": ("tar.gz", "everett", "darwin"),
    "aarch64-unknown-linux-musl": ("tar.gz", "everett", "linux"),
    "x86_64-unknown-linux-musl": ("tar.gz", "everett", "linux"),
    "x86_64-pc-windows-msvc": ("zip", "everett.exe", "win32"),
}

# Fixed timestamp so equal inputs give equal bundles.
EPOCH = (1980, 1, 1, 0, 0, 0)


class RenderError(RuntimeError):
    pass


def read_member(archive, member):
    if archive.name.endswith(".zip"):
        with zipfile.ZipFile(archive) as zipped:
            try:
                return zipped.read(member)
            except KeyError as error:
                raise RenderError(f"{archive.name} has no {member}") from error
    with tarfile.open(archive, "r:gz") as tarred:
        try:
            info = tarred.getmember(member)
        except KeyError as error:
            raise RenderError(f"{archive.name} has no {member}") from error
        if not info.isfile():
            raise RenderError(f"{archive.name}: {member} is not a regular file")
        return tarred.extractfile(info).read()


def manifest(version, executable, platform):
    return {
        "manifest_version": "0.3",
        "name": "everett",
        "display_name": "Everett",
        "version": version,
        "description": DESCRIPTION,
        "long_description": LONG_DESCRIPTION,
        "author": {"name": "raitoxlol", "url": "https://github.com/raitoxlol"},
        "repository": {"type": "git", "url": REPOSITORY},
        "homepage": WEBSITE,
        "documentation": f"{REPOSITORY}#for-agents-mcp",
        "support": f"{REPOSITORY}/issues",
        "license": "MIT",
        "server": {
            "type": "binary",
            "entry_point": executable,
            "mcp_config": {"command": "${__dirname}/" + executable, "args": ["mcp"]},
        },
        "compatibility": {"platforms": [platform]},
    }


def add(zipped, name, data, mode):
    info = zipfile.ZipInfo(name, EPOCH)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = (0o100000 | mode) << 16
    zipped.writestr(info, data)


def render_bundle(dist, version, target):
    suffix, executable, platform = TARGETS[target]
    package = f"everett-{target}"
    archive = dist / f"{package}.{suffix}"
    if not archive.is_file():
        raise RenderError(f"Missing release archive {archive.name}")
    binary = read_member(archive, f"{package}/{executable}")
    license_text = read_member(archive, f"{package}/LICENSE")

    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as zipped:
        data = json.dumps(manifest(version, executable, platform), indent=2) + "\n"
        add(zipped, "manifest.json", data.encode(), 0o644)
        add(zipped, executable, binary, 0o755)
        add(zipped, "LICENSE", license_text, 0o644)
    bundle = dist / f"{package}.mcpb"
    bundle.write_bytes(buffer.getvalue())
    return bundle, hashlib.sha256(buffer.getvalue()).hexdigest()


def render(version, dist):
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise RenderError(f"Version must be X.Y.Z, got {version!r}")
    dist = Path(dist)
    packages = []
    for target in TARGETS:
        bundle, digest = render_bundle(dist, version, target)
        packages.append({
            "registryType": "mcpb",
            "identifier": f"{REPOSITORY}/releases/download/v{version}/{bundle.name}",
            "fileSha256": digest,
            "transport": {"type": "stdio"},
        })
    server = {
        "$schema": SCHEMA,
        "name": SERVER_NAME,
        "title": "Everett",
        "description": REGISTRY_DESCRIPTION,
        "repository": {"url": REPOSITORY, "source": "github"},
        "websiteUrl": WEBSITE,
        "version": version,
        "packages": packages,
    }
    (dist / "server.json").write_text(json.dumps(server, indent=2) + "\n", encoding="utf-8")
    return server


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: render-mcpb.py VERSION DIST")
    try:
        render(sys.argv[1], sys.argv[2])
    except (RenderError, OSError, tarfile.TarError, zipfile.BadZipFile) as error:
        sys.exit(str(error))
