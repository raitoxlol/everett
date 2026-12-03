#!/usr/bin/env python3
"""Check the trigger and concurrency policy of CI workflows."""

import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from textwrap import dedent

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ROOT / ".github/workflows"
CI_WORKFLOWS = ("ci.yml", "cloudflare.yml", "rust.yml")
REUSABLE_RELAY = 'contains(toJSON(inputs), \'"caller_run_id":\')'
PINNED_REF = "github.event_name != 'workflow_dispatch' && github.ref_type != 'tag'"
RELEASE_PUSH = "github.event_name == 'push' && github.ref_type == 'tag'"
RUST_GROUP = f"{RELEASE_PUSH} && 'release-tags' || github.event_name != 'workflow_dispatch' && github.ref || github.run_id"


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
    job = "  test:"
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
    template, workflow, event, ref, *, caller_run_id=None,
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
        f"{PINNED_REF} && github.ref || github.run_id": ref if not manual and not tag else run_id,
        RUST_GROUP: "release-tags" if event == "push" and tag else (run_id if manual else ref),
        f"{relay_ref} && github.ref || github.run_id": ref if caller_run_id is None and not manual else run_id,
        "github.sha": sha,
    }
    return re.sub(r"\$\{\{\s*(.*?)\s*\}\}", lambda match: values[match[1]], template)


