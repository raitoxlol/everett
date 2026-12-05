# Releasing Everett

Everett is one Rust binary (`everett-rs/`). Release = a `vX.Y.Z` git tag; CI
builds everything else. Run these steps from `main` with a clean tree and an
authenticated GitHub CLI. The public repository is `raitoxlol/everett`; nothing
is published to PyPI.

Prepare the candidate and evidence locally before requesting authorization to
publish. A tag push starts public release automation. Treat a Worker deployment,
receiver installation/restart, Homebrew push, and announcement as separate
external actions. Follow [the rollout procedure](docs/cloudflare-rollout.md)
for service inventory, canary checks, and rollback.

## 1. Pick the version

The tag **must** match `everett-rs/Cargo.toml` (`version = "X.Y.Z"`); the release
job fails on a mismatch. Bump the version in `everett-rs/Cargo.toml`, refresh
`Cargo.lock` (`cargo check` does it), and update `CHANGELOG.md` (move the release
notes out of Unreleased). Commit as the version bump.

## 2. Verify before tagging

```bash
cd everett-rs
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
EVERETT_VERIFY_BINARY="$PWD/target/release/everett" cargo test --locked --test release_journey
```

Run this on both macOS and Linux. Keep logs with the exact source revision and
binary hash. The release checks use Python 3.12 for the plugin suites. From the
repository root, also run:

```sh
npm --prefix cloudflare ci
npm --prefix cloudflare run typecheck
npm --prefix cloudflare test
npm --prefix cloudflare run test:mixed-version
npm --prefix cloudflare run build:public
EVERETT_VERIFY_BINARY="$PWD/everett-rs/target/release/everett" python3 -m unittest discover -s scripts -p 'test_*.py' -v
python3 -m unittest discover -s plugins/everett-claude/tests -p 'test_*.py' -v
npm --prefix site ci && npm --prefix site test
node --test everett-rs/tests/omp_session_start.test.mjs everett-rs/tests/pi_session_start.test.mjs
```

Sanity-check the optimized binary with `--version` and `relay diagnose` in a
disposable home. The release journey exercises onboarding and doctor in an
isolated home, plus every advertised stdio MCP tool. It simulates harness resumes.
Actual provider pickup and a correlated reply require separate live acceptance.

## 3. Write RELEASE_NOTES.md

`RELEASE_NOTES.md` at the repo root becomes the GitHub release body. Summarize
user-facing changes and point at the CHANGELOG for the full list. In this
pinned install block, replace each `vX.Y.Z` with the candidate tag.

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/vX.Y.Z/install.sh -o everett-install.sh
EVERETT_VERSION=vX.Y.Z sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

The URL pins installer source; `EVERETT_VERSION` pins the downloaded binary.
The README's `main/install.sh` example instead uses rolling installer source
and defaults to the latest binary. Setting only the variable does not pin the
installer. Expect `everett X.Y.Z`; if another version appears, inspect `command -v everett`
before continuing. With a custom install directory, add that directory to PATH.

## 4. Protect, tag, and push

Before pushing the first release tag, configure **Settings → Rules → Rulesets →
New tag ruleset**. Set enforcement to **Active**, include `v*` with no
exclusions, and enable **Restrict updates** and **Restrict deletions**. Leave
the bypass list empty and leave **Restrict creations** off so maintainers can
create release tags. The REST API represents the pattern as `refs/tags/v*`.
[GitHub ruleset setup](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/creating-rulesets-for-a-repository)

