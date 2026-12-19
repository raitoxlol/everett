# Everett 2.7.0

Everett 2.7.0 is a local-first reliability release. Its verified surface is local CLI/stdio MCP behavior, durable inbox delivery and correlated replies, offline diagnostics, and Worker fixture/mixed-version recovery. Hosted remote MCP deployment and live provider wake/pickup are included in source but remain outside the verified release surface.

## Proven local and inbox behavior

- **Signed-out local MCP.** Local stdio MCP tools and prompts work offline without `everett login`. Sign-in is still required for Cloudflare relay and cross-device operations, and failures are typed as `account_required` or `account_unverified` without queueing or sending anything.
- **Leaner MCP context.** Stdio MCP startup instructions and tool descriptions are shorter, and JSON text results are compact. Tool names, schema constraints, annotations and structured result data are unchanged.
- **Inbox fallback is explicit.** A ping with no live local path is kept in the recipient inbox instead of failing or pretending to wake the agent. Receipts report `fallback: "inbox"` and `pinged: false`; this proves durable queueing, not model pickup.
- **Safer setup and removal.** `everett uninstall` removes only Everett-owned hooks, MCP servers and extensions after a dry-run preview. Registration survives package-manager upgrades, Claude profiles honor `CLAUDE_CONFIG_DIR`, and installers print the next command to run.
- **Hermes approval boundary.** Hermes requires approval for non-inbox sends, broadcasts and retries, including reply and ping variants, while ordinary inbox delivery stays available.
- **Private reply storage.** Codex headless replies verify private temporary storage before launch, and shared-core locks prepare private memory directories before use.

## Included but not release-verified live

- **Hosted remote MCP.** The Worker implementation for account-scoped Streamable HTTP MCP is included, but it is not available merely because this binary is released. It still needs the `/mcp` OAuth resource in the Worker configuration, an `EVERETT_MCP_DEVICE_KEY` secret, deployment, an unauthenticated 401/metadata check, and a test-account `whoami` before clients should use it.
- **Live agent wake.** Claude Code, Codex TUI and Pi wake implementations are included and covered by fixture tests; ad hoc measurements exist for some paths. This release verification did not prove a fresh provider pickup and correlated reply across the supported agents. Codex reply measurement is incomplete, and T3 launch/control is not GA.
- **Hosted operations.** HostedAuth read/write reductions and relay mixed-version recovery are covered by local Worker tests. Production deployment state, Durable Object read volume, OAuth client onboarding, and live connector behavior remain separate operational checks.

## Verification boundary

The release checks use isolated homes, synthetic harness transcripts, local Worker fixtures and no live tenant or production session. In those checks, a delivered or pinged receipt means Everett's durable inbox or fixture transport accepted the message; it does not mean a real model answered. Treat live wake and hosted MCP as unproven until their separate acceptance checks pass.

## Install

On macOS or Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.7.0/install.sh -o everett-install.sh
EVERETT_VERSION=v2.7.0 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

On Windows x64, download `everett-x86_64-pc-windows-msvc.zip` and its matching `.sha256` file from this release. Use the [Windows setup instructions](https://github.com/raitoxlol/everett/blob/v2.7.0/README.md#windows-x64) to install and register Everett.

See the [full changelog](https://github.com/raitoxlol/everett/blob/main/CHANGELOG.md#270-2026-12-14).
