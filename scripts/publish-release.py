#!/usr/bin/env python3
"""Publish the qualified Rust assets for a protected GitHub release tag."""

import hashlib
import json
import os
import subprocess
import sys
from itertools import count
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode
from urllib.request import Request, urlopen


RULESET_SETUP = (
    "Cannot verify release tag protection. In Settings > Rules > Rulesets, configure an active tag "
    "ruleset targeting v* with Restrict updates, Restrict deletions, no exclusions, and no bypass actors. "
    "See RELEASING.md."
)

RULESET_QUERY = """
query($owner: String!, $name: String!, $after: String) {
  repository(owner: $owner, name: $name) {
    rulesets(first: 25, after: $after, includeParents: true, targets: [TAG]) {
      pageInfo { hasNextPage endCursor }
      nodes {
        databaseId target enforcement
        conditions { refName { include exclude } }
        bypassActors(first: 1) { totalCount }
        rules(first: 100) {
          nodes {
            type
            parameters { ... on UpdateParameters { updateAllowsFetchAndMerge } }
          }
        }
      }
    }
  }
}
"""


class ReleaseError(RuntimeError):
    pass


def request(url, token, method="GET", *, status=200, payload=None, asset=None):
    headers = {"Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2026-03-10"}
    data = None
    if payload is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(payload).encode()
    if asset is not None:
        url += "?" + urlencode({"name": asset.name})
        headers["Content-Type"] = "application/octet-stream"
        headers["Content-Length"] = str(asset.stat().st_size)
        data = asset.open("rb")
    try:
        req = Request(url, method=method, headers=headers, data=data)
        req.add_unredirected_header("Authorization", f"Bearer {token}")
        with urlopen(req, timeout=120) as response:
            if response.status != status:
                raise ReleaseError(f"Unexpected HTTP {response.status} for {method} {req.full_url}")
            return json.load(response)
    except HTTPError as error:
        error.close()
        raise
    finally:
        if asset is not None:
            data.close()


def require_tag_commit(ref, sha):
    advertised = subprocess.check_output(
        ["git", "ls-remote", "--tags", "origin", ref, f"{ref}^{{}}"], text=True, timeout=60,
    )
    refs = {}
    for line in advertised.splitlines():
        oid, name = line.split("\t", 1)
        refs[name] = oid
    if ref not in refs or refs.get(f"{ref}^{{}}", refs[ref]) != sha:
        raise ReleaseError(f"Remote tag {ref} no longer resolves to {sha}")


def locks_release_tags(ruleset):
    condition = (ruleset.get("conditions") or {}).get("refName") or {}
    bypass_count = (ruleset.get("bypassActors") or {}).get("totalCount")
    # Accept only patterns we can prove cover every flat release tag.
    if not (
        ruleset.get("target") == "TAG"
        and ruleset.get("enforcement") == "ACTIVE"
        and type(bypass_count) is int and bypass_count == 0
        and condition.get("exclude") == []
        and {"refs/tags/v*", "~ALL"}.intersection(condition.get("include", []))
    ):
        return False
    rules = {rule["type"]: rule.get("parameters") or {} for rule in ruleset["rules"]["nodes"]}
    return (
        "UPDATE" in rules and "DELETION" in rules
        and rules["UPDATE"].get("updateAllowsFetchAndMerge") is False
    )


def require_tag_ruleset(graphql, repo, token):
    owner, name = repo.split("/", 1)
    after = None
    try:
        while True:
            result = request(graphql, token, "POST", payload={
                "query": RULESET_QUERY,
                "variables": {"owner": owner, "name": name, "after": after},
            })
            if result.get("errors"):
                raise ReleaseError(f"{RULESET_SETUP} GitHub GraphQL returned errors: {result['errors']}")
            rulesets = result["data"]["repository"]["rulesets"]
            for ruleset in rulesets["nodes"]:
                if locks_release_tags(ruleset):
                    print(f"Verified release tag protection from ruleset {ruleset['databaseId']}", flush=True)
                    return
            page = rulesets["pageInfo"]
            if not page["hasNextPage"]:
                break
            if not page["endCursor"] or page["endCursor"] == after:
                raise ReleaseError(f"{RULESET_SETUP} Invalid ruleset page cursor")
            after = page["endCursor"]
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        raise ReleaseError(f"{RULESET_SETUP} Ruleset query failed: {error}") from error
    raise ReleaseError(RULESET_SETUP)


def asset_details(asset):
    return tuple(asset.get(field) for field in ("id", "name", "state", "size", "digest"))


def assets_match(release, expected_assets):
    assets = release.get("assets")
    if not isinstance(assets, list) or len(assets) != len(expected_assets):
        return False
    try:
        return {asset_details(asset) for asset in assets} == expected_assets
    except (AttributeError, TypeError):
        return False


