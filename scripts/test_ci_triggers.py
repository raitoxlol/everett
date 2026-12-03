#!/usr/bin/env python3
"""Check the trigger and concurrency policy of CI workflows."""

import hashlib
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from textwrap import dedent

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ROOT / ".github/workflows"
CONCURRENT_JOBS = {"ci.yml": "checks", "cloudflare.yml": "test", "rust.yml": "checks"}
REUSABLE_RELAY = 'contains(toJSON(inputs), \'"caller_run_id":\')'
PINNED_REF = "github.event_name != 'workflow_dispatch' && github.ref_type != 'tag'"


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


def concurrency_settings(workflow, *, workflow_level=False):
    """Read the workflow or check job concurrency mapping."""
    settings = {}
    job = f"  {CONCURRENT_JOBS[workflow]}:"
    block_indent = 0 if workflow_level else 4
    in_scope = workflow_level
    in_block = False
    for raw in (WORKFLOWS / workflow).read_text(encoding="utf-8").splitlines():
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        indent = len(raw) - len(raw.lstrip(" "))
        stripped = raw.strip()
        if not workflow_level and indent <= 2:
            in_scope = raw == job
            in_block = False
            continue
        if in_scope and indent <= block_indent:
            in_block = indent == block_indent and stripped == "concurrency:"
            continue
        if in_block and indent == block_indent + 2:
            name, _, value = stripped.partition(":")
            settings[name] = _scalar(value)
    return settings


def render_group(
    template, workflow, event, ref, *, build_artifacts="", caller_run_id=None,
    run_id="12345", digest=True, sha="a" * 40,
):
    ref_digest = hashlib.sha256(ref.encode()).hexdigest() if digest else ""
    manual = event == "workflow_dispatch"
    tag = ref.startswith("refs/tags/")
    relay_ref = f"!{REUSABLE_RELAY} && github.event_name != 'workflow_dispatch'"
    values = {
        "github.workflow": workflow,
        "github.event_name": event,
        "github.ref": ref,
        "needs.ref-key.outputs.digest": ref_digest,
        "needs.ref-key.outputs.digest || github.run_id": ref_digest or run_id,
        "inputs.build_artifacts": build_artifacts,
        "inputs.caller_run_id": caller_run_id or "",
        f"{PINNED_REF} && github.ref || github.run_id": ref if not manual and not tag else run_id,
        f"{relay_ref} && github.ref || github.run_id": ref if caller_run_id is None and not manual else run_id,
        "github.sha": sha,
        "github.event_name == 'workflow_dispatch' && github.sha || ''": sha if manual else "",
    }
    return re.sub(r"\$\{\{\s*(.*?)\s*\}\}", lambda match: values[match[1]], template)


