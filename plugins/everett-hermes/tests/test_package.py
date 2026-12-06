import json
from pathlib import Path
import re
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT.parent) not in sys.path:
    sys.path.insert(0, str(ROOT.parent))


def _yaml_list(text: str, key: str) -> list[str]:
    lines = text.splitlines()
    items: list[str] = []
    collecting = False
    for line in lines:
        if re.match(rf"^{re.escape(key)}:\s*$", line):
            collecting = True
            continue
        if collecting:
            if re.match(r"^\s+-\s+", line):
                items.append(re.sub(r"^\s+-\s+", "", line).strip())
            elif line.strip() and not line.startswith(" "):
                break
    return items


def _everett_module():
    import importlib.util

    name = "everett_hermes_plugin_under_test"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(
            name, ROOT / "__init__.py", submodule_search_locations=[str(ROOT)]
        )
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[f"{name}._everett"]


class PackageTests(unittest.TestCase):
    def test_native_manifest_declares_tools_hooks_and_schema(self):
        text = (ROOT / "plugin.yaml").read_text(encoding="utf-8")
        self.assertIn("manifest_version: 2", text)
        self.assertIn("name: everett-hermes", text)
        self.assertIn("version: 0.3.0", text)
        self.assertIn("kind: standalone", text)
        self.assertIn("config_schema:", text)

        declared_tools = _yaml_list(text, "provides_tools")
        declared_hooks = _yaml_list(text, "provides_hooks")
        self.assertEqual(
            declared_hooks,
            [
                "pre_tool_call",
                "pre_tool_authorize",
                "on_session_start",
                "on_session_end",
                "on_session_finalize",
                "on_session_reset",
                "on_session_delete",
                "pre_llm_call",
                "transform_tool_result",
                "pre_verify",
            ],
        )
        self.assertIn("everett_whoami", declared_tools)
        self.assertIn("everett_ls", declared_tools)
        self.assertIn("everett_send", declared_tools)
        self.assertIn("everett_inbox", declared_tools)
        self.assertIn("everett_card", declared_tools)
        self.assertIn("everett_core", declared_tools)
        self.assertEqual(len(declared_tools), len(set(declared_tools)))

        for module in ("__init__.py", "_everett.py", "_inbox.py", "_wake.py", "_commands.py", "everett_tools.json"):
            self.assertTrue((ROOT / module).is_file(), f"missing {module}")

    def test_fallback_catalog_matches_declared_tools(self):
        _everett = _everett_module()

        text = (ROOT / "plugin.yaml").read_text(encoding="utf-8")
        declared = _yaml_list(text, "provides_tools")
        self.assertIn("everett_directory", declared)
        self.assertEqual(sorted(declared), sorted(t["name"] for t in _everett.FALLBACK_TOOLS))
        self.assertEqual(set(declared), set(_everett.DECLARED_TOOLS))
        snapshot = json.loads((ROOT / "everett_tools.json").read_text(encoding="utf-8"))
        self.assertEqual(list(_everett.FALLBACK_TOOLS), snapshot)

    def test_discovery_drops_tools_the_manifest_does_not_declare(self):
        from unittest import mock

        _everett = _everett_module()

        live = [
            {"name": "everett_directory", "inputSchema": {"type": "object"}},
            {"name": "everett_send", "inputSchema": {"type": "object"}},
            {"name": "everett_future_tool", "inputSchema": {"type": "object"}},
        ]

        class FakeClient:
            def __init__(self, _binary):
                pass

            def initialize(self, timeout):
                return None

            def list_tools(self, timeout):
                return live

            def close(self):
                return None

        with mock.patch.object(_everett, "EverettMcpClient", FakeClient):
            names = [t["name"] for t in _everett.discover_tools("/fake/everett")]
        self.assertEqual(names, ["everett_directory", "everett_send"])

    def test_portable_fallback_manifest_matches_version_and_omits_identity_override(self):
        plugin = json.loads((ROOT / "plugin.json").read_text(encoding="utf-8"))
        self.assertEqual(plugin["name"], "everett-hermes")
        self.assertEqual(plugin["version"], "0.3.0")

        mcp = json.loads((ROOT / "mcp.json").read_text(encoding="utf-8"))
        server = mcp["mcpServers"]["everett_hermes"]
        self.assertEqual(server["type"], "stdio")
        self.assertEqual(server["command"], "everett")
        self.assertEqual(server["args"], ["mcp", "--harness", "hermes"])
        self.assertNotIn("env", server)

    def test_bundled_skill_has_frontmatter_without_env_dump_workaround(self):
        skill = (ROOT / "skills" / "everett-hermes" / "SKILL.md").read_text(encoding="utf-8")
        self.assertTrue(skill.startswith("---\n"))
        self.assertIn("name: everett-hermes", skill)
        self.assertNotIn("printenv", skill)


if __name__ == "__main__":
    unittest.main()
