import importlib.util
import json
import os
from pathlib import Path
import sys
from types import ModuleType
import unittest
from unittest.mock import patch


PLUGIN_ROOT = Path(__file__).resolve().parents[1]


def _load_plugin_package():
    name = "everett_hermes_plugin_under_test"
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(
        name,
        PLUGIN_ROOT / "__init__.py",
        submodule_search_locations=[str(PLUGIN_ROOT)],
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


PLUGIN = _load_plugin_package()
APPROVAL_MOD = sys.modules["everett_hermes_plugin_under_test._approval"]


class FakeContext:
    def __init__(self, settings: dict | None = None, *, cwd: str = ""):
        self.settings = dict(settings or {})
        self.cwd = cwd
        self.tools: dict[str, dict] = {}
        self.hooks: dict[str, list] = {}
        self.commands: dict[str, dict] = {}
        self.prompt_sections: dict[str, dict] = {}
        self.skills: dict[str, dict] = {}
        self.unload_callbacks: list = []

    def get_config(self, key, default=None):
        return self.settings.get(key, default)

    def session_cwd(self):
        return self.cwd

    def register_tool(self, *, name, toolset, schema, handler, description="", **_kw):
        self.tools[name] = {"toolset": toolset, "schema": schema, "handler": handler}

    def register_hook(self, hook_name, callback, **_kw):
        self.hooks.setdefault(hook_name, []).append(callback)

    def register_command(self, name, handler, description="", args_hint="", **_kw):
        self.commands[name] = {"handler": handler}

    def register_system_prompt_section(self, section_id, content, *, position="after_memory", max_chars=4000):
        self.prompt_sections[section_id] = {"content": content}

    def register_skill(self, name, path, description="", **_kw):
        self.skills[name] = {"path": Path(path)}

    def on_unload(self, callback):
        self.unload_callbacks.append(callback)

    def unload(self):
        for cb in list(self.unload_callbacks):
            cb()


def _hook(ctx):
    return ctx.hooks["pre_tool_call"][0]


class ApprovalHookTests(unittest.TestCase):
    def _registered(self, cwd: str = "/work/project", *, final_authorization: bool = False):
        ctx = FakeContext(settings={"binary": "/nonexistent/everett"}, cwd=cwd)
        bypass_guard = patch.object(PLUGIN, "approval_bypass_disabled", return_value=True)
        bypass_guard.start()
        self.addCleanup(bypass_guard.stop)
        host = ModuleType("hermes_cli.plugins")
        if final_authorization:
            host.SUPPORTS_FINAL_TOOL_AUTHORIZATION = True
        with patch.dict(sys.modules, {"hermes_cli.plugins": host}):
            PLUGIN.register(ctx)
        self.addCleanup(ctx.unload)
        return ctx

    def test_register_wires_pre_tool_call_hook(self):
        ctx = self._registered()
        self.assertIn("pre_tool_call", ctx.hooks)
        verdict = _hook(ctx)(tool_name="everett_send", args={"text": "hi", "spawn": True})
        self.assertEqual(verdict["action"], "approve")

    def test_send_spawn_requires_approval_and_names_what_runs(self):
        ctx = self._registered()
        verdict = _hook(ctx)(
            tool_name="everett_send",
            args={"text": "hello there", "spawn": True, "harness": "codex", "dir": "/tmp/run-here"},
            session_id="hermes-1",
        )
        self.assertEqual(verdict["action"], "approve")
        self.assertEqual(verdict["rule_key"], "everett_send:spawn")
        message = verdict["message"]
        self.assertIn("codex", message)
        self.assertIn("/tmp/run-here", message)
        self.assertIn("hello there", message)

    def test_send_spawn_without_dir_names_session_cwd(self):
        ctx = self._registered(cwd="/sessions/here")
        verdict = _hook(ctx)(tool_name="everett_send", args={"text": "x", "spawn": True})
        self.assertIn("/sessions/here", verdict["message"])

    def test_send_resume_requires_approval(self):
        ctx = self._registered()
        verdict = _hook(ctx)(
            tool_name="everett_send",
            args={"text": "continue the task", "mode": "resume", "to": "hermes-2"},
        )
        self.assertEqual(verdict["action"], "approve")
        self.assertEqual(verdict["rule_key"], "everett_send:resume")
        self.assertIn("hermes-2", verdict["message"])
        self.assertIn("continue the task", verdict["message"])

    def test_plain_send_to_existing_inbox_needs_no_approval(self):
        ctx = self._registered()
        hook = _hook(ctx)
        self.assertIsNone(hook(tool_name="everett_ask", args={"text": "Risks?", "targets": ["a", "b"]}))
        self.assertIsNone(hook(tool_name="everett_answers", args={"list": True}))
        for args in (
            {"text": "hi", "to": "hermes-2", "mode": "inbox"},
            {"text": "hi", "to": "hermes-2", "mode": " INBOX "},
            {"text": "hi", "reply_to": "m123", "mode": "inbox"},
        ):
            with self.subTest(args=args):
                self.assertIsNone(hook(tool_name="everett_send", args=args))

    def test_every_non_inbox_send_needs_approval_and_missing_mode_is_ping(self):
        hook = _hook(self._registered())
        cases = (
            ({}, "everett_send:ping"),
            ({"mode": None}, "everett_send:ping"),
            ({"mode": ""}, "everett_send:ping"),
            ({"mode": "ping"}, "everett_send:ping"),
            ({"mode": "PING"}, "everett_send:ping"),
            ({"mode": "auto"}, "everett_send:auto"),
            ({"mode": "resume"}, "everett_send:resume"),
            ({"mode": "wake"}, "everett_send:other"),
            ({"mode": "inboxx"}, "everett_send:other"),
            ({"mode": 5}, "everett_send:other"),
            ({"mode": "inbox", "spawn": True}, "everett_send:spawn"),
            ({"reply_to": "m123"}, "everett_send:ping"),
            ({"reply_to": "m123", "mode": "auto"}, "everett_send:auto"),
        )
        for extra, rule_key in cases:
            with self.subTest(extra=extra):
                verdict = hook(tool_name="everett_send", args={"text": "go", "to": "hermes-2", **extra})
                self.assertEqual(verdict["action"], "approve")
                self.assertEqual(verdict["rule_key"], rule_key)
                self.assertIn("hermes-2", verdict["message"])

    def test_long_odd_mode_cannot_bloat_the_prompt_or_rule_key(self):
        verdict = _hook(self._registered())(
            tool_name="everett_send", args={"text": "go", "mode": "x" * 500},
        )
        self.assertEqual(verdict["rule_key"], "everett_send:other")
        self.assertLess(len(verdict["message"]), 400)

    def test_broadcast_default_and_odd_modes_need_approval_and_list_targets(self):
        hook = _hook(self._registered())
        targets = [f"hermes-{i}" for i in range(8)]
        for extra, rule_key in (({}, "ping"), ({"mode": "auto"}, "auto"), ({"mode": "weird"}, "other")):
            with self.subTest(extra=extra):
                verdict = hook(tool_name="everett_broadcast", args={"text": "sync", "targets": targets, **extra})
                self.assertEqual(verdict["action"], "approve")
                self.assertEqual(verdict["rule_key"], f"everett_broadcast:{rule_key}")
                self.assertIn("8 targets", verdict["message"])
                self.assertIn("hermes-0", verdict["message"])
                self.assertIn("and 3 more", verdict["message"])
        self.assertIsNone(hook(
            tool_name="everett_broadcast", args={"text": "x", "targets": targets, "mode": "inbox"},
        ))
        spawn = hook(tool_name="everett_broadcast", args={"text": "x", "targets": targets, "mode": "inbox", "spawn": True})
        self.assertEqual(spawn["rule_key"], "everett_broadcast:spawn")

    def test_retry_always_needs_approval(self):
        hook = _hook(self._registered())
        for args in ({"message_id": "m123"}, {}, {"message_id": "  "}):
            with self.subTest(args=args):
                verdict = hook(tool_name="everett_retry", args=args)
                self.assertEqual(verdict["action"], "approve")
                self.assertEqual(verdict["rule_key"], "everett_retry")
        self.assertIn("m123", hook(tool_name="everett_retry", args={"message_id": "m123"})["message"])

    def test_queue_only_relay_send_and_events_need_no_approval(self):
        hook = _hook(self._registered())
        for name in ("everett_agent_send", "everett_event", "everett_subscribe", "everett_route"):
            with self.subTest(name=name):
                self.assertIsNone(hook(tool_name=name, args={"text": "x", "agent": "a"}))

    def test_control_run_starting_actions_require_approval(self):
        ctx = self._registered()
        hook = _hook(ctx)
        cases = (
            ("start", {"action": "start", "harness": "claude", "cwd": "/tmp/new-run", "text": "build it"}, "everett_control:start"),
            ("send", {"action": "send", "session": "hermes-9", "text": "next turn"}, "everett_control:send"),
            ("wake", {"action": "wake", "thread": "t3-thread-1"}, "everett_control:wake"),
        )
        for action, args, rule_key in cases:
            with self.subTest(action=action):
                verdict = hook(tool_name="everett_control", args=args)
                self.assertEqual(verdict["action"], "approve")
                self.assertEqual(verdict["rule_key"], rule_key)
                if action == "start":
                    self.assertIn("claude", verdict["message"])
                    self.assertIn("/tmp/new-run", verdict["message"])
                    self.assertIn("build it", verdict["message"])
                elif action == "send":
                    self.assertIn("hermes-9", verdict["message"])
                    self.assertIn("next turn", verdict["message"])
                else:
                    self.assertIn("t3-thread-1", verdict["message"])
                    self.assertIn(APPROVAL_MOD.DEFAULT_WAKE_TEXT, verdict["message"])


    def test_control_start_preview_includes_requested_effort(self):
        hook = _hook(self._registered())
        verdict = hook(tool_name="everett_control", args={
            "action": "start", "harness": "codex", "model": "gpt-6.2-sol", "effort": "xhigh", "text": "build",
        })
        self.assertEqual(verdict["action"], "approve")
        self.assertIn("effort xhigh", verdict["message"])

    def test_every_control_wake_needs_run_approval(self):
        hook = _hook(self._registered())
        for args in (
            {"action": "wake", "harness": "claude", "session": "claude-1"},
            {"action": "wake", "harness": "t3", "thread": "t3-1"},
        ):
            with self.subTest(args=args):
                self.assertEqual(hook(tool_name="everett_control", args=args)["action"], "approve")

    def test_broadcast_resume_or_spawn_requires_approval(self):
        ctx = self._registered()
        hook = _hook(ctx)
        targets = ["hermes-9", "t3-thread-1"]
        resume = hook(tool_name="everett_broadcast", args={"text": "ship it", "targets": targets, "mode": "resume"})
        self.assertEqual(resume["action"], "approve")
        self.assertEqual(resume["rule_key"], "everett_broadcast:resume")
        self.assertIn("2 targets", resume["message"])
        self.assertIn("hermes-9", resume["message"])
        self.assertIn("ship it", resume["message"])
        # tool_broadcast forwards every argument to each send, so a stray spawn flag counts too.
        spawn = hook(tool_name="everett_broadcast", args={"text": "x", "targets": targets, "spawn": True})
        self.assertEqual(spawn["rule_key"], "everett_broadcast:spawn")

    def test_ping_and_auto_require_approval_for_send_and_broadcast(self):
        hook = _hook(self._registered())
        for name, target in (
            ("everett_send", {"to": "hermes-9"}),
            ("everett_broadcast", {"targets": ["hermes-9"]}),
        ):
            for override, expected in (({}, "ping"), ({"mode": "ping"}, "ping"), ({"mode": "auto"}, "auto")):
                with self.subTest(name=name, override=override):
                    verdict = hook(tool_name=name, args={"text": "check this", **target, **override})
                    self.assertEqual(verdict["action"], "approve")
                    self.assertEqual(verdict["rule_key"], f"{name}:{expected}")
                    self.assertIn("hermes-9", verdict["message"])
        self.assertIsNone(hook(
            tool_name="everett_broadcast", args={"text": "x", "targets": ["hermes-9"], "mode": "inbox"},
        ))

    def test_final_authorization_keeps_ordinary_ping_and_blocks_other_run_starts(self):
        ctx = self._registered(final_authorization=True)
        self.assertNotIn("pre_tool_call", ctx.hooks)
        self.assertIn("pre_tool_authorize", ctx.hooks)
        self._assert_standing_permission(ctx, ctx.hooks["pre_tool_authorize"][0])

    def test_standing_permission_allows_only_ordinary_pings(self):
        ctx = self._registered()
        self._assert_standing_permission(ctx, _hook(ctx))

    def _assert_standing_permission(self, ctx, hook):
        ctx.settings["allow_ping_without_prompt"] = True
        with patch.object(PLUGIN, "approval_bypass_disabled", return_value=False):
            for override in ({}, {"mode": "ping"}):
                with self.subTest(override=override):
                    self.assertIsNone(hook(
                        tool_name="everett_send", args={"text": "hi", **override},
                    ))
            gated = (
                ("everett_send", {"text": "hi", "mode": "auto"}),
                ("everett_send", {"text": "hi", "mode": "wake"}),
                ("everett_retry", {}),
                ("everett_send", {"text": "hi", "mode": "resume"}),
                ("everett_send", {"text": "hi", "spawn": True}),
                ("everett_broadcast", {"text": "hi", "targets": ["hermes-9"]}),
                ("everett_control", {"action": "wake", "session": "hermes-9"}),
                ("everett_retry", {"message_id": "m123"}),
            )
            for name, args in gated:
                with self.subTest(name=name, args=args):
                    self.assertEqual(hook(tool_name=name, args=args)["action"], "block")
        with patch.dict(os.environ, {"EVERETT_SEND": "1"}):
            for override in ({}, {"mode": "ping"}):
                with self.subTest(headless=True, override=override):
                    verdict = hook(tool_name="everett_send", args={"text": "hi", **override})
                    self.assertEqual(verdict["action"], "block")

    def test_t3_wake_retry_requires_approval(self):
        hook = _hook(self._registered())
        verdict = hook(tool_name="everett_retry", args={"message_id": "m123"})
        self.assertEqual(verdict["action"], "approve")
        self.assertIn("m123", verdict["message"])

    def test_control_observers_and_stop_need_no_approval(self):
        ctx = self._registered()
        hook = _hook(ctx)
        for action in ("threads", "read", "stop"):
            with self.subTest(action=action):
                self.assertIsNone(
                    hook(tool_name="everett_control", args={"action": action, "session": "hermes-9"})
                )

    def test_message_previews_first_200_characters_of_text(self):
        ctx = self._registered()
        long_text = "a" * 200 + "b" * 300
        verdict = _hook(ctx)(tool_name="everett_send", args={"text": long_text, "spawn": True})
        message = verdict["message"]
        self.assertIn("a" * 200, message)
        self.assertNotIn("b" * 10, message)
        self.assertIn("...", message)

    def test_unrelated_tools_and_malformed_args_pass_through(self):
        ctx = self._registered()
        hook = _hook(ctx)
        self.assertIsNone(hook(tool_name="terminal", args={"command": "ls"}))
        self.assertIsNone(hook(tool_name="everett_send", args=None))
        self.assertIsNone(hook(tool_name="everett_send", args="spawn"))
        self.assertIsNone(hook(tool_name="everett_control", args={}))

    def test_headless_everett_child_cannot_start_a_turn(self):
        ctx = self._registered()
        with patch.dict(os.environ, {"EVERETT_SEND": "1"}):
            verdict = _hook(ctx)(tool_name="everett_send", args={"text": "x", "spawn": True})
        self.assertEqual(verdict["action"], "block")

    def test_approval_bypass_blocks_starts_but_allows_inbox(self):
        hook = _hook(self._registered())
        with patch.object(PLUGIN, "approval_bypass_disabled", return_value=False):
            self.assertEqual(hook(
                tool_name="everett_broadcast", args={"text": "x", "targets": ["hermes-9"]},
            )["action"], "block")
            self.assertIsNone(hook(
                tool_name="everett_send", args={"text": "x", "to": "hermes-9", "mode": "inbox"},
            ))

    def test_directive_helpers_are_plain_json_ready(self):
        directive = APPROVAL_MOD.approval_directive(
            "everett_send", {"text": "x", "spawn": True, "dir": "/d"}, cwd="/cwd"
        )
        self.assertEqual(json.loads(json.dumps(directive)), directive)


class RouteKeyPublicApiTests(unittest.TestCase):
    def test_no_private_globals_access_remains(self):
        source = (PLUGIN_ROOT / "__init__.py").read_text(encoding="utf-8")
        self.assertNotIn("__globals__", source)
        self.assertNotIn("bound_session_key", source)

    def test_route_key_uses_hook_supplied_key_first(self):
        ctx = FakeContext()

        class NoGateway:
            pass

        with patch.dict(sys.modules, {"gateway": NoGateway()}):
            self.assertEqual(PLUGIN._session_route_key(ctx, "hermes-1", "hook:key"), "hook:key")

    def test_route_key_uses_public_get_session_env(self):
        import types

        ctx = FakeContext()
        fake_gateway = types.ModuleType("gateway")
        fake_session_ctx = types.ModuleType("gateway.session_context")
        fake_session_ctx.get_session_env = lambda key, default="": {
            "HERMES_SESSION_ID": "hermes-1",
            "HERMES_SESSION_KEY": "agent:main:telegram:dm:1",
        }.get(key, default)
        fake_gateway.session_context = fake_session_ctx

        with patch.dict(sys.modules, {"gateway": fake_gateway, "gateway.session_context": fake_session_ctx}):
            self.assertEqual(PLUGIN._session_route_key(ctx, "hermes-1"), "agent:main:telegram:dm:1")
            self.assertIsNone(PLUGIN._session_route_key(ctx, "hermes-2"))


if __name__ == "__main__":
    unittest.main()
