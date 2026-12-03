#!/usr/bin/env python3
"""Publish the qualified Rust assets for a protected GitHub release tag."""

import json
import os
import subprocess
import sys
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode
from urllib.request import Request, urlopen


RULESET_SETUP = (
    "Cannot verify release tag protection. In Settings > Rules > Rulesets, configure an active tag "
    "ruleset targeting v* with Restrict updates, Restrict deletions, no exclusions, and no bypass actors. "
    "Set the RELEASE_RULESET_TOKEN Actions secret to a credential with write access to the ruleset "
    "so GitHub returns bypass_actors. See RELEASING.md."
)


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
            return None if status == 204 else json.load(response)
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
    condition = (ruleset.get("conditions") or {}).get("ref_name") or {}
    # Accept only patterns we can prove cover every flat release tag.
    if not (
        ruleset.get("target") == "tag"
        and ruleset.get("enforcement") == "active"
        and ruleset.get("bypass_actors") == []
        and not condition.get("exclude")
        and {"refs/tags/v*", "~ALL"}.intersection(condition.get("include", []))
    ):
        return False
    rules = {rule["type"]: rule.get("parameters") or {} for rule in ruleset.get("rules", [])}
    return (
        "update" in rules and "deletion" in rules
        and not rules["update"].get("update_allows_fetch_and_merge")
    )


def require_tag_ruleset(api, token):
    page = 1
    while True:
        try:
            rulesets = request(f"{api}/rulesets?includes_parents=true&targets=tag&per_page=100&page={page}", token)
        except (OSError, URLError) as error:
            raise ReleaseError(f"{RULESET_SETUP} Ruleset list request failed: {error}") from error
        for summary in rulesets:
            ruleset_id = int(summary["id"])
            try:
                ruleset = request(f"{api}/rulesets/{ruleset_id}?includes_parents=true", token)
            except HTTPError as error:
                if error.code in (403, 404):
                    continue
                raise ReleaseError(f"{RULESET_SETUP} Ruleset {ruleset_id} request failed: {error}") from error
            if locks_release_tags(ruleset):
                print(f"Verified release tag protection from ruleset {ruleset_id}", flush=True)
                return
        if len(rulesets) < 100:
            break
        page += 1
    raise ReleaseError(RULESET_SETUP)


def publish():
    tag = os.environ["GITHUB_REF_NAME"]
    ref = os.environ["GITHUB_REF"]
    sha = os.environ["GITHUB_SHA"]
    if (os.environ["GITHUB_EVENT_NAME"] != "push" or not tag.startswith("v")
            or "/" in tag or ref != f"refs/tags/{tag}"):
        raise ReleaseError("Publication requires a push of a flat v* tag")

    repo = os.environ["GITHUB_REPOSITORY"]
    api = f"{os.environ['GITHUB_API_URL']}/repos/{repo}"
    token = os.environ["GH_TOKEN"]
    ruleset_token = os.environ.get("RELEASE_RULESET_TOKEN") or token

    require_tag_ruleset(api, ruleset_token)
    require_tag_commit(ref, sha)

    releases = f"{api}/releases"
    try:
        existing = request(f"{releases}/tags/{quote(tag, safe='')}", token)
    except HTTPError as error:
        if error.code != 404:
            raise
    else:
        raise ReleaseError(f"A release already exists for {tag} (ID {existing['id']}); inspect it before rerunning")

    draft = request(releases, token, "POST", status=201, payload={
        "tag_name": tag, "target_commitish": sha, "draft": True,
        "name": f"Everett {tag[1:]}", "body": Path("RELEASE_NOTES.md").read_text(encoding="utf-8"),
    })
    draft_id = draft["id"]
    if type(draft_id) is not int or draft_id <= 0 or draft.get("draft") is not True or draft.get("tag_name") != tag:
        raise ReleaseError("GitHub did not return the ID of the requested new draft")
    draft_url = f"{releases}/{draft_id}"
    print(f"Created release draft {draft_id} for {tag}", flush=True)

    try:
        upload_url = draft["upload_url"].removesuffix("{?name,label}")
        if upload_url.lower() != f"https://uploads.github.com/repos/{repo}/releases/{draft_id}/assets".lower():
            raise ReleaseError(f"Unexpected upload URL for draft {draft_id}")
        assets = sorted(Path("dist").iterdir())
        if not assets:
            raise ReleaseError("No release assets to upload")
        for asset in assets:
            uploaded = request(upload_url, token, "POST", status=201, asset=asset)
            if uploaded.get("state") != "uploaded":
                raise ReleaseError(f"GitHub did not confirm the upload of {asset.name}")

        require_tag_ruleset(api, ruleset_token)
        require_tag_commit(ref, sha)
    except Exception:
        # No publish request has been sent. Delete only this draft, if it is still a draft.
        try:
            current = request(draft_url, token)
            if current.get("id") == draft_id and current.get("draft") is True and current.get("tag_name") == tag:
                request(draft_url, token, "DELETE", status=204)
        except Exception as error:
            print(f"Could not confirm cleanup of release draft {draft_id}: {error}", file=sys.stderr)
        raise

    try:
        published = request(draft_url, token, "PATCH", payload={"draft": False})
        if published.get("draft") is not False or published.get("tag_name") != tag:
            raise ReleaseError("GitHub did not confirm publication")
    except Exception as error:
        raise ReleaseError(f"Inspect release {draft_id} before rerunning. Publication may have succeeded: {error}") from error
    print(published["html_url"])


if __name__ == "__main__":
    try:
        publish()
    except (ReleaseError, OSError, URLError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
