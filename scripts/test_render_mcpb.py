"""Render MCPB bundles and server.json from synthetic release archives."""

import hashlib
import importlib.util
import io
import json
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "render_mcpb", Path(__file__).with_name("render-mcpb.py"),
)
RENDER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RENDER)


def write_archives(dist):
    for target, (suffix, executable, _) in RENDER.TARGETS.items():
        package = f"everett-{target}"
        files = {
            f"{package}/{executable}": f"binary for {target}".encode(),
            f"{package}/LICENSE": b"MIT License\n",
            f"{package}/README.md": b"# Everett\n",
        }
        archive = dist / f"{package}.{suffix}"
        if suffix == "zip":
            with zipfile.ZipFile(archive, "w") as zipped:
                for name, data in files.items():
                    zipped.writestr(name, data)
        else:
            with tarfile.open(archive, "w:gz") as tarred:
                for name, data in files.items():
                    info = tarfile.TarInfo(name)
                    info.size = len(data)
                    info.mode = 0o755
                    tarred.addfile(info, io.BytesIO(data))


class RenderMcpbTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dist = Path(self.tmp.name)
        write_archives(self.dist)

    def tearDown(self):
        self.tmp.cleanup()

    def test_server_json_points_at_each_bundle_with_its_hash(self):
        RENDER.render("2.7.0", self.dist)
        server = json.loads((self.dist / "server.json").read_text())
        self.assertEqual(server["name"], "io.github.raitoxlol/everett")
        self.assertEqual(server["version"], "2.7.0")
        self.assertLessEqual(len(server["description"]), 100)
        self.assertEqual(len(server["packages"]), len(RENDER.TARGETS))
        for package in server["packages"]:
            name = package["identifier"].rsplit("/", 1)[1]
            self.assertTrue(package["identifier"].startswith(
                "https://github.com/raitoxlol/everett/releases/download/v2.7.0/"))
            self.assertTrue(name.endswith(".mcpb"))
            digest = hashlib.sha256((self.dist / name).read_bytes()).hexdigest()
            self.assertEqual(package["fileSha256"], digest)
            self.assertEqual(package["registryType"], "mcpb")

    def test_links_point_at_canonical_pages(self):
        RENDER.render("2.7.0", self.dist)
        server = json.loads((self.dist / "server.json").read_text())
        self.assertEqual(server["websiteUrl"], "https://www.raitox.tech/everett")
        self.assertEqual(server["repository"], {"url": "https://github.com/raitoxlol/everett", "source": "github"})
        with zipfile.ZipFile(self.dist / "everett-x86_64-apple-darwin.mcpb") as zipped:
            manifest = json.loads(zipped.read("manifest.json"))
        self.assertEqual(manifest["homepage"], server["websiteUrl"])
        anchor = manifest["documentation"].split("#", 1)[1]
        readme = (Path(__file__).resolve().parent.parent / "README.md").read_text(encoding="utf-8")
        self.assertIn(f'<a id="{anchor}"></a>', readme)

    def test_bundle_launches_the_packaged_binary_with_mcp(self):
        RENDER.render("2.7.0", self.dist)
        with zipfile.ZipFile(self.dist / "everett-x86_64-pc-windows-msvc.mcpb") as zipped:
            manifest = json.loads(zipped.read("manifest.json"))
            self.assertEqual(zipped.read("everett.exe"), b"binary for x86_64-pc-windows-msvc")
            self.assertEqual(zipped.read("LICENSE"), b"MIT License\n")
        self.assertEqual(manifest["version"], "2.7.0")
        self.assertEqual(manifest["server"]["entry_point"], "everett.exe")
        self.assertEqual(manifest["server"]["mcp_config"],
                         {"command": "${__dirname}/everett.exe", "args": ["mcp"]})
        self.assertEqual(manifest["compatibility"], {"platforms": ["win32"]})

        with zipfile.ZipFile(self.dist / "everett-aarch64-unknown-linux-musl.mcpb") as zipped:
            mode = zipped.getinfo("everett").external_attr >> 16
        self.assertEqual(mode & 0o777, 0o755)

    def test_equal_inputs_give_equal_bundles(self):
        first = RENDER.render("2.7.0", self.dist)
        second = RENDER.render("2.7.0", self.dist)
        self.assertEqual(first, second)

    def test_missing_archive_is_refused(self):
        (self.dist / "everett-x86_64-apple-darwin.tar.gz").unlink()
        with self.assertRaisesRegex(RENDER.RenderError, "everett-x86_64-apple-darwin.tar.gz"):
            RENDER.render("2.7.0", self.dist)

    def test_version_must_be_plain_semver(self):
        with self.assertRaises(RENDER.RenderError):
            RENDER.render("v2.7.0", self.dist)


if __name__ == "__main__":
    unittest.main()
