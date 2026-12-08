# Accounts, agents, and relay authorization

Local use needs no sign-in: indexing, routing, inboxes, hooks, MCP registration, the local stdio
MCP tools and explicit SSH peers all work signed out and offline. `everett login` is only for
Cloudflare relay and cross-device features, which verify the saved account online before each
operation. Releases up to 2.6.1 require it for every MCP tool call.
Cloudflare is the only hosted relay. See [two-device setup](cloudflare-native.md)
and the [relay threat model](relay-threat-model.md).

## Register local agents without an account

Install a supported harness CLI, then run:

```sh
everett onboard --yes --no-backfill
everett doctor
```

This applies default hooks and MCP registrations for detected agents, with backups.
It skips browser approval and older session cards. To inspect registration examples, run
`everett install-hooks` and `everett install-mcp` without `--apply`. These commands do not
change files, but can show agents that onboarding has not detected.

Default onboarding installs the Pi extension and registers Devin MCP when detected.
The Pi extension exposes Everett tools through Pi's `registerTool` API and binds the MCP bridge
to each session. Run `everett install-hooks --devin --apply` to add Devin's session-binding hooks.
For Hermes, use the [native plugin](../plugins/everett-hermes/README.md): when Hermes is detected,
onboarding prints its install and enable commands but does not run them. The separate
`everett install-mcp --hermes` command prints native-plugin install/enable instructions and a
separate manual stdio fallback; it does not edit Hermes configuration or support `--apply`. The
fallback entry has no session-ID override, so process detection can bind one unambiguous
interactive Hermes CLI session in its directory. An explicit `EVERETT_SESSION_ID` or
`HERMES_SESSION_ID` in the MCP server's environment binds that one session instead; it does not
provide the native plugin's per-session gateway binding, hooks, or commands. Choose one setup to
avoid duplicate registrations.
Restart the configured agents and run `everett ls`. An empty list means no sessions were
found in the look-back window. No sign-in is needed for local MCP tools.
Restart each MCP client and ask it to call `everett_ls`; a returned list, even empty,
verifies that the tool works. Then use `everett_whoami` to check caller identity.
A successful registration does not prove that a running agent has loaded the tools. When Hermes is
detected, `everett doctor` also inspects its active profile for the native plugin's installed and
enabled status and a duplicate manual `mcp_servers.everett` entry; it still cannot verify that a
running Hermes client loaded the tools.
A relay action that reports `account_required` needs `everett login`; local tools do not.

The wizard welcomes you with "Local setup needs no Everett account. Local MCP tools work signed
out; sign in only for Cloudflare relay." Choose "Choose setup path", then "Choose how to
connect". Press `l` to continue with local registration. When the wizard offers sign-in, Enter
starts device approval.

The local stdio server does not contact the account service for local tools, prompts or
resources. `everett_whoami` checks it to report `signed_out`, `verified` or `unverified`.
Cloudflare actions through MCP (`everett_agent_*`, and relay destinations or replies in
`everett_send`) verify online first. `everett_agent_relay` actions `diagnose` and `unpair` are
local. Hosted gateway requests use their separate owner/grant authorization through the scoped
worker, and a server started with `EVERETT_GATEWAY_*` variables still requires a verified
account for every request.

## Hosted Cloudflare native sign-in

