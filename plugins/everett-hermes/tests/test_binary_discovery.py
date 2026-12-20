import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch


PLUGIN_ROOT = Path(__file__).resolve().parents[1]


def _load_everett_module():
    name = "everett_hermes_find_binary_under_test"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(
            name, PLUGIN_ROOT / "__init__.py", submodule_search_locations=[str(PLUGIN_ROOT)]
        )
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[f"{name}._everett"]


EVERETT = _load_everett_module()


class BinaryDiscoveryTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.empty_path = self.home / "empty-bin"
        self.empty_path.mkdir()
        env = patch.dict(os.environ, {"HOME": str(self.home), "PATH": str(self.empty_path)})
        env.start()
        self.addCleanup(env.stop)
        # Never fall through to the host's real /usr/local/bin or /opt/homebrew/bin.
        self.locations = (
            str(self.home / ".local" / "bin" / "everett"),
            str(self.home / ".cargo" / "bin" / "everett"),
        )
        locations = patch.object(EVERETT, "WELL_KNOWN_BINARY_PATHS", self.locations)
        locations.start()
        self.addCleanup(locations.stop)
        message = patch.object(EVERETT, "MISSING_BINARY_MESSAGE", EVERETT.missing_binary_message())
        message.start()
        self.addCleanup(message.stop)

    def _fake_binary(self, path: Path, version: str = "2.5.0", executable: bool = True) -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!/bin/sh\necho 'everett {version}'\n", encoding="utf-8")
        path.chmod(0o755 if executable else 0o644)
        return path

    def test_configured_binary_wins_over_path_and_well_known(self):
        configured = self._fake_binary(self.home / "custom" / "everett")
        self._fake_binary(self.home / ".local" / "bin" / "everett")
        self.assertEqual(EVERETT.find_binary(str(configured)), str(configured.resolve()))

    def test_invalid_configured_path_does_not_fall_back(self):
        self._fake_binary(self.home / ".local" / "bin" / "everett")
        self.assertIsNone(EVERETT.find_binary(str(self.home / "missing" / "everett")))

    def test_falls_back_to_cargo_bin_with_minimal_path(self):
        cargo = self._fake_binary(self.home / ".cargo" / "bin" / "everett")
        self.assertEqual(EVERETT.find_binary(""), str(cargo.resolve()))

    def test_well_known_order_prefers_local_bin(self):
        local = self._fake_binary(self.home / ".local" / "bin" / "everett")
        self._fake_binary(self.home / ".cargo" / "bin" / "everett")
        self.assertEqual(EVERETT.find_binary(""), str(local.resolve()))

    def test_non_executable_binary_is_ignored(self):
        self._fake_binary(self.home / ".local" / "bin" / "everett", executable=False)
        self.assertIsNone(EVERETT.find_binary(""))

    def test_non_executable_is_skipped_for_later_location(self):
        self._fake_binary(self.home / ".local" / "bin" / "everett", executable=False)
        cargo = self._fake_binary(self.home / ".cargo" / "bin" / "everett")
        self.assertEqual(EVERETT.find_binary(""), str(cargo.resolve()))

    def test_directory_named_everett_is_ignored(self):
        (self.home / ".local" / "bin" / "everett").mkdir(parents=True)
        self.assertIsNone(EVERETT.find_binary(""))

    def test_old_version_returns_clear_message(self):
        binary = self._fake_binary(self.home / ".local" / "bin" / "everett", version="2.3.9")
        message = EVERETT.binary_version_error(str(binary))
        self.assertIsNotNone(message)
        assert message is not None
        self.assertIn(str(binary), message)
        self.assertIn("2.3.9", message)
        self.assertIn(EVERETT.MIN_EVERETT, message)
        self.assertIn(EVERETT.INSTALL_COMMAND, message)
        self.assertIn("everett account login", message)

    def test_minimum_version_is_accepted(self):
        binary = self._fake_binary(self.home / ".local" / "bin" / "everett", version=EVERETT.MIN_EVERETT)
        self.assertIsNone(EVERETT.binary_version_error(str(binary)))

    def test_numeric_comparison_not_lexicographic(self):
        binary = self._fake_binary(self.home / ".local" / "bin" / "everett", version="2.10.0")
        self.assertIsNone(EVERETT.binary_version_error(str(binary)))

    def test_unreadable_version_does_not_block(self):
        binary = self._fake_binary(self.home / ".local" / "bin" / "everett", version="unknown")
        self.assertIsNone(EVERETT.binary_version_error(str(binary)))

    def test_version_is_cached_per_path(self):
        counter = self.home / "version-calls"
        binary = self.home / ".local" / "bin" / "everett"
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_text(
            f"#!/bin/sh\nprintf x >> '{counter}'\necho 'everett 2.4.1'\n", encoding="utf-8"
        )
        binary.chmod(0o755)
        self.assertEqual(EVERETT.binary_version(str(binary)), "2.4.1")
        self.assertEqual(EVERETT.binary_version(str(binary)), "2.4.1")
        self.assertEqual(counter.read_text(encoding="utf-8"), "x")

    def test_in_place_upgrade_is_read_again_without_restart(self):
        binary = self._fake_binary(self.home / ".local" / "bin" / "everett", version="2.4.1")
        self.assertIsNotNone(EVERETT.binary_version_error(str(binary)))
        binary.write_text("#!/bin/sh\necho 'everett 2.5.0 (upgraded)'\n", encoding="utf-8")
        binary.chmod(0o755)
        stat = binary.stat()
        os.utime(binary, ns=(stat.st_atime_ns, stat.st_mtime_ns + 1_000_000_000))
        self.assertEqual(EVERETT.binary_version(str(binary)), "2.5.0")
        self.assertIsNone(EVERETT.binary_version_error(str(binary)))

    def test_missing_message_lists_checked_locations_and_fix(self):
        message = EVERETT.missing_binary_message()
        self.assertIn("PATH", message)
        for location in self.locations:
            self.assertIn(location, message)
        self.assertIn(EVERETT.INSTALL_COMMAND, message)
        self.assertIn("everett account login", message)

    def test_configured_missing_message_names_the_setting(self):
        message = EVERETT.missing_binary_message("/nope/everett")
        self.assertIn("/nope/everett", message)
        self.assertIn("fix or clear", message)

    def test_pool_call_reports_missing_binary(self):
        pool = EVERETT.McpPool(lambda: None, max_clients=1)
        try:
            result = json.loads(pool.call_tool("everett_ls", {}, session_id="test-session"))
        finally:
            pool.close_all()
        self.assertTrue(result.get("isError"))
        self.assertIn("Everett executable was not found", result["error"])
        for location in self.locations:
            self.assertIn(location, result["error"])

    def test_pool_call_reports_unreachable_runtime_plainly(self):
        binary = self.home / "broken" / "everett"
        binary.parent.mkdir()
        binary.write_text("#!/bin/sh\nexit 2\n", encoding="utf-8")
        binary.chmod(0o755)
        pool = EVERETT.McpPool(lambda: str(binary), max_clients=1)
        try:
            result = json.loads(pool.call_tool("everett_ls", {}, session_id="test-session"))
        finally:
            pool.close_all()
        self.assertTrue(result.get("isError"))
        self.assertIn("Everett unavailable", result["error"])
        self.assertIn("everett account login", result["error"])
        self.assertIn("restart Hermes", result["error"])

    def test_pool_call_preserves_json_rpc_tool_errors_verbatim(self):
        binary = self.home / "jsonrpc-error" / "everett"
        binary.parent.mkdir()
        message = "Invalid params: hours must be a number"
        binary.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "if sys.argv[1:] == ['--version']:\n"
            "    print('everett 2.6.0')\n"
            "    raise SystemExit(0)\n"
            "for raw in sys.stdin:\n"
            "    msg = json.loads(raw)\n"
            "    method = msg.get('method')\n"
            "    req_id = msg.get('id')\n"
            "    if method == 'initialize':\n"
            "        print(json.dumps({'jsonrpc': '2.0', 'id': req_id, 'result': {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}}}), flush=True)\n"
            "    elif method == 'tools/call':\n"
            f"        print(json.dumps({{'jsonrpc': '2.0', 'id': req_id, 'error': {{'code': -32602, 'message': {message!r}}}}}), flush=True)\n"
            "raise SystemExit(0)\n",
            encoding="utf-8",
        )
        binary.chmod(0o755)
        pool = EVERETT.McpPool(lambda: str(binary), max_clients=1)
        try:
            result = json.loads(pool.call_tool("everett_ls", {"hours": "bad"}, session_id="test-session"))
        finally:
            pool.close_all()
        self.assertTrue(result.get("isError"))
        self.assertEqual(result["error"], message)
        self.assertNotIn("Everett unavailable", result["error"])

    def test_pool_call_reports_old_version(self):
        binary = self._fake_binary(self.home / ".local" / "bin" / "everett", version="2.3.9")
        pool = EVERETT.McpPool(lambda: str(binary), max_clients=1)
        try:
            result = json.loads(pool.call_tool("everett_ls", {}, session_id="test-session"))
        finally:
            pool.close_all()
        self.assertTrue(result.get("isError"))
        self.assertIn(str(binary), result["error"])
        self.assertIn("2.3.9", result["error"])
        self.assertIn(EVERETT.MIN_EVERETT, result["error"])


if __name__ == "__main__":
    unittest.main()
