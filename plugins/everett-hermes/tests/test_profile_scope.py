"""The plugin tells the Everett child which Hermes profile is calling it."""

import importlib.util
import os
from pathlib import Path
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]


def _everett_module():
    name = "everett_hermes_plugin_under_test"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(
            name, ROOT / "__init__.py", submodule_search_locations=[str(ROOT)]
        )
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[f"{name}._everett"]


class ProfileNameTest(unittest.TestCase):
    def test_named_profile_uses_its_directory_name(self):
        _everett = _everett_module()
        self.assertEqual(
            _everett._profile_name_from_home(Path("/home/u/.hermes/profiles/max")), "max"
        )

    def test_root_home_is_the_default_profile(self):
        _everett = _everett_module()
        self.assertEqual(_everett._profile_name_from_home(Path("/home/u/.hermes")), "default")
        self.assertEqual(_everett._profile_name_from_home(Path("/srv/hermes-root")), "default")

    def test_unknown_home_names_nothing(self):
        _everett = _everett_module()
        self.assertEqual(_everett._profile_name_from_home(None), "")


class ProfileEnvTest(unittest.TestCase):
    def test_profile_env_names_the_calling_profile(self):
        _everett = _everett_module()
        with mock.patch.object(
            _everett, "_active_hermes_home", return_value=Path("/home/u/.hermes/profiles/max")
        ):
            self.assertEqual(
                _everett.hermes_profile_env(), {"EVERETT_HERMES_PROFILE": "max"}
            )

    def test_profile_env_is_empty_without_a_home(self):
        _everett = _everett_module()
        with mock.patch.object(_everett, "_active_hermes_home", return_value=None):
            self.assertEqual(_everett.hermes_profile_env(), {})

    def test_active_home_falls_back_to_hermes_home_when_hermes_cannot_answer(self):
        _everett = _everett_module()
        with mock.patch.dict(sys.modules, {"hermes_constants": None}):
            with mock.patch.dict(
                os.environ, {"HERMES_HOME": "/tmp/hermes/profiles/ada"}, clear=False
            ):
                self.assertEqual(
                    _everett._active_hermes_home(), Path("/tmp/hermes/profiles/ada")
                )
            with mock.patch.dict(os.environ, {"HERMES_HOME": ""}, clear=False):
                self.assertIsNone(_everett._active_hermes_home())

    def test_child_env_carries_the_profile_and_still_drops_foreign_identity(self):
        _everett = _everett_module()
        poisoned = {
            "HERMES_SESSION_ID": "other",
            "CLAUDE_CODE_SESSION_ID": "other",
            "HERMES_HOME": "/home/u/.hermes/profiles/max",
        }
        with mock.patch.dict(os.environ, poisoned, clear=False):
            with mock.patch.object(
                _everett, "_active_hermes_home", return_value=Path("/home/u/.hermes/profiles/max")
            ):
                env = _everett.build_child_env()
        self.assertEqual(env["EVERETT_HARNESS_NAME"], "hermes")
        self.assertEqual(env["EVERETT_HERMES_PROFILE"], "max")
        self.assertNotIn("HERMES_SESSION_ID", env)
        self.assertNotIn("CLAUDE_CODE_SESSION_ID", env)


    def test_child_uses_context_home_when_standalone_names_collide(self):
        _everett = _everett_module()
        with mock.patch.dict(os.environ, {"HERMES_HOME": "/tmp/fixture-a"}):
            with mock.patch.object(_everett, "_active_hermes_home", return_value=Path("/tmp/fixture-b")):
                env = _everett.build_child_env("shared-session")
        self.assertEqual(env["HERMES_HOME"], "/tmp/fixture-b")
        self.assertEqual(env["EVERETT_HERMES_PROFILE"], "default")


if __name__ == "__main__":
    unittest.main()
