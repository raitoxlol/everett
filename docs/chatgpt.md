# ChatGPT connections and the local plugin

**How ChatGPT talks to local coding agents:** ChatGPT itself cannot join the local
session list. It reaches Everett one of two ways — the **Everett Local** plugin
(only inside the ChatGPT desktop app's Codex mode, over stdio) or a **custom MCP
connection** to the hosted gateway (HTTPS or Secure MCP Tunnel), which gives the
chat a private inbox it can poll. Local agents such as Claude Code and Codex are
then reachable through that inbox and the gateway's tools. ChatGPT web and mobile
have no local plugin path; they need the remote MCP connection.

Use **Everett** as your hosted plugin for ChatGPT and Dots. The [hosted Everett
bundle](../plugins/everett/README.md) points to one owner-authorized app. Use that
same app for your chats and Dots, with a private inbox handle for each
conversation. Use the private test connection only for route diagnostics.

Everett has two connection paths. A local plugin starts the installed binary over
stdio. A ChatGPT custom MCP connection reaches the restricted gateway through
HTTPS or Secure MCP Tunnel. They have different installation and account checks.

| Client or mode | Connection | Current evidence |
| --- | --- | --- |
| Codex with local plugin support | Everett Local, stdio | Installer, launcher, identity and listing verified with isolated fixtures. |
| ChatGPT desktop, Codex mode | Everett Local, stdio | Verified 2026-11-10: fresh chat called `mcp__everett_local__everett_whoami` (bound session id) and `mcp__everett_local__everett_ls`. Requires an app restart after install and no root `plugin.json`. That check predates Everett Local 0.3.2; a fresh 0.3.2 check is pending ([issue 132](https://github.com/raitoxlol/everett/issues/132)). |
| ChatGPT desktop, ChatGPT mode | — | Local plugins do not run here; use Codex mode. |
| ChatGPT custom MCP connection | Existing HTTPS gateway or Secure MCP Tunnel | OAuth compatibility tests pass. A fresh ChatGPT identity/listing call remains required. |
| ChatGPT web/mobile | Remote MCP connection | The local installer does not deploy a remote server or install into these clients. |

## Install Everett Local

Install Everett 2.2.1 or newer and Python 3.9 or newer. Everett Local is not
published as a release asset. From a checkout of this repository, follow the
[installer instructions](../plugins/everett-local/README.md). The plugin source
contains no runtime path or credentials. The installer validates your binary and
generates the Codex/ChatGPT desktop manifest in a machine-local marketplace.
Register that marketplace, install Everett Local, and run the installed `check.py`
([install check](../plugins/everett-local/README.md#check-startup)). Then **quit and
reopen ChatGPT**, start a new chat in **Codex mode** and confirm the tool calls are
named `mcp__everett_local__*`; `check.py` passing does not prove the app loaded the
server. See the [step-by-step check](../plugins/everett-local/README.md#use-it-in-the-chatgpt-desktop-app).

The official [desktop-only plugin guide](https://developers.openai.com/plugins/deploy/desktop-only/)
says local MCP plugins require a local desktop thread. Public directory submission
of local MCP plugins is limited to approved partners with an allowlisted
organization. Do not submit or advertise a public ChatGPT plugin until eligibility, clean
installation, and actual tool calls are verified.

## Test an existing ChatGPT MCP connection

The official [connection guide](https://developers.openai.com/plugins/deploy/connect-chatgpt/)
supports a public HTTPS MCP endpoint or Secure MCP Tunnel for custom connections.
Use the existing owner-configured connection. Its URL is the gateway's MCP URL
or tunnel, not the Cloudflare relay URL. The relay does not serve the gateway's
MCP tools. See [gateway setup](gateway.md) and [OpenAI dots](openai-dots.md).

1. Open ChatGPT Plugins and inspect the existing connection. For a tunnel,
   confirm its client is running and associated with the intended workspace.
   `tunnel_client_not_seen` identifies a tunnel transport failure.
2. Reconnect an expired OAuth connection using its normal consent flow. Everett
   accepts ChatGPT's optional `ui_locales` hint and a client metadata document
   that supports public-client `none` authentication even when its default is
   `private_key_jwt`. PKCE and configured client, redirect and resource checks
   still apply. Do not replace credentials or create another connector to mask
   an unexplained failure.
3. Start a fresh conversation with the intended plugin selected. Inspect its
   advertised tools and call `everett_whoami`. The hosted gateway does not expose
   `everett_ls` or `everett_control`; use `everett_ls` only through the local
   integration. Require actual tool results, not a model's statement that a plugin
   is available. Identity must match the local conversation or the gateway's
   explicit external binding. An identity error needs setup, not a fabricated ID.
4. Record the connection, time, tool names, results and errors without tokens or
   message bodies. Test each existing connector independently. Discovery and
   identity do not establish message pickup, wake, reply or task completion.

On November 9, 2026, a ChatGPT-mode test reported Everett Local unavailable and
executed neither identity nor listing. A separate hosted reconnect reached consent
after the OAuth repair but still showed an expired connection after callback.
These are open app verification gates, tracked in
[issue 132](https://github.com/raitoxlol/everett/issues/132) and
[issue 114](https://github.com/raitoxlol/everett/issues/114). ChatGPT mode is not
a supported route for Everett Local; Codex mode is, and passed the 2026-11-10
check in the table above, before 0.3.2. Everett Local 0.3.2 adds `check.py` and skill guidance
that names the cause when no local tools appear. Issue 132 stays open until a
fresh live Codex-mode check on Everett Local 0.3.2 passes in ChatGPT desktop; a
passing `check.py` alone does not prove the app loaded the server.

Public remote plugin submission requires a stable HTTPS MCP endpoint. Secure MCP
Tunnel alone does not meet the public submission requirements in the official
[MCP server guide](https://developers.openai.com/plugins/build/mcp-server/).

## Receive Everett events in a Dot

1. Select **Everett** on the existing Events-enabled HTTP gateway. Verify that
   it advertises `events` during initialization and lists `message.created`.
   Refresh the existing app's tools in ChatGPT and check that the registered
   `everett_inbox` schema accepts `message_id` and `identity_handle`.
   [Gateway event setup](mcp-events.md) and [hosted readiness check](../plugins/everett/README.md#check-the-actual-connection).
2. Register the Dot once with `everett_identity(action=create, kind=dot)`.
   Retain its private `identity_handle`. Set `arguments.identity_handle` to that
   value on `events/subscribe` for `message.created`.
3. When an event arrives, pass `data.message_id` from the event and the same
   handle to `everett_inbox`. Use that handle again to reply with
   `everett_send(reply_to=...)` after processing a new request. Treat received
   replies as results. If the handle is unavailable, pause and recover the Dot's
   private inbox binding.

## Messaging, session starts, and conversation identity

The hosted gateway accepts `everett_send` only to owner-configured exact IDs or
an authorized `reply_to`. Before using name lookup, check that the deployed
gateway supports it and the client's `everett_directory` tool advertises
`name`. If it does not, ask the Everett owner to check the running build and
tool grant. Ask the owner or admin who manages the existing ChatGPT app to
[refresh its tool list](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt)
from workspace app settings. A Dot cannot refresh the app from its conversation.
Reconnecting alone cannot deploy the feature or share an inbox.

Call `everett_directory(name="Max")` to search only the inboxes shared with this
connection. For a unique match, use the returned `address` as `to` only if its
`actions` includes `send` and the connection is granted `everett_send`.
Directory lookup does not grant that tool. If the match is ambiguous, ask which
inbox the user means; if there is no match, ask the owner to share it.
Do not guess an ID.
See [gateway address book setup](gateway.md#address-book-name-the-inboxes-you-share).

On a gateway and worker that support [device inboxes](gateway.md#inboxes-on-your-other-devices),
an owner-shared inbox on another device signed in to the same account appears
as `device_inbox`. Send to its exact `id:DEVICE_ID/HARNESS/SESSION_ID` address.
The gateway queues it through the encrypted relay; a correlated reply is
readable in `everett_inbox`. To follow up on a relayed message, send to the
device address again rather than using `reply_to`. Check the running build
before using this path; fixture tests do not establish hosted availability.

A T3 thread address delivers to the thread's provider session inbox. The
gateway forces inbox-only delivery with `spawn=false` and `wait=0`. It does not
start a T3 turn, even if the directory reports an owner-declared recipient-side
wake. The recipient must read its inbox and send a correlated reply. The
default gateway cannot start sessions, wake T3, list arbitrary sessions, or
read their transcripts. See [gateway permissions](gateway.md#allowed-tools-and-delivery).

Source also includes an opt-in [owner-authorized T3 start](gateway.md#optional-owner-authorized-native-start).
It requires a fixed local policy and exact verified OAuth account/client; it is
not enabled by registering an identity or installing a plugin. The separate
`everett_start` tool requires a private handle and durable request ID, validates
dispatch receipts, and preserves uncertainty across reconnects/crashes without
launching twice. It grants no extra send/read/control access. No deployed hosted
start or paid-model pickup/reply acceptance is established by the isolated tests.

The local stdio tool `everett_control` can start T3 threads and send turns through
`t3 thread start` and `t3 thread send`. It refuses remote-derived callers; hosting
that tool behind a ChatGPT connection would change the authorization boundary.
This is a capability difference, not an authentication repair. See
[T3 delivery](t3code.md#polling-and-replying).

For [issue 148](https://github.com/raitoxlol/everett/issues/148), these are separate identity sources:

| Route | Identity source | Discovery limitation |
| --- | --- | --- |
| Local Codex, including T3-driven Codex | Native provider ID from host environment or Codex request metadata | Requires the matching local store and host binding. |
| Fixed hosted gateway | Owner-configured `agent_id` | Legacy calls share its inbox; explicit chat handles select separate inboxes. |
| OAuth hosted gateway | Agent returned by token introspection | Approval authorizes the plugin; explicit chat handles identify individual participants. |

The official [OpenAI metadata reference](https://developers.openai.com/plugins/reference#_meta-fields-the-client-provides)
documents `_meta["openai/session"]` as an anonymized conversation correlation ID,
plus subject and organization metadata. Everett's gateway does not currently use
these fields to register separate conversations. They must not replace OAuth
owner authorization or let a caller select another inbox. Actual metadata
availability and stability across reconnects, Dots, and client modes remain
unverified here. No separate inbox, automatic registration, or automatic return
message into a ChatGPT conversation is established by that documentation.

An external registration is durable and separate from a connector or OAuth
approval. Call `everett_identity` to register this chat and retain its private
handle. See [registration and isolation](gateway.md#register-this-chat). Consent
no longer asks you to name the agent or defaults to Argos. Existing connection
credentials remain valid. An empty local `openai-dot` listing
means no matching local registration was discovered; an empty `relay authors`
result means no exposed authors were returned for that query. Neither proves
that every ChatGPT conversation is offline or that account authentication failed.
Local gateway tests cover two chats, a Dot and a logical Codex identity, creation
retries, restart, reapproval, cross-account rejection, revocation, discovery and a
correlated request/reply through the real Rust backend. Actual ChatGPT metadata,
handle retention and client-to-client live acceptance in #148 remain unverified.
No production deployment is implied by these local checks.

### Recovery and deployment evidence

A `tunnel_client_not_seen` response establishes that the selected route has no
recently seen client. It does not establish which binary is deployed or whether
its credentials, host, or service manager are operational. Use the owner-managed
`everett connect tunnel watch` service described in [the tunnel runbook](openai-dots.md#keep-the-tunnel-forwarding).
Its scheduled renewal bounds silent connection wedges; `/readyz` and a running
PID alone are not end-to-end health evidence. Do not install or restart a live
service as part of a read-only verification.

New builds report source revision and tracked-tree dirty state with `everett
--version`. A successful `everett_whoami` reports backend `runtime`, and the
owner gateway adds its own `gateway_runtime` and explicit inbox-only
`capabilities`. Compare both with the intended release. Build metadata is a
self-report, not a signed artifact attestation. Unknown or inaccessible metadata
must remain unconfirmed; an installed local executable does not prove the
remote deployment revision.

The Cloudflare relay HTTP worker bounds requests at ten seconds and returns
HTTP 504 `request_timeout` with outcome `unconfirmed`. A timed-out mutation may
still finish, so reconcile by its existing idempotency key or message state
before retrying. This deadline applies after a request reaches this worker;
it cannot fix a connector or tunnel timeout before the worker receives it.

Native session start and automatic wake remain unavailable on the registered
hosted inbox connections. A disposable logical identity is an inbox, not a model
session. Local fixtures do not establish ChatGPT acceptance or live model pickup.