class CiTriggerTests(unittest.TestCase):
    def test_release_workflows_push_only_main_and_release_tags(self):
        for workflow in ("ci.yml", "rust.yml"):
            with self.subTest(workflow=workflow):
                events = trigger_events(WORKFLOWS / workflow)
                self.assertIn("pull_request", events)
                self.assertIn("workflow_dispatch", events)
                push = events.get("push", {})
                self.assertEqual(["main"], push.get("branches"))
                self.assertEqual(["v*"], push.get("tags"))

    def test_cloudflare_pushes_only_main(self):
        events = trigger_events(WORKFLOWS / "cloudflare.yml")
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

    def test_prs_and_main_pushes_lock_before_scheduling_any_runner(self):
        cases = (("push", "refs/heads/main"), ("pull_request", "refs/pull/327/merge"))
        for workflow, job in CONCURRENT_JOBS.items():
            with self.subTest(workflow=workflow):
                settings = concurrency_settings(workflow, workflow_level=True)
                group = settings.get("group", "")
                self.assertIn("github.ref || github.run_id", group)
                self.assertNotIn("needs.", group)
                text = (WORKFLOWS / workflow).read_text(encoding="utf-8")
                ref_job = text.split("  ref-key:\n", 1)[1].split(f"  {job}:\n", 1)[0]
                self.assertIn("if: github.event_name == 'workflow_dispatch'", ref_job)
                self.assertNotIn("'pull_request'", ref_job)
                self.assertIn(
                    "if: ${{ !cancelled() && (needs.ref-key.result == 'success' || needs.ref-key.result == 'skipped') }}",
                    text,
                )
                groups = []
                for event, ref in cases:
                    first = render_group(group, workflow, event, ref)
                    second = render_group(group, workflow, event, ref, run_id="67890", sha="b" * 40)
                    self.assertIn(ref, first)
                    self.assertEqual(first, second)
                    groups.append(first)
                self.assertNotEqual(*groups)
                self.assertNotEqual(groups[1], render_group(group, workflow, "pull_request", "refs/pull/328/merge"))

    def test_empty_reusable_relay_input_never_takes_a_standalone_lock(self):
        workflow = "cloudflare.yml"
        text = (WORKFLOWS / workflow).read_text(encoding="utf-8")
        ref_job = text.split("  ref-key:\n", 1)[1].split("  test:\n", 1)[0]
        context = {"workflow": "Cloudflare relay", "event": "pull_request", "ref": "refs/pull/327/merge"}
        for workflow_level in (False, True):
            with self.subTest(workflow_level=workflow_level):
                group = concurrency_settings(workflow, workflow_level=workflow_level)["group"]
                digest = "if:" not in ref_job
                standalone = render_group(group, **context, digest=digest)
                reusable = render_group(group, **context, caller_run_id="", run_id="67890", digest=digest)
                self.assertNotEqual(standalone.casefold(), reusable.casefold())
                self.assertIn("67890", reusable)
                next_call = render_group(group, **context, caller_run_id="", run_id="98765", digest=digest)
                self.assertNotEqual(reusable, next_call)
        self.assertIn(f"if: github.event_name == 'workflow_dispatch' && !{REUSABLE_RELAY}", ref_job)

    def test_repeated_ci_events_cancel_only_their_own_ref(self):
        for workflow in CONCURRENT_JOBS:
            with self.subTest(workflow=workflow):
                settings = concurrency_settings(workflow)
                group = settings["group"]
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
        rust = concurrency_settings("rust.yml")["group"]
        relay = concurrency_settings("cloudflare.yml")["group"]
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

    def test_concurrency_groups_distinguish_case_only_refs(self):
        dispatch = ("workflow_dispatch", "refs/heads/Feature", "refs/heads/feature")
        tag_push = ("push", "refs/tags/v2.5.4-RC", "refs/tags/v2.5.4-rc")
        for workflow in CONCURRENT_JOBS:
            cases = [dispatch] if workflow == "cloudflare.yml" else [dispatch, tag_push]
            for event, upper, lower in cases:
                with self.subTest(workflow=workflow, event=event):
                    group = concurrency_settings(workflow)["group"]
                    self.assertIn("needs.ref-key.outputs.digest", group)
                    self.assertNotEqual(
                        render_group(group, workflow, event, upper).casefold(),
                        render_group(group, workflow, event, lower).casefold(),
                    )

    def test_late_dispatches_only_replace_checks_for_the_same_commit(self):
        for workflow in CONCURRENT_JOBS:
            with self.subTest(workflow=workflow):
                context = (workflow, "workflow_dispatch", "refs/heads/Feature")
                early = concurrency_settings(workflow, workflow_level=True)["group"]
                first = render_group(early, *context, run_id="12345")
                second = render_group(early, *context, run_id="67890")
                self.assertIn("12345", first)
                self.assertIn("67890", second)
                self.assertNotEqual(first, second)
                late = concurrency_settings(workflow)["group"]
                first = render_group(late, *context, run_id="12345", sha="a" * 40)
                duplicate = render_group(late, *context, run_id="67890", sha="a" * 40)
                newer = render_group(late, *context, run_id="67890", sha="b" * 40)
                self.assertEqual(first, duplicate)
                self.assertNotEqual(first, newer)

    def test_ref_key_hashes_the_exact_ref(self):
        workflow = (WORKFLOWS / "ref-key.yml").read_text(encoding="utf-8")
        script = dedent(workflow.split("        run: |\n", 1)[1])
        for ref in ("refs/heads/Feature", "refs/heads/feature", "refs/tags/v2.5.4-RC"):
            with self.subTest(ref=ref), tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "output"
                env = dict(os.environ, GITHUB_REF=ref, GITHUB_OUTPUT=str(output))
                subprocess.run([sys.executable, "-c", script], env=env, check=True)
                digest = hashlib.sha256(ref.encode()).hexdigest()
                self.assertEqual(f"value={digest}\n", output.read_text(encoding="utf-8"))

    def test_rust_dispatch_modes_and_tags_do_not_cancel_active_publishers(self):
        settings = concurrency_settings("rust.yml")
        group = settings["group"]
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
        self.assertEqual(cancel, concurrency_settings("rust.yml", workflow_level=True)["cancel-in-progress"])
        tag = ("Rust binary", "push", "refs/tags/v2.5.4")
        self.assertEqual(render_group(group, *tag, sha="a" * 40), render_group(group, *tag, sha="b" * 40))

    def test_only_reusable_relay_requires_caller_run_id(self):
        text = (WORKFLOWS / "cloudflare.yml").read_text(encoding="utf-8")
        dispatch = text.split("  workflow_dispatch:\n", 1)[1].split("  workflow_call:\n", 1)[0]
        self.assertNotIn("caller_run_id", dispatch)
        call = text.split("  workflow_call:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertRegex(call, r"(?m)^      caller_run_id:\n(?:^        [^\n]+\n)*?^        required: true$")

    def test_rust_passes_its_caller_run_id(self):
        rust = (WORKFLOWS / "rust-jobs.yml").read_text(encoding="utf-8")
        self.assertIn("caller_run_id: ${{ github.run_id }}", rust)


if __name__ == "__main__":
    unittest.main()
