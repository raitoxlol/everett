#!/usr/bin/env python3
"""Keep branch pushes from duplicating pull-request CI runs."""

import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def _scalar(text):
    text = text.strip()
    if len(text) >= 2 and text[0] == text[-1] and text[0] in "'\"":
        return text[1:-1]
    return text


def _inline_list(text):
    text = text.strip()
    if not (text.startswith("[") and text.endswith("]")):
        return None
    inner = text[1:-1].strip()
    return [] if not inner else [_scalar(part) for part in inner.split(",")]


def trigger_events(path):
    """Parse the small mapping subset used by these workflow trigger blocks."""
    events = {}
    in_on = False
    event = None
    key = None
    for raw in path.read_text(encoding="utf-8").splitlines():
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        indent = len(raw) - len(raw.lstrip(" "))
        stripped = raw.strip()
        if indent == 0:
            if in_on:
                break
            in_on = stripped == "on:"
            continue
        if not in_on:
            continue
        if indent == 2:
            name, _, value = stripped.partition(":")
            event = name
            key = None
            events[event] = {}
            if value.strip():
                events[event] = _scalar(value)
            continue
        if event is None or not isinstance(events[event], dict):
            continue
        if indent == 4 and not stripped.startswith("- "):
            name, _, value = stripped.partition(":")
            key = name
            parsed = _inline_list(value)
            events[event][key] = parsed if parsed is not None else ([] if not value.strip() else _scalar(value))
            continue
        if key and indent > 4 and stripped.startswith("- "):
            current = events[event].setdefault(key, [])
            if isinstance(current, list):
                current.append(_scalar(stripped[2:]))
    return events


def concurrency_settings(path):
    """Parse the small top-level concurrency mapping used by workflows."""
    settings = {}
    in_block = False
    for raw in path.read_text(encoding="utf-8").splitlines():
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        indent = len(raw) - len(raw.lstrip(" "))
        stripped = raw.strip()
        if indent == 0:
            in_block = stripped == "concurrency:"
            continue
        if in_block and indent == 2:
            name, _, value = stripped.partition(":")
            settings[name] = _scalar(value)
    return settings


def render_group(template, workflow, event, ref, build_artifacts="", caller_run_id=""):
    return (
        template.replace("${{ github.workflow }}", workflow)
        .replace("${{ github.event_name }}", event)
        .replace("${{ github.ref }}", ref)
        .replace("${{ inputs.build_artifacts }}", build_artifacts)
        .replace("${{ inputs.caller_run_id }}", caller_run_id)
    )


class CiTriggerTests(unittest.TestCase):
    def test_release_journey_pushes_only_main_and_release_tags(self):
        events = trigger_events(ROOT / ".github/workflows/ci.yml")
        self.assertIn("pull_request", events)
        self.assertIn("workflow_dispatch", events)
        push = events.get("push", {})
        self.assertEqual(["main"], push.get("branches"))
        self.assertEqual(["v*"], push.get("tags"))

    def test_cloudflare_pushes_only_main(self):
        events = trigger_events(ROOT / ".github/workflows/cloudflare.yml")
        self.assertIn("pull_request", events)
        self.assertIn("workflow_dispatch", events)
        self.assertIn("workflow_call", events)
        push = events.get("push", {})
        self.assertEqual(["main"], push.get("branches"))
        self.assertNotIn("tags", push)

    def test_trigger_parser_accepts_block_lists(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Path(directory) / "workflow.yml"
            fixture.write_text(
                "name: fixture\non:\n  push:\n    branches:\n      - main\n    tags:\n      - 'v*'\n  pull_request:\n",
                encoding="utf-8",
            )
            push = trigger_events(fixture)["push"]
            self.assertEqual(["main"], push["branches"])
            self.assertEqual(["v*"], push["tags"])

    def test_repeated_ci_events_cancel_only_their_own_ref(self):
        for workflow in ["ci.yml", "cloudflare.yml", "rust.yml"]:
            with self.subTest(workflow=workflow):
                settings = concurrency_settings(ROOT / ".github/workflows" / workflow)
                group = settings.get("group", "")
                same = render_group(group, "Workflow", "push", "refs/heads/main")
                self.assertEqual(same, render_group(group, "Workflow", "push", "refs/heads/main"))
                self.assertNotEqual(
                    same,
                    render_group(group, "Workflow", "pull_request", "refs/heads/main"),
                )
                self.assertNotEqual(
                    same,
                    render_group(group, "Workflow", "push", "refs/heads/other"),
                )
                if workflow == "rust.yml":
                    self.assertIn("startsWith(github.ref, 'refs/tags/')", settings.get("cancel-in-progress", ""))
                else:
                    self.assertEqual("true", settings.get("cancel-in-progress"))

    def test_caller_and_reusable_relay_groups_are_distinct(self):
        rust = concurrency_settings(ROOT / ".github/workflows/rust.yml")["group"]
        relay = concurrency_settings(ROOT / ".github/workflows/cloudflare.yml")["group"]
        context = {
            "workflow": "Rust binary",
            "event": "push",
            "ref": "refs/tags/v9.9.9",
        }
        self.assertNotEqual(
            render_group(rust, **context),
            render_group(relay, **context),
        )
        self.assertNotIn("github.workflow", relay)
        self.assertTrue(relay.startswith("cloudflare-"), relay)

    def test_rust_dispatch_modes_and_tags_do_not_cancel_active_publishers(self):
        settings = concurrency_settings(ROOT / ".github/workflows/rust.yml")
        group = settings.get("group", "")
        self.assertIn("${{ inputs.build_artifacts }}", group)
        base = {
            "workflow": "Rust binary",
            "event": "workflow_dispatch",
            "ref": "refs/heads/main",
        }
        self.assertNotEqual(
            render_group(group, **base, build_artifacts="false"),
            render_group(group, **base, build_artifacts="true"),
        )
        cancel = settings.get("cancel-in-progress", "")
        self.assertEqual("${{ ! startsWith(github.ref, 'refs/tags/') }}", cancel)


    def test_standalone_relay_dispatch_cannot_supply_caller_run_id(self):
        text = (ROOT / ".github/workflows/cloudflare.yml").read_text(encoding="utf-8")
        dispatch = text.split("  workflow_dispatch:\n", 1)[1].split("  workflow_call:\n", 1)[0]
        self.assertNotIn("caller_run_id", dispatch)
        call = text.split("  workflow_call:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertIn("caller_run_id", call)

    def test_reusable_relay_uses_caller_run_id_not_standalone_key(self):
        settings = concurrency_settings(ROOT / ".github/workflows/cloudflare.yml")
        group = settings.get("group", "")
        self.assertIn("${{ inputs.caller_run_id }}", group)
        context = {"workflow": "Rust binary", "event": "workflow_dispatch", "ref": "refs/heads/main"}
        standalone = render_group(group, **context, caller_run_id="")
        reusable = render_group(group, **context, caller_run_id="12345")
        self.assertNotEqual(standalone, reusable)
        self.assertIn("12345", reusable)
        rust = (ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8")
        self.assertIn("caller_run_id: ${{ github.run_id }}", rust)


if __name__ == "__main__":
    unittest.main()