The hosted relay at `https://relay.raitox.tech` accepts GitHub accounts into isolated relay
namespaces. Account identity stays `https://everett.raitox.tech` so existing owner keys,
tokens and queued messages keep working if the network hostname changes. Devices communicate
only within their account. Local setup and SSH peers remain account-free;
[custom deployments](../cloudflare/CLI-CONTRACT.md#configuration-and-rollout-boundary)
can restrict enrollment to an owner.

Cloudflare enrollment uses its own native API and credential, separate from cloud-agent OAuth grants. On a new installation, run `everett` normally: choose sign-in to open
`https://relay.raitox.tech/enroll` with this device's approval code. Continue with GitHub,
compare and approve the named device, and return to the terminal; verified approval
automatically opens agent selection. Successful wizard sign-in needs no additional login;
if you chose local setup or skipped sign-in with `--yes`, run `everett login` before using Cloudflare
relay features. Local tools already work.
Existing explicit account configuration is preserved, and authenticated normal launches
skip automatic onboarding. Use `everett onboard` to repeat setup. Cancelled approval can
be retried or followed by explicit local setup; headless bare runs print help.

The [2.1.0 release notes](https://github.com/raitoxlol/everett/releases/tag/v2.1.0)
record real public delivery and second-account isolation/revocation acceptance.
Production uses `EVERETT_ENROLLMENT=public`; self-hosted deployments can retain `owner`
(see [the rollout contract](../cloudflare/CLI-CONTRACT.md#configuration-and-rollout-boundary)).
For a custom deployment or an explicit repair:

```sh
everett login --provider cloudflare --issuer https://YOUR-EVERETT-ISSUER --base-url https://YOUR-RELAY --device laptop --open
everett whoami --provider cloudflare --json
```

The browser compares the full code and device name and approves the request. The CLI
polls, atomically saves the one-time native credential, then asks the server to verify
its immutable agent ID and owner. A pending request creates no membership. `--device`
is a display label. Approval never signs into Claude, Codex or another agent's provider.

| Action | Command / result |
| --- | --- |
| Start without waiting | `everett login --provider cloudflare --issuer https://YOUR-EVERETT-ISSUER --base-url https://YOUR-RELAY --no-wait` prints a public approval link/code. |
| Resume | Run `everett login --provider cloudflare` again; pending issuer and request are retained privately. |
| Cancel | Ctrl-C during waiting, or `everett login --provider cloudflare --cancel`. Approval racing cancellation is never claimed as cancelled. |
| Retry | Denied, expired and cancelled requests clear pending state; rerun login. `--force` requests a new approval. |
| Verify / sign out | `everett whoami --provider cloudflare` checks the server. `everett logout --provider cloudflare` removes the local credential only. |

For a configured installation, `[auth] provider = "cloudflare"` (environment
`EVERETT_AUTH_PROVIDER`) and `issuer` (`EVERETT_AUTH_ISSUER`) select identity.
`base_url` (`EVERETT_AUTH_BASE_URL`) selects the relay origin; if it is unset, a
configured `issuer` is still used as the connect URL. Fresh installs default to
`https://relay.raitox.tech` for connect and `https://everett.raitox.tech` for identity.
GitHub sign-in always starts and finishes on the identity issuer, including when
the browser opened the relay host, so the GitHub OAuth app keeps that single callback.
Peer pins accept every origin in `relay_aliases` (`EVERETT_AUTH_RELAY_ALIASES`) as the
same relay. When the setting is unset, the public issuer and `https://relay.raitox.tech`
are that list. An explicit list replaces it. Origins outside the list still have to match exactly.
Cloudflare is the default and only supported provider.
Successful native onboarding saves `provider = "cloudflare"`.
`cloudflare-auth.json` and `cloudflare-pending.json` live beneath the `.everett` directory
rooted by `EVERETT_HOME`/`HOME`, written atomically with mode 0600 in a private directory.
Neither native tokens nor device polling secrets appear in command output. Failed
verification, transient HTTP errors and failed revocation preserve saved credentials.
A lost one-time delivery needs a new enrollment; revoke its orphan on the owner page.
Native credentials expire after 30 days; there is no refresh endpoint.

`logout --provider cloudflare --revoke-device` requests server revocation and removes
the local credential only after confirmation. This requires registered relay keys;
revoke a never-registered credential through the owner approval page. Local sign-out
and remote revocation are distinct. The selected Cloudflare provider now supports
encrypted native relay operations and outbound inbox polling. Its private relay state
lives under `.everett/relay-cloudflare`. Retired keys and pins are never loaded. See
[connect two computers through Cloudflare](cloudflare-native.md) for exact commands and
verification boundaries. Dots/Grok client OAuth has its own consent/grant;
Hark compatibility remains unverified.


## Native MCP sign-in

Local MCP tools need no sign-in. For Cloudflare relay features, run `everett login` once with
the same Everett profile (`EVERETT_HOME` or `HOME`) used by your harnesses. They share the saved
credential. Everett verifies it with the configured service before each relay operation,
including in already-running `everett mcp` processes, so signing out, expiry or server
revocation takes effect on the next relay call while local tools keep working. A failed check
returns `account_unverified`; there is no local fallback for a relay request. Releases up to
2.6.1 require sign-in for every tool call.

The harness provides the conversation binding for its inbox. The account and device
reported by `everett_whoami` describe the sign-in, and each conversation retains its
own session ID. Hosted gateway clients authenticate through the gateway's configured
transport. See [gateway authentication](gateway.md).


## Private storage and revocation

Protect the local OS account: it holds the native bearer credential and unencrypted
device keys. Never paste credentials in chat, logs or commands. Local sign-out does
not revoke previously delivered plaintext or remote credentials. Revoke a device
through the owner page or `everett devices revoke DEVICE-ID`; use
`everett peer revoke SSH-DEVICE-ID` separately for SSH authorizations.
Cloudflare does not publish SSH addresses or propagate SSH revocations.
