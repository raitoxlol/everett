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

`RELEASE_NOTES.md` at the repo root becomes the GitHub release body
(`gh release create --notes-file`). Summarize user-facing changes; point at the
CHANGELOG for the full list. Include this pinned install block, replacing every
`vX.Y.Z` with the candidate tag:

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

## 4. Tag and push

```bash
git tag -a "v$(sed -n 's/^version = \"\(.*\)\"/\1/p' everett-rs/Cargo.toml | head -1)" -m "Everett vX.Y.Z"
git push origin main --follow-tags
```

## 5. What CI then does (`.github/workflows/rust.yml`)

Only a `v*` tag push can publish a release. The manual Rust workflow can
build and qualify the same archives for inspection. Rust tag pushes share a
workflow-wide concurrency group. GitHub keeps the active run and one pending
run. A later arrival can replace the pending run even for a different tag.
GitHub orders runs by arrival at the group, which can differ from push order.
Push release tags one at a time and wait for each Rust workflow to finish.
[GitHub Actions concurrency](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency)

CI uploads the assets to a draft, then verifies that the exact remote tag still
resolves to the workflow commit before making the draft public. This catches a
tag move during the build or upload. The Git ref check and publication use
separate requests, so leave the tag in place through publication. If an
interrupted upload leaves a draft, remove that draft before rerunning the
workflow.

The Rust binary and Release journey jobs retain their existing check names,
including `test (ubuntu-latest)`, `Windows x64 release qualification`, and
`verify (ubuntu-latest)`.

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
- Renders `dist/everett.rb` (Homebrew formula) via `scripts/render_formula.sh`
  and uploads everything to the `vX.Y.Z` GitHub release with the notes from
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

## 7. Verify the install path

```bash
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/vX.Y.Z/install.sh -o everett-install.sh
EVERETT_VERSION=vX.Y.Z sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version   # should print X.Y.Z
brew tap raitoxlol/tap && brew install everett   # once the tap is updated
```

`install.sh` verifies the `.sha256` checksum; `EVERETT_VERSION=vX.Y.Z` pins a
release, `EVERETT_INSTALL_DIR` overrides `~/.local/bin`.
