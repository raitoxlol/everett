"""Exercise publication against real Git refs and stubbed GitHub responses."""

import importlib.util
import io
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit

SPEC = importlib.util.spec_from_file_location(
    "publish_release", Path(__file__).with_name("publish-release.py"),
)
PUBLISH = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PUBLISH)

TAG = "v2.5.4-RC"
REF = f"refs/tags/{TAG}"
REPO = "/repos/example/everett"
DRAFT = {
    "id": 123, "tag_name": TAG, "draft": True,
    "upload_url": f"https://uploads.github.com{REPO}/releases/123/assets{{?name,label}}",
    "html_url": "https://github.com/example/everett/releases/tag/v2.5.4-RC",
}


def response(data, status=200):
    body = io.BytesIO(json.dumps(data).encode())
    body.status = status
    return body


class PublishReleaseTests(unittest.TestCase):
    def git(self, *args):
        return subprocess.run(
            ["git", "-c", "user.name=CI", "-c", "user.email=ci@example.invalid", *args],
            check=True, capture_output=True, text=True,
        ).stdout.strip()

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        cwd = Path.cwd()
        self.addCleanup(os.chdir, cwd)
        os.chdir(temp.name)
        self.git("init", "-q")
        self.git("commit", "-qm", "workflow commit", "--allow-empty")
        self.sha = self.git("rev-parse", "HEAD")
        self.git("commit", "-qm", "another commit", "--allow-empty")
        self.newer = self.git("rev-parse", "HEAD")
        self.git("init", "-q", "--bare", "remote.git")
        self.git("remote", "add", "origin", str(Path("remote.git").resolve()))
        Path("RELEASE_NOTES.md").write_text("Qualified assets\n", encoding="utf-8")
        Path("dist").mkdir()
        Path("dist/asset.tar.gz").write_bytes(b"archive")
        Path("dist/asset.tar.gz.sha256").write_bytes(b"digest")
        self.mock_ruleset = {
            "id": 42, "target": "tag", "enforcement": "active", "source_type": "Organization",
            "bypass_actors": [], "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": []}},
            "rules": [{"type": "update", "parameters": {"update_allows_fetch_and_merge": False}},
                      {"type": "deletion"}],
        }
        self.calls = []
        self.existing = None
        self.publish_error = False
        self.draft_on_cleanup = DRAFT
        self.fail_upload = False
        self.on_upload = lambda: None
        self.tag(self.sha)
        self.addCleanup(patch.stopall)
        patch.dict(os.environ, {
            "GITHUB_EVENT_NAME": "push", "GITHUB_REF": REF, "GITHUB_REF_NAME": TAG,
            "GITHUB_SHA": self.sha, "GITHUB_REPOSITORY": REPO.removeprefix("/repos/"),
            "GITHUB_API_URL": "https://api.github.com", "GH_TOKEN": "publisher",
            "RELEASE_RULESET_TOKEN": "ruleset-verifier",
        }).start()
        patch.object(PUBLISH, "urlopen", self.github).start()

    def tag(self, sha, *, annotated=False):
        args = ("-a", "-m", "annotated release") if annotated else ()
        self.git("tag", "-f", *args, TAG, sha)
        self.git("push", "--force", "origin", f"{REF}:{REF}")

    def github(self, request, **_):
        url = urlsplit(request.full_url)
        endpoint = url.path.removeprefix(REPO)
        method = request.get_method()
        query = parse_qs(url.query)
        self.calls.append((method, endpoint, query))

        def error(code):
            return HTTPError(request.full_url, code, "test response", {}, io.BytesIO())

        if endpoint.startswith("/rulesets"):
            self.assertEqual("Bearer ruleset-verifier", request.get_header("Authorization"))
            self.assertEqual(["true"], query["includes_parents"])
            if endpoint == "/rulesets":
                self.assertEqual(["tag"], query["targets"])
                return response([] if self.mock_ruleset is None else [{"id": 42, "source_type": "Organization"}])
            self.assertEqual("/rulesets/42", endpoint)
            return response(self.mock_ruleset)

        self.assertEqual("Bearer publisher", request.get_header("Authorization"))
        if (method, endpoint) == ("GET", f"/releases/tags/{TAG}"):
            if self.existing is None:
                raise error(404)
            return response(self.existing)
        if (method, endpoint) == ("POST", "/releases"):
            self.assertEqual({"tag_name": TAG, "draft": True, "target_commitish": self.sha,
                              "name": f"Everett {TAG[1:]}", "body": "Qualified assets\n"},
                             json.loads(request.data))
            return response(DRAFT, 201)
        if (method, endpoint) == ("POST", "/releases/123/assets"):
            self.assertEqual("uploads.github.com", url.netloc)
            name = query["name"][0]
            self.assertEqual(Path("dist", name).read_bytes(), request.data.read())
            if name.endswith(".sha256"):
                if self.fail_upload:
                    raise error(502)
                self.on_upload()
            return response({"state": "uploaded"}, 201)
        if endpoint == "/releases/123":
            if method == "GET":
                return response(self.draft_on_cleanup)
            if method == "DELETE":
                return response(None, 204)
            if method == "PATCH":
                self.assertEqual({"draft": False}, json.loads(request.data))
                if self.publish_error:
                    raise TimeoutError("lost PATCH response")
                return response(dict(DRAFT, draft=False))
        self.fail(f"Unexpected request {method} {endpoint}")

    def release_calls(self):
        return [(method, path) for method, path, _ in self.calls if path.startswith("/releases")]

    def test_lightweight_and_annotated_tags_publish_the_response_draft(self):
        for annotated in (False, True):
            with self.subTest(annotated=annotated):
                self.tag(self.sha, annotated=annotated)
                self.calls.clear()
                PUBLISH.publish()
                self.assertEqual([
                    ("GET", f"/releases/tags/{TAG}"), ("POST", "/releases"),
                    ("POST", "/releases/123/assets"), ("POST", "/releases/123/assets"), ("PATCH", "/releases/123"),
                ], self.release_calls())
                rules_reads = [path for method, path, _ in self.calls if path.startswith("/rulesets")]
                self.assertEqual(["/rulesets", "/rulesets/42"] * 2, rules_reads)

    def test_moved_or_deleted_tags_fail_even_with_a_matching_branch(self):
        for annotated in (False, True):
            with self.subTest(annotated=annotated):
                self.tag(self.newer, annotated=annotated)
                with self.assertRaisesRegex(PUBLISH.ReleaseError, "no longer resolves"):
                    PUBLISH.publish()
                self.tag(self.sha, annotated=annotated)
                PUBLISH.require_tag_commit(REF, self.sha)
                self.git("--git-dir=remote.git", "update-ref", f"refs/heads/{REF}", self.sha)
                self.git("--git-dir=remote.git", "update-ref", "-d", REF)
                with self.assertRaisesRegex(PUBLISH.ReleaseError, "no longer resolves"):
                    PUBLISH.publish()
                self.assertEqual([], self.release_calls())
                self.git("--git-dir=remote.git", "update-ref", "-d", f"refs/heads/{REF}")

    def test_missing_or_unverifiable_rules_fail_before_draft_creation(self):
        safe = self.mock_ruleset
        for unsafe in (
            None,
            {key: value for key, value in safe.items() if key != "bypass_actors"},
            dict(safe, bypass_actors=[{"actor_type": "RepositoryRole"}]),
            dict(safe, enforcement="evaluate"),
            dict(safe, rules=[{"type": "deletion"}]),
            dict(safe, conditions={"ref_name": {"include": ["refs/tags/v*"], "exclude": [REF]}}),
        ):
            with self.subTest(ruleset=unsafe):
                self.mock_ruleset = unsafe
                with self.assertRaisesRegex(PUBLISH.ReleaseError, "Set the RELEASE_RULESET_TOKEN"):
                    PUBLISH.publish()
                self.assertEqual([], self.release_calls())

    def test_loss_of_protection_during_upload_deletes_only_own_draft(self):
        def disable_ruleset():
            self.mock_ruleset["enforcement"] = "disabled"

        self.on_upload = disable_ruleset
        with self.assertRaisesRegex(PUBLISH.ReleaseError, "Cannot verify release tag protection"):
            PUBLISH.publish()
        self.assertEqual([("GET", "/releases/123"), ("DELETE", "/releases/123")], self.release_calls()[-2:])
        self.assertNotIn(("PATCH", "/releases/123"), self.release_calls())

    def test_upload_failure_after_first_asset_deletes_only_own_draft(self):
        self.fail_upload = True
        with self.assertRaises(HTTPError):
            PUBLISH.publish()
        self.assertEqual([("GET", "/releases/123"), ("DELETE", "/releases/123")], self.release_calls()[-2:])
        self.assertNotIn(("PATCH", "/releases/123"), self.release_calls())
        self.assertEqual(1, self.release_calls().count(("GET", f"/releases/tags/{TAG}")))

    def test_cleanup_leaves_a_release_that_has_become_public(self):
        self.fail_upload = True
        self.draft_on_cleanup = dict(DRAFT, draft=False)
        with self.assertRaises(HTTPError):
            PUBLISH.publish()
        self.assertEqual(("GET", "/releases/123"), self.release_calls()[-1])
        self.assertNotIn(("DELETE", "/releases/123"), self.release_calls())

    def test_existing_public_release_is_detected_before_any_write(self):
        self.existing = dict(DRAFT, draft=False, id=456)
        with self.assertRaisesRegex(PUBLISH.ReleaseError, "already exists.*456"):
            PUBLISH.publish()
        self.assertEqual([("GET", f"/releases/tags/{TAG}")], self.release_calls())

    def test_ambiguous_publication_error_preserves_the_release(self):
        self.publish_error = True
        with self.assertRaisesRegex(PUBLISH.ReleaseError, "Publication may have succeeded"):
            PUBLISH.publish()
        self.assertEqual(("PATCH", "/releases/123"), self.release_calls()[-1])
        self.assertNotIn(("DELETE", "/releases/123"), self.release_calls())

    def test_manual_dispatch_has_no_side_effects(self):
        with patch.dict(os.environ, {"GITHUB_EVENT_NAME": "workflow_dispatch"}):
            with self.assertRaisesRegex(PUBLISH.ReleaseError, "requires a push"):
                PUBLISH.publish()
        self.assertEqual([], self.calls)