def require_draft(draft_url, token, draft_id, tag):
    current = request(draft_url, token)
    if current.get("id") != draft_id or current.get("draft") is not True or current.get("tag_name") != tag:
        raise ReleaseError(f"Expected a draft for {tag}")
    return current


def require_no_release(releases, tag, token):
    try:
        existing = request(f"{releases}/tags/{quote(tag, safe='')}", token)
    except HTTPError as error:
        if error.code != 404:
            raise
    else:
        raise ReleaseError(f"A release already exists for {tag} (ID {existing['id']}); inspect it before rerunning")

    # The tag lookup sees published releases. The authenticated list also includes drafts.
    page_size = 100
    for page in count(1):
        listed = request(f"{releases}?per_page={page_size}&page={page}", token)
        if not isinstance(listed, list):
            raise ReleaseError("GitHub did not return a release list")
        for release in listed:
            if release["tag_name"] == tag:
                raise ReleaseError(f"A release already exists for {tag} (ID {release['id']}); inspect it before rerunning")
        if len(listed) < page_size:
            return


def publish():
    tag = os.environ["GITHUB_REF_NAME"]
    ref = os.environ["GITHUB_REF"]
    sha = os.environ["GITHUB_SHA"]
    if (os.environ["GITHUB_EVENT_NAME"] != "push" or not tag.startswith("v")
            or "/" in tag or ref != f"refs/tags/{tag}"):
        raise ReleaseError("Publication requires a push of a flat v* tag")

    repo = os.environ["GITHUB_REPOSITORY"]
    api = f"{os.environ['GITHUB_API_URL']}/repos/{repo}"
    graphql = os.environ["GITHUB_GRAPHQL_URL"]
    token = os.environ["GH_TOKEN"]

    require_tag_ruleset(graphql, repo, token)
    require_tag_commit(ref, sha)

    releases = f"{api}/releases"
    require_no_release(releases, tag, token)

    payload = {
        "tag_name": tag, "target_commitish": sha, "draft": True,
        "name": f"Everett {tag[1:]}", "body": Path("RELEASE_NOTES.md").read_text(encoding="utf-8"),
    }
    try:
        draft = request(releases, token, "POST", status=201, payload=payload)
        draft_id = draft.get("id")
        if type(draft_id) is not int or draft_id <= 0 or draft.get("draft") is not True or draft.get("tag_name") != tag:
            raise ReleaseError("GitHub did not return the ID of the requested new draft")
    except Exception as error:
        raise ReleaseError(
            f"Draft creation may have succeeded for {tag}. Inspect that tag on the repository's Releases page "
            f"before rerunning. {error}"
        ) from error
    draft_url = f"{releases}/{draft_id}"
    print(f"Created release draft {draft_id} for {tag}", flush=True)

    try:
        upload_url = draft["upload_url"].removesuffix("{?name,label}")
        if upload_url.lower() != f"https://uploads.github.com/repos/{repo}/releases/{draft_id}/assets".lower():
            raise ReleaseError(f"Unexpected upload URL for draft {draft_id}")
        assets = sorted(Path("dist").iterdir())
        if not assets:
            raise ReleaseError("No release assets to upload")
        expected_assets = set()
        for asset in assets:
            digest = hashlib.sha256()
            with asset.open("rb") as data:
                for chunk in iter(lambda: data.read(1024 * 1024), b""):
                    digest.update(chunk)
            require_draft(draft_url, token, draft_id, tag)
            uploaded = request(upload_url, token, "POST", status=201, asset=asset)
            asset_id = uploaded.get("id")
            expected = (asset_id, asset.name, "uploaded", asset.stat().st_size, f"sha256:{digest.hexdigest()}")
            if type(asset_id) is not int or asset_id <= 0 or asset_details(uploaded) != expected:
                raise ReleaseError(f"GitHub did not confirm the upload of {asset.name}")
            expected_assets.add(expected)

        require_tag_ruleset(graphql, repo, token)
        require_tag_commit(ref, sha)
        current = require_draft(draft_url, token, draft_id, tag)
        if not assets_match(current, expected_assets):
            raise ReleaseError("Draft assets no longer match the confirmed uploads")
    except Exception as error:
        raise ReleaseError(f"Inspect release {draft_id} before rerunning. {error}") from error

    try:
        published = request(draft_url, token, "PATCH", payload={
            "draft": False, "tag_name": tag, "target_commitish": sha,
        })
        if published.get("id") != draft_id or published.get("draft") is not False or published.get("tag_name") != tag:
            raise ReleaseError("GitHub did not confirm publication")
    except Exception as error:
        raise ReleaseError(f"Inspect release {draft_id} before rerunning. Publication may have succeeded: {error}") from error
    if not assets_match(published, expected_assets):
        raise ReleaseError(
            f"Release {draft_id} is already public and its assets differ from the confirmed uploads. "
            "Inspect it before rerunning."
        )
    print(published["html_url"])


if __name__ == "__main__":
    try:
        publish()
    except (ReleaseError, OSError, URLError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
