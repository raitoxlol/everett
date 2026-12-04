"""Exercise publication against real Git refs and stubbed GitHub responses."""

import hashlib
import importlib.util
import io
import json
import os
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout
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
            "databaseId": 42, "target": "TAG", "enforcement": "ACTIVE",
            "bypassActors": {"totalCount": 0},
            "conditions": {"refName": {"include": ["refs/tags/v*"], "exclude": []}},
            "rules": {"nodes": [{"type": "UPDATE", "parameters": {"updateAllowsFetchAndMerge": False}},
                                {"type": "DELETION", "parameters": None}]},
        }
        self.graphql_errors = []
        self.paginate_rulesets = False
        self.calls = []
        self.existing = None
        self.listed_releases = []
        self.create_response = lambda draft: response(draft, 201)
        self.publish_error = False
        self.publish_payload = None
        self.draft = dict(DRAFT, assets=[])
        self.fail_upload = False
        self.after_first_upload = lambda: None
        self.on_upload = lambda: None
        self.on_publish = lambda draft: None
        self.tag(self.sha)
        self.addCleanup(patch.stopall)
        patch.dict(os.environ, {
            "GITHUB_EVENT_NAME": "push", "GITHUB_REF": REF, "GITHUB_REF_NAME": TAG,
            "GITHUB_SHA": self.sha, "GITHUB_REPOSITORY": REPO.removeprefix("/repos/"),
            "GITHUB_API_URL": "https://api.github.com", "GITHUB_GRAPHQL_URL": "https://api.github.com/graphql",
            "GH_TOKEN": "publisher",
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

        self.assertEqual("Bearer publisher", request.get_header("Authorization"))
        if (method, endpoint) == ("POST", "/graphql"):
            payload = json.loads(request.data)
            self.assertIn("includeParents: true", payload["query"])
            self.assertIn("targets: [TAG]", payload["query"])
            variables = payload["variables"]
            self.assertEqual(("example", "everett"), (variables["owner"], variables["name"]))
            first_page = self.paginate_rulesets and variables["after"] is None
            rulesets = {
                "nodes": [] if self.mock_ruleset is None or first_page else [self.mock_ruleset],
                "pageInfo": {"hasNextPage": first_page, "endCursor": "next" if first_page else None},
            }
            return response({"data": {"repository": {"rulesets": rulesets}}, "errors": self.graphql_errors})
        if (method, endpoint) == ("GET", f"/releases/tags/{TAG}"):
            if self.existing is None:
                raise error(404)
            return response(self.existing)
        if (method, endpoint) == ("GET", "/releases"):
            size = int(query["per_page"][0])
            offset = (int(query["page"][0]) - 1) * size
            return response(self.listed_releases[offset:offset + size])
        if (method, endpoint) == ("POST", "/releases"):
            self.assertEqual({"tag_name": TAG, "draft": True, "target_commitish": self.sha,
                              "name": f"Everett {TAG[1:]}", "body": "Qualified assets\n"},
                             json.loads(request.data))
            self.draft = dict(DRAFT, assets=[])
            self.listed_releases.append(self.draft)
            return self.create_response(self.draft)
        if (method, endpoint) == ("POST", "/releases/123/assets"):
            self.assertEqual("uploads.github.com", url.netloc)
            name = query["name"][0]
            data = request.data.read()
            self.assertEqual(Path("dist", name).read_bytes(), data)
            if name.endswith(".sha256"):
                if self.fail_upload:
                    raise error(502)
            asset = {
                "id": len(self.draft["assets"]) + 1, "name": name, "state": "uploaded",
                "size": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
            }
            self.draft["assets"].append(dict(asset))
            if len(self.draft["assets"]) == 1:
                self.after_first_upload()
            else:
                self.on_upload()
            return response(asset, 201)
        if endpoint == "/releases/123":
            if method == "GET":
                return response(self.draft)
            if method == "DELETE":
                return response(None, 204)
            if method == "PATCH":
                self.publish_payload = json.loads(request.data)
                if self.publish_error:
                    raise TimeoutError("lost PATCH response")
                self.draft.update(self.publish_payload)
                self.on_publish(self.draft)
                return response(self.draft)
        self.fail(f"Unexpected request {method} {endpoint}")

    def release_calls(self):
        return [(method, path) for method, path, _ in self.calls if path.startswith("/releases")]

    def test_lightweight_and_annotated_tags_publish_the_response_draft(self):
        for annotated in (False, True):
            with self.subTest(annotated=annotated):
                self.tag(self.sha, annotated=annotated)
                self.calls.clear()
                self.listed_releases = [dict(DRAFT, tag_name=TAG.lower(), id=456)]
                PUBLISH.publish()
                self.assertEqual({"draft": False, "tag_name": TAG, "target_commitish": self.sha},
                                 self.publish_payload)
                self.assertEqual([
                    ("GET", f"/releases/tags/{TAG}"), ("GET", "/releases"), ("POST", "/releases"),
                    ("GET", "/releases/123"), ("POST", "/releases/123/assets"),
                    ("GET", "/releases/123"), ("POST", "/releases/123/assets"),
                    ("GET", "/releases/123"), ("PATCH", "/releases/123"),
                ], self.release_calls())
                rules_reads = [path for method, path, _ in self.calls if path == "/graphql"]
                self.assertEqual(["/graphql"] * 2, rules_reads)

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
            {key: value for key, value in safe.items() if key != "bypassActors"},
            dict(safe, bypassActors=None),
            dict(safe, bypassActors={"totalCount": 1}),
            dict(safe, enforcement="EVALUATE"),
            dict(safe, target="BRANCH"),
            dict(safe, rules={"nodes": [{"type": "DELETION"}]}),
            dict(safe, rules={"nodes": [
                {"type": "DELETION"}, {"type": "UPDATE", "parameters": {"updateAllowsFetchAndMerge": True}},
            ]}),
            dict(safe, conditions={"refName": {"include": ["refs/tags/v*"], "exclude": [REF]}}),
        ):
            with self.subTest(ruleset=unsafe):
                self.mock_ruleset = unsafe
                with self.assertRaisesRegex(PUBLISH.ReleaseError, "Cannot verify release tag protection"):
                    PUBLISH.publish()
                self.assertEqual([], self.release_calls())

    def test_graphql_partial_data_with_errors_cannot_prove_protection(self):
        self.graphql_errors = [{"message": "Resource not accessible by integration"}]
        with self.assertRaisesRegex(PUBLISH.ReleaseError, "Cannot verify release tag protection"):
            PUBLISH.publish()
        self.assertEqual([], self.release_calls())

    def test_ruleset_on_a_later_page_can_prove_protection(self):
        self.paginate_rulesets = True
        PUBLISH.publish()
        self.assertEqual(4, sum(path == "/graphql" for _, path, _ in self.calls))

    def test_loss_of_protection_during_upload_leaves_the_release_alone(self):
        def disable_ruleset():
            self.mock_ruleset["enforcement"] = "DISABLED"

        self.on_upload = disable_ruleset
        with self.assertRaisesRegex(PUBLISH.ReleaseError, "Cannot verify release tag protection"):
            PUBLISH.publish()
        self.assertEqual(("POST", "/releases/123/assets"), self.release_calls()[-1])
        self.assertFalse(any(path == "/releases/123" and method != "GET" for method, path in self.release_calls()))

    def test_upload_failure_after_first_asset_leaves_the_release_alone(self):
        self.fail_upload = True
        with self.assertRaisesRegex(PUBLISH.ReleaseError, "Inspect release 123 before rerunning"):
            PUBLISH.publish()
        self.assertEqual(("POST", "/releases/123/assets"), self.release_calls()[-1])
        self.assertFalse(any(path == "/releases/123" and method != "GET" for method, path in self.release_calls()))
        self.assertEqual(1, self.release_calls().count(("GET", f"/releases/tags/{TAG}")))

    def test_rerun_after_failed_upload_stops_on_a_draft_on_a_later_page(self):
        self.listed_releases = [dict(DRAFT, tag_name=f"v1.0.{i}", id=1000 + i) for i in range(100)]
        self.fail_upload = True
        with self.assertRaisesRegex(PUBLISH.ReleaseError, "Inspect release 123 before rerunning"):
            PUBLISH.publish()

        self.fail_upload = False
        self.calls.clear()
        with self.assertRaisesRegex(PUBLISH.ReleaseError, rf"{TAG}.*ID 123.*inspect"):
            PUBLISH.publish()
        self.assertEqual([
            ("GET", f"/releases/tags/{TAG}"), ("GET", "/releases"), ("GET", "/releases"),
        ], self.release_calls())

    def test_ambiguous_draft_creation_names_the_tag_and_blocks_a_rerun(self):
        def lost_response(_):
            raise TimeoutError("lost draft POST response")

        for create_response in (lost_response, lambda _: response({"draft": True}, 201)):
            with self.subTest(create_response=create_response):
                self.listed_releases.clear()
                self.calls.clear()
                self.create_response = create_response
                with self.assertRaisesRegex(PUBLISH.ReleaseError, rf"may have succeeded for {TAG}.*Releases page"):
                    PUBLISH.publish()
                self.assertEqual(("POST", "/releases"), self.release_calls()[-1])

                self.calls.clear()
                with self.assertRaisesRegex(PUBLISH.ReleaseError, rf"{TAG}.*ID 123.*inspect"):
                    PUBLISH.publish()
                self.assertEqual([("GET", f"/releases/tags/{TAG}"), ("GET", "/releases")], self.release_calls())

    def test_retagged_or_published_draft_stops_before_patch(self):
        for change in ({"tag_name": "v9.9.9"}, {"draft": False}):
            with self.subTest(change=change):
                self.calls.clear()
                self.listed_releases.clear()
                self.on_upload = lambda: self.draft.update(change)
                with self.assertRaisesRegex(PUBLISH.ReleaseError, "release 123.*draft"):
                    PUBLISH.publish()
                self.assertEqual([("GET", "/releases/123")] * 3,
                                 [(method, path) for method, path in self.release_calls() if path == "/releases/123"])

    def test_draft_changed_between_uploads_stops_before_next_upload(self):
        for change in ({"id": 456}, {"tag_name": "v9.9.9"}, {"draft": False}):
            with self.subTest(change=change):
                self.calls.clear()
                self.listed_releases.clear()
                self.after_first_upload = lambda: self.draft.update(change)
                with self.assertRaisesRegex(PUBLISH.ReleaseError, "release 123.*draft"):
                    PUBLISH.publish()
                writes = [(method, path, query) for method, path, query in self.calls
                          if path.startswith("/releases") and method != "GET"]
                self.assertEqual([
                    ("POST", "/releases", {}),
                    ("POST", "/releases/123/assets", {"name": ["asset.tar.gz"]}),
                ], writes)

    def test_changed_asset_inventory_stops_before_patch(self):
        changes = {
            "missing": lambda assets: assets.pop(),
            "extra": lambda assets: assets.append(dict(assets[0], id=99, name="extra")),
            "replaced": lambda assets: assets[0].update(id=99),
            "state": lambda assets: assets[0].update(state="starter"),
            "renamed": lambda assets: assets[0].update(name="renamed"),
            "size": lambda assets: assets[0].update(size=0),
            "digest": lambda assets: assets[0].update(digest="sha256:" + "0" * 64),
        }
        for name, change in changes.items():
            with self.subTest(change=name):
                self.calls.clear()
                self.listed_releases.clear()
                self.on_upload = lambda: change(self.draft["assets"])
                with self.assertRaisesRegex(PUBLISH.ReleaseError, "release 123.*assets"):
                    PUBLISH.publish()
                self.assertEqual([("GET", "/releases/123")] * 3,
                                 [(method, path) for method, path in self.release_calls() if path == "/releases/123"])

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

    def test_publication_with_changed_inventory_reports_already_public(self):
        changes = {
            "missing asset": lambda draft: draft["assets"].pop(),
            "extra asset": lambda draft: draft["assets"].append(dict(draft["assets"][0], id=99, name="extra")),
            "changed digest": lambda draft: draft["assets"][0].update(digest="sha256:" + "0" * 64),
            "missing inventory": lambda draft: draft.pop("assets"),
        }
        for name, change in changes.items():
            with self.subTest(change=name):
                self.calls.clear()
                self.listed_releases.clear()
                self.on_publish = change
                output = io.StringIO()
                with redirect_stdout(output), self.assertRaisesRegex(
                    PUBLISH.ReleaseError, "Release 123 is already public.*assets",
                ):
                    PUBLISH.publish()
                self.assertFalse(self.draft["draft"])
                self.assertNotIn(DRAFT["html_url"], output.getvalue())
                self.assertEqual(("PATCH", "/releases/123"), self.release_calls()[-1])
                self.assertNotIn(("DELETE", "/releases/123"), self.release_calls())

    def test_manual_dispatch_has_no_side_effects(self):
        with patch.dict(os.environ, {"GITHUB_EVENT_NAME": "workflow_dispatch"}):
            with self.assertRaisesRegex(PUBLISH.ReleaseError, "requires a push"):
                PUBLISH.publish()
        self.assertEqual([], self.calls)