def job_block(workflow, job):
    text = (WORKFLOWS / workflow).read_text(encoding="utf-8")
    match = re.search(rf"(?m)^  {re.escape(job)}:\n(?:^    .*\n|^\s*\n)*", text)
    return match[0] if match else ""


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
        for workflow in CI_WORKFLOWS:
            with self.subTest(workflow=workflow):
                settings = concurrency_settings(workflow, workflow_level=True)
                group = settings.get("group", "")
                self.assertIn("github.ref || github.run_id", group)
                self.assertNotIn("needs.", group)
                ref_job = job_block(workflow, "ref-key")
                if ref_job:
                    self.assertIn("if: github.event_name == 'workflow_dispatch'", ref_job)
                    self.assertNotIn("'pull_request'", ref_job)
                    self.assertIn(
                        "if: ${{ !cancelled() && (needs.ref-key.result == 'success' || needs.ref-key.result == 'skipped') }}",
                        job_block(workflow, "test"),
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

    def test_caller_and_reusable_relay_groups_are_distinct(self):
        tag_push = {"workflow": "Rust binary", "event": "push", "ref": "refs/tags/v9.9.9"}
        rust = concurrency_settings("rust.yml", workflow_level=True)["group"]
        for workflow_level in (False, True):
            with self.subTest(workflow_level=workflow_level):
                relay = concurrency_settings("cloudflare.yml", workflow_level=workflow_level)["group"]
                self.assertNotEqual(
                    render_group(rust, **tag_push),
                    render_group(relay, **tag_push, caller_run_id="12345"),
                )
                self.assertTrue(relay.startswith("cloudflare-"), relay)

    def test_rust_and_release_journey_qualification_runs_have_independent_slots(self):
        for workflow in ("ci.yml", "rust.yml"):
            with self.subTest(workflow=workflow):
                self.assertFalse(job_block(workflow, "ref-key"))
                early = concurrency_settings(workflow, workflow_level=True)["group"]
                first = render_group(early, workflow, "workflow_dispatch", "refs/heads/Feature")
                second = render_group(early, workflow, "workflow_dispatch", "refs/heads/feature", run_id="67890")
                duplicate = render_group(early, workflow, "workflow_dispatch", "refs/heads/Feature", run_id="98765")
                self.assertEqual(3, len({first.casefold(), second.casefold(), duplicate.casefold()}))
        journey = concurrency_settings("ci.yml", workflow_level=True)["group"]
        first = render_group(journey, "Release journey", "push", "refs/tags/v2.5.4", run_id="1")
        second = render_group(journey, "Release journey", "push", "refs/tags/v2.5.4", run_id="2")
        self.assertNotEqual(first, second)

    def test_cloudflare_dispatches_distinguish_case_and_only_replace_same_commit(self):
        workflow = "cloudflare.yml"
        context = (workflow, "workflow_dispatch")
        ref = "refs/heads/Feature"
        early = concurrency_settings(workflow, workflow_level=True)["group"]
        self.assertNotEqual(
            render_group(early, *context, ref, run_id="12345"),
            render_group(early, *context, ref, run_id="67890"),
        )
        late = concurrency_settings(workflow)["group"]
        first = render_group(late, *context, ref, sha="a" * 40)
        duplicate = render_group(late, *context, ref, run_id="67890", sha="a" * 40)
        newer = render_group(late, *context, ref, run_id="67890", sha="b" * 40)
        case_variant = render_group(late, *context, ref.lower(), sha="a" * 40)
        self.assertEqual(first, duplicate)
        self.assertNotEqual(first, newer)
        self.assertNotEqual(first.casefold(), case_variant.casefold())
        self.assertEqual("true", concurrency_settings(workflow)["cancel-in-progress"])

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

    def test_only_release_tag_pushes_can_publish(self):
        release = job_block("rust.yml", "release")
        self.assertIn("github.event_name == 'push'", release)
        self.assertIn("startsWith(github.ref, 'refs/tags/v')", release)
        self.assertIn("needs: [build, windows]", release)
        for job in ("build", "relay"):
            self.assertIn("inputs.build_artifacts == true", job_block("rust.yml", job))

    def test_rust_publishers_lock_before_scheduling_any_runner(self):
        settings = concurrency_settings("rust.yml", workflow_level=True)
        group = settings["group"]
        tag = ("Rust binary", "push", "refs/tags/v2.5.4")
        first = render_group(group, *tag, run_id="100", sha="a" * 40)
        self.assertEqual(first, render_group(group, *tag, run_id="200", sha="b" * 40))
        self.assertNotEqual(first, render_group(group, "Rust binary", "workflow_dispatch", tag[-1]))
        other_tag = ("Rust binary", "push", "refs/tags/v2.6.0")
        self.assertEqual(first, render_group(group, *other_tag, run_id="300"))
        self.assertNotIn("needs.", group)
        self.assertEqual(
            "${{ !(github.event_name == 'push' && github.ref_type == 'tag') }}",
            settings["cancel-in-progress"],
        )

    def test_rust_and_release_journey_check_names_are_stable(self):
        # GitHub prefixes every called workflow check with the caller job name.
        for workflow, jobs in (
            ("ci.yml", ("host-evidence-python39", "verify")),
            ("rust.yml", ("test", "windows", "msrv", "fixture-isolation", "dispatch-model",
                          "delivery-model", "projection-and-transcript-models", "private-writes")),
        ):
            with self.subTest(workflow=workflow):
                for job in jobs:
                    self.assertIn("runs-on:", job_block(workflow, job))
        self.assertIn("name: Windows x64 release qualification", job_block("rust.yml", "windows"))

    @unittest.skipUnless(
        all(shutil.which(program) for program in ("bash", "git", "jq")), "requires Bash, Git, and jq",
    )
    def test_rust_publishes_only_the_live_exact_tag_commit(self):
        release = job_block("rust.yml", "release")
        publish = release.split("      - name: Publish binaries to the GitHub release\n")[1]
        script = dedent(publish.split("        run: |\n")[1])
        ref = "refs/tags/v2.5.4-RC"
        cases = (
            ("lightweight", ref, False, False, False, ["create", "view", "PATCH"]),
            ("annotated", ref, True, False, False, ["create", "view", "PATCH"]),
            ("moved", ref, False, True, False, []),
            ("moved annotated", ref, True, True, False, []),
            ("during asset upload", ref, True, False, True, ["create", "view", "DELETE"]),
            ("wrong case", ref.lower(), False, False, False, []),
        )
        for name, remote_ref, annotated, already_moved, move_in_draft, calls in cases:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as directory:
                path = Path(directory)
                repo = path / "repo"
                remote = path / "remote.git"

                def git(*args, cwd=repo):
                    return subprocess.run(
                        ["git", "-c", "user.name=CI", "-c", "user.email=ci@example.invalid", *args],
                        cwd=cwd, check=True, capture_output=True, text=True,
                    ).stdout.strip()

                git("init", "-q", str(repo), cwd=path)
                git("commit", "-qm", "workflow commit", "--allow-empty")
                sha = git("rev-parse", "HEAD")
                git("commit", "-qm", "new tag target", "--allow-empty")
                newer = git("rev-parse", "HEAD")
                tag_name = remote_ref.removeprefix("refs/tags/")
                tag_args = ("-a", "-m", "release") if annotated else ()
                git("tag", *tag_args, tag_name, sha)
                git("clone", "-q", "--bare", str(repo), str(remote))
                git("remote", "add", "origin", str(remote))
                if already_moved:
                    git("--git-dir", str(remote), "tag", "-f", *tag_args, tag_name, newer)

                gh = path / "gh"
                gh.write_text(dedent("""\
                    #!/usr/bin/env bash
                    set -eu
                    case "$1" in
                      release)
                        printf '%s\\n' "$2" >> "$CALLS"
                        if [[ "$2" == create ]]; then
                          [[ " $* " == *" --draft "* ]]
                          if [[ "$MOVE_IN_DRAFT" == 1 ]]; then
                            git --git-dir="$REMOTE" update-ref "$GITHUB_REF" "$NEWER"
                          fi
                          printf '%s\\n' https://example.invalid/draft
                        fi
                        if [[ "$2" == view ]]; then
                          printf '%s\\n' '{"databaseId":123,"isDraft":true,"url":"https://example.invalid/draft"}'
                        fi
                        ;;
                      api)
                        printf '%s\\n' "$3" >> "$CALLS"
                        [[ "$4" == repos/example/everett/releases/123 ]]
                        if [[ "$3" == PATCH ]]; then [[ "$5 $6" == "-F draft=false" ]]; fi
                        ;;
                    esac
                    """), encoding="utf-8")
                gh.chmod(0o755)
                call_log = path / "calls"
                call_log.touch()
                result = subprocess.run(
                    ["bash", "-eo", "pipefail", "-c", script],
                    cwd=repo, text=True, capture_output=True,
                    env=dict(os.environ, PATH=f"{path}{os.pathsep}{os.environ['PATH']}",
                             GITHUB_REF=ref, GITHUB_REF_NAME=ref.removeprefix("refs/tags/"),
                             GITHUB_SHA=sha, GITHUB_REPOSITORY="example/everett",
                             CALLS=str(call_log), REMOTE=str(remote), NEWER=newer,
                             MOVE_IN_DRAFT="1" if move_in_draft else "0"),
                )
                self.assertEqual(calls, call_log.read_text(encoding="utf-8").splitlines(), result.stderr)
                self.assertEqual("PATCH" in calls, result.returncode == 0, result.stderr)

    def test_only_reusable_relay_requires_caller_run_id(self):
        text = (WORKFLOWS / "cloudflare.yml").read_text(encoding="utf-8")
        dispatch = text.split("  workflow_dispatch:\n", 1)[1].split("  workflow_call:\n", 1)[0]
        self.assertNotIn("caller_run_id", dispatch)
        call = text.split("  workflow_call:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertRegex(call, r"(?m)^      caller_run_id:\n(?:^        [^\n]+\n)*?^        required: true$")

    def test_rust_passes_its_caller_run_id(self):
        rust = job_block("rust.yml", "relay")
        self.assertIn("caller_run_id: ${{ github.run_id }}", rust)


if __name__ == "__main__":
    unittest.main()