If you configured the old repository Actions secret `RELEASE_RULESET_TOKEN`,
revoke its credential and delete the secret. The workflow uses its built-in
`GITHUB_TOKEN` for a read-only GitHub GraphQL query and for writing release
assets and metadata. The query reads tag rulesets that apply to this repository,
including inherited rulesets, and requires an explicit zero bypass count.
The publisher stops if it cannot verify protection. The tag ruleset above is
the only repository setting this verification requires.
[GitHub GraphQL rulesets](https://docs.github.com/en/graphql/reference/repos#repositoryruleset)

Keep the ruleset active and unchanged during publication. GitHub rejects
tag updates and deletions while the policy is active.

```bash
tag="v$(sed -n 's/^version = "\(.*\)"/\1/p' everett-rs/Cargo.toml | head -1)"
git tag -a "$tag" -m "Everett $tag"
git push origin main "refs/tags/$tag"
```

Push only the intended release tag. GitHub skips tag push events when a
single push contains more than three tags.
[GitHub push events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#push)

## 5. What CI then does

The [Rust release tags workflow](.github/workflows/release-tags.yml) takes its
queue slot before scheduling qualification jobs. GitHub keeps one active run
and up to 100 pending runs with `queue: max`. A full queue rejects further
runs. GitHub orders admitted runs by when they begin waiting, so push one tag
at a time if release order matters. PR and main CI still cancel superseded runs.
Manual Rust runs can qualify archives for inspection.
[GitHub Actions concurrency](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency)

The release queue and publisher checks apply to tag pushes whose target commit
contains this revision. A fresh tag pushed at an older commit can still run
the legacy publisher outside the queue. Manual runs are artifact-only on refs
containing this revision. A dispatch on an older tag or a rerun of an older
workflow can still use the legacy publisher. Use protected `main` or a tag
containing this revision for manual qualification. To retire the legacy
publisher across historical refs, move the current Rust workflow to a new
filename, update its tag caller, cancel outstanding legacy runs, and disable
the original `rust.yml` workflow in GitHub Actions. Keep it disabled to block
legacy tag pushes, dispatches, and reruns.
[GitHub workflow reruns](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs) · [Disabling a workflow](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/disable-and-enable-workflows)

The publisher verifies the ruleset and exact remote tag commit before creating
a draft and again after asset uploads. Immediately before each upload and
before publishing, it reads the release to check its ID, draft status, and
exact tag. The final read and the publish response must both show the confirmed
asset inventory, including each asset's ID, name, state, size, and SHA-256
digest. If GitHub confirms publication with a different inventory, the job
fails and reports the ID of the already-public release for inspection.

The publish request includes the verified tag and commit. GitHub ignores the
target commit when the tag already exists. The draft checks are separate API
requests from the uploads and publication. A concurrent release edit can
still affect an upload between its check and write. Release, asset, or ruleset
changes between the final checks and the publish request can still affect
publication. Avoid editing the draft, assets, or ruleset while the job is running.
[GitHub upload API](https://docs.github.com/en/rest/releases/assets?apiVersion=2026-03-10#upload-a-release-asset) · [GitHub release API](https://docs.github.com/en/rest/releases/releases?apiVersion=2026-03-10#update-a-release)

The publisher checks for a draft or published release for the tag before
creating a draft. Another publisher can still create a draft between the
check and the creation request. The publisher leaves its draft in place if an
upload or check fails or the publish response is ambiguous. Inspect the logged
release ID before rerunning. If GitHub doesn't confirm draft creation with an
ID, look for the logged tag on the repository's Releases page. Coordinate with
any other publisher before removing a confirmed leftover draft.

PR and main Rust checks and all Release journey checks keep their names,
including `test (ubuntu-latest)`, `Windows x64 release qualification`, and
`verify (ubuntu-latest)`. GitHub prefixes the Rust checks on a tag push with
the reusable workflow's caller job name.

- `cargo clippy --all-targets -- -D warnings` and `cargo test` on Linux + macOS.
- Waits for the reusable Cloudflare workflow's tests, typecheck, and public
  dry-run bundle before building tagged artifacts. A successful dry run does
  not deploy the Worker.
- Builds release binaries for `x86_64-apple-darwin`, `aarch64-apple-darwin`,
  `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, packages each as
  `everett-<target>.tar.gz` + `.sha256`.
- Runs the fixture-isolation, private-write, and mutation checks before packaging.
- Uses `scripts/package-release.sh TARGET BINARY OUTPUT_DIR` to create an archive
  and checksum. Each archive is extracted, checked for revision and clean-source
  provenance, and installed from an isolated download fixture on a matching host.
  Linux archives must contain statically linked binaries. The extracted binary
  runs the CLI/MCP journey, gateway and tunnel checks, and the Everett Local and
  Hermes plugin tests.
- Renders `dist/everett.rb` (Homebrew formula) via `scripts/render_formula.sh`.
- Renders one `everett-<target>.mcpb` bundle per archive and `dist/server.json`
  for the official MCP Registry via `scripts/render-mcpb.py`, then uploads everything to the `vX.Y.Z` GitHub release with the notes from
  `RELEASE_NOTES.md`.

Check all tagged workflows and required reviews before calling the release
verified. Re-download published archives, verify their checksums, and run the
downloaded native binaries through the release journey on macOS and Linux.

## 6. Homebrew tap

Update the tap with the rendered formula:

```bash
(
set -e
everett_tap="$(brew --repository raitoxlol/tap)"
gh release download vX.Y.Z --repo raitoxlol/everett --pattern everett.rb --dir "$everett_tap/Formula" --clobber
brew install raitoxlol/tap/everett && brew test raitoxlol/tap/everett
git -C "$everett_tap" commit -am "everett X.Y.Z (prebuilt binary)" && git -C "$everett_tap" push
)
```

The tap lags the tag by however long that step takes — `install.sh` does not.

## 7. MCP Registry

The release carries `server.json`, which points at that release's `.mcpb`
bundles with their SHA-256 digests. Publishing it is a separate, authenticated
step. `mcp-publisher login github` uses a device code, and the GitHub account
must be `raitoxlol` to publish under `io.github.raitoxlol/`:

```bash
gh release download vX.Y.Z --repo raitoxlol/everett --pattern server.json
mcp-publisher validate server.json
mcp-publisher login github
mcp-publisher publish
```

Get `mcp-publisher` from the
[registry releases](https://github.com/modelcontextprotocol/registry/releases).

## 8. Verify the install path

```bash
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/vX.Y.Z/install.sh -o everett-install.sh
EVERETT_VERSION=vX.Y.Z sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version   # should print X.Y.Z
brew tap raitoxlol/tap && brew install everett   # once the tap is updated
```

`install.sh` verifies the `.sha256` checksum; `EVERETT_VERSION=vX.Y.Z` pins a
release, `EVERETT_INSTALL_DIR` overrides `~/.local/bin`.
