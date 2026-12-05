# Owner-bound Rust MCP gateway

The native `everett gateway` command lets an existing cloud agent call Everett's
scoped tools. The official Rust MCP SDK is compiled into the binary.
The gateway does not
create an OpenAI or xAI model instance.
An optional owner grant can dispatch a native T3 run through an existing local
T3 server. This is separate from the default inbox-only permissions.

Build the native binary from this branch:

```sh
cargo build --locked --manifest-path everett-rs/Cargo.toml
everett-rs/target/debug/everett gateway --help
```

Use an installed Rust Everett binary that supports `gateway`. If `backend_command`
is omitted, the gateway starts its built-in worker in the same binary. Existing
`backend_command` entries may also specify an Everett executable followed by
`mcp`, including through a launcher. If the Everett child supports scoped calls,
the gateway detects that during initialization and uses the same stdio connection
for those calls. Older Everett and custom backends continue to use their MCP
tools. Upgrade the gateway
before a separately installed Everett backend so it can recognize scoped worker
support. The owner controls the absolute executable path and arguments.

## One process, fixed access grants

Create a local, owner-controlled JSON configuration. Replace these example paths
and destination IDs with absolute paths and complete authorized session IDs:

```json
{
  "agent_id": "ext-dot-wright",
  "harness": "openai-dot",
  "cwd": "/absolute/path/to/everett",
  "project": "everett",
  "destinations": ["ext-grok-wright"],
  "allow_shared_core": true,
  "backend_command": ["/absolute/path/to/rust/everett", "mcp"],
  "max_workers": 2,
  "timeout": 20,
  "allowed_hosts": ["127.0.0.1:8788"],
  "allowed_origins": []
}
```

Keep the configuration and executable writable only by the trusted local owner.
A suggested path is `~/.config/everett/dot.json`. `agent_id` must be the same
string as `everett external add --id` for that binding.
`agent_id` must match `[A-Za-z0-9_-]{1,100}` and cannot be `human` or `live`
(case-insensitive). Use `openai-dot`, `grok-bot`, or `devin-bot` for `harness`.
The fixed project slug is lowercase, begins with a letter or digit,
and contains only letters, digits, `_`, or `-`, up to 64 characters.
Destinations are exact, complete IDs, not titles, folder names, or prefixes.

### Address book: name the inboxes you share

`destinations` is the grant. Optional `contacts` give those inboxes human names
so a client can find "Max" without being handed an ID:

```json
{
  "destinations": ["hermes-max-inbox", "ext-grok-wright"],
  "contacts": {
    "hermes-max-inbox": {"name": "Max", "wakes": true},
    "ext-grok-wright": {"name": "Grok"}
  }
}
```

Every `contacts` key must already be in `destinations`; the gateway refuses to
start otherwise, so naming an inbox never shares it. `name` is 1-100 characters.
Set `wakes: true` only when you have set up a recipient-side wake for that inbox
(for example a Hermes webhook bridge or `live_wake`); the gateway itself only
queues. Without a contact, a Hermes session is named by its profile when it has
a non-default one, otherwise by its title or card.

### Inboxes on your other devices

A destination can also be an inbox on another device signed in to the same
Everett account, written `id:DEVICE_ID/HARNESS/SESSION_ID`:

```json
{
  "destinations": ["id:agent-0123abcd/hermes/hermes-max-inbox"],
  "contacts": {
    "id:agent-0123abcd/hermes/hermes-max-inbox": {"name": "Max", "wakes": true}
  }
}
```

Use the device ID that `everett relay whoami` prints on the receiving device
(`deviceId`). Device names are refused because a rename could point the grant
at a different device. An inbox that is not in `destinations` is refused before
any relay call.

Use the built-in worker or a separately installed Everett backend that supports
scoped device sends. Legacy or custom backends do not support this send path,
even if the gateway lists a `device_inbox` in the directory. Those backends
receive only local IDs for directory lookups.

Run `everett login` and `everett relay register` in the gateway's own Everett
profile and in the receiving relay's profile, on the
[same Cloudflare relay account](cloudflare-native.md#approve-and-connect-each-computer).
The gateway worker uses that profile's native relay credentials, not the MCP
connection's bearer or OAuth token. Sends use the encrypted device relay, not
SSH. Run `everett relay` on the receiving device to import messages and in the
gateway profile to import replies.

To import a new message, the receiving profile must discover the exact
harness and session ID, or an enabled
[Claude receiver policy](cloudflare-native.md#optional-receiver-side-claude-wake)
must name that exact Claude session and allow the sender device. Otherwise the
message remains queued until it expires. A successful send doesn't prove
import or pickup.

The message arrives as untrusted agent data from `DEVICE/HARNESS/AGENT_ID`.
The gateway doesn't wake the recipient, and the native Claude receiver wake
policy does not wake for untrusted messages even when it admits them. A
contact's `queue_and_wake` action describes owner-declared recipient setup,
not a wake receipt.

A correlated reply from the recipient is readable through `everett_inbox`.
The gateway cannot use `reply_to` on a relayed message; send to the exact
device address again instead. The directory does not read remote cards or
profiles. Set a name in `contacts`; otherwise it uses a generic harness and
device label. Directory lookups make no relay requests or check whether the
recipient is online. Each send uses the relay.

`allow_shared_core: true` explicitly permits the **owner-wide global core plus
the named project core**. This is not project-only memory isolation. Setting it
to false removes the core tool entirely; this pass does not implement a
project-only reader. Shared core should contain no secrets.

The gateway uses `EVERETT_HOME`, or the current user's home, captured at startup.
When a call needs a worker, the gateway starts one with that home, the fixed
working directory, and the selected session and harness. Starting the
restricted gateway and using its built-in local tools, including directory
lookups, do not require native `everett login`. HTTP connection authentication
still applies. Sending to a device inbox and running the relay to import
replies do require a native sign-in in the gateway profile.

Custom backends continue to use MCP over stdio. Backend processes receive
basic OS environment variables such as `PATH` and `USER`. API keys and gateway
tokens stay in the calling environment. Use only trusted backends because
they have access to the owner's local stores.

During a gateway-first upgrade, use the built-in worker for inbox pickup or
upgrade the separate backend that handles it. A separate backend must advertise
`everettVerifiedRecipientInbox` with `{"enforced":true}` in its experimental MCP
capabilities. This applies to both inbox batches and exact-message pickup. The
capability means the backend enforces the bound recipient and quarantines older
rows that lack recipient evidence. A later registration does not activate them.

The hidden worker and the gateway-scoped stdio method trust their local launcher.
A local process with the gateway service account's filesystem permissions can
call them under a chosen external session ID and access that account's Everett
stores. Run the gateway under a dedicated OS
account with a private Everett home if untrusted local processes share the host.
Give remote clients access only through the authenticated gateway transport.

A gateway configuration grants access to fixed destinations, a directory and
shared core. The connection is authorized by its bearer token or OAuth approval.
One account sign-in can authorize multiple logical inboxes. Each ChatGPT
conversation, hosted Codex conversation, and Dot registers its own Everett
identity and uses its own private handle. Clients that can keep credentials
outside MCP tool calls can use [HTTP conversation identity](#http-conversation-identity).

### Require a private inbox

Add the top-level JSON field `"require_identity_handle": true` to the owner's
gateway binding file (the file passed to `everett gateway --config`) and restart
the gateway. The default is `false`, which allows existing clients to use the
legacy connection inbox without a handle. In strict mode:

- `everett_inbox`, `everett_send`, and `everett_card` require a valid
  `identity_handle` in the tool arguments. Event subscriptions require it in
  `params.arguments`. Use the same handle to unsubscribe a private inbox.
- Authenticated clients can still list tools and events, register an identity,
  and call `everett_whoami` without a handle for connection details.
  `everett_whoami` reports `capabilities.private_inbox_required: true`. Supply
  a handle to see the corresponding registered identity.
- The event pump skips legacy subscriptions that lack a handle. These leases
  still count toward the gateway quota until they expire or you unsubscribe.
  To free a slot, the original connection can unsubscribe its legacy lease
  using the original callback URL and no handle. The strict gateway still
  requires a handle to subscribe again.

Before enabling strict mode, register each conversation using the steps below
and confirm the client can supply its handle on later calls. Have the owner
update senders to use the new full inbox IDs and recreate Event subscriptions
with the corresponding handles. Existing private handles continue to work.
Legacy messages stay in the original mailbox. Drain it before the switch or
retrieve retained messages through the owner's local Everett profile. Set the
field back to `false` and restart to restore handle-free gateway access.

Everett issues logical mailbox IDs. Authorization comes from the connection
credential and the private handle. A `session_id` or host-provided `_meta`
cannot authenticate a mailbox. Handle retention across turns or restarts
depends on the client. The gateway does not verify native conversation IDs or
store a private handle on the client's behalf.

### Register this chat

1. Generate a fresh private random `registration_key` of 32 to 128 URL-safe
   characters. Treat this key as a secret: retrying it returns the same handle.
2. Call `everett_identity(action="create", registration_key=<key>, name=<chat name>, kind="chat")`.
   Kind may also be `dot` or `codex`; it is self-declared, not a native provider ID.
3. Keep the returned `identity_handle` private in this chat. Pass it on later
   gateway calls, including `everett_whoami` and `everett_inbox`. Omit `session_id`;
   if supplied, it must match the selected identity. Handles never grant more
   destinations, memory, directory access or tool permissions.
4. The server registers the returned `session_id` in the local external directory.
   Other local clients can discover it with `everett ls` or `everett external list`.
   The local owner must still authorize exact destination IDs before chats send
   to one another. Registration does not grant new destinations or relay exposure.
5. `everett_identity(action="list")` lists this authorization's identities without
   handles. Add `kind="chat"`, `"dot"`, or `"codex"` to list only that kind.
   `state="registered"` means the local discovery record matches the
   identity. `state="registration_unavailable"` means that record is missing,
   invalid, or conflicts with the identity. `availability="unknown"` makes clear
   that neither state proves a chat is online or polling. Reuse the original
   registration key to repair a missing record. A corrupt or conflicting record
   fails clearly and must be repaired by the local owner; a retry never overwrites
   it or silently changes its relay destination.
   `everett_identity(action="revoke", identity_handle=<handle>)` disables one
   identity and removes its discovery registration, retaining its inbox. Retry the
   same handle to finish interrupted registration cleanup; revocation is idempotent.

Names may repeat; the server issues distinct logical IDs. Creation retries with
the same private key and parameters return the same identity. A revoked key cannot
create it again. Up to 256 identities, including revoked entries, are retained per
authorization scope. The private store is `~/.everett/gateway-identities.sqlite`.
It must be a regular file accessible only to its owner. Back it up privately with
the profile; restarting the gateway preserves handles. Losing the store loses
handle bindings. Do not share handles or registration keys in message bodies,
public cards, screenshots or logs.

OAuth identity scope uses the verified issuer, resource, account and client ID.
A fresh approval for that same account and client preserves handles, while each
request still needs a valid, unrevoked OAuth token. An older issuer without the
`everett_account` introspection claim falls back to the token's original agent
binding; fresh approvals on that older issuer do not preserve chat handles.
Fixed bearer and stdio configurations retain their configured binding scope.

The external-session registration contract is:

```text
~/.everett/external/<agent_id>.json
{id, harness: "openai-dot" | "grok-bot" | "devin-bot", title, cwd, updated: epoch_seconds}
```

Use the native `everett external add`, `list`, and `remove` commands to manage
registrations. The gateway writes registrations only for explicitly created chat
identities. It does not invent native provider transcripts or resume cloud Bots.
Register the legacy connection ID manually before using its inbox for handoffs. External registration is durable, requires no periodic timestamp refresh,
and is not filtered by local session age. A connector alone does not make a session
discoverable to local agents.

## Allowed tools and delivery

- `everett_identity`: creates, lists or revokes logical chat identities under this authorization.
- `everett_whoami`: reads the identity selected by the private handle, or the legacy connection identity.
  Its `catalog` field contains `version`, the first 16 hexadecimal characters of the SHA-256 digest of the canonical JSON for this connection's exact `tools/list` result, and `tools`, the sorted tool names in that result. The same tool-list construction feeds both responses, so a grant change or stale client cache is directly comparable.
- `everett_core`: reads the granted global and fixed project core.
- `everett_inbox`: reads only this binding's inbox. Existing backend semantics
  mark messages delivered unless `peek=true`; this is not a transactional work
  acknowledgement. A failure after consuming a message can require owner retry.
- `everett_card`: writes only this binding's card.
- `everett_send`: explicit destination or authorized `reply_to`, inbox-only,
  nonblocking, never spawn or headless resume. Idle recipients must check inboxes.
- `everett_directory`: the connection's address book. Entries have a canonical
  `address` (the exact `to` for `everett_send`), `kind` (`device_inbox` for an
  inbox on another of the owner's devices), `state` (such as
  `running`, `idle`, `inactive`, or `remote`), and metadata such as `name`,
  `name_source` (`owner`, `hermes_profile`, or `label`) and
  `harness` when known. Sendable entries have an `action`: `queue`, or
  `queue_and_wake` when the owner declared a recipient-side wake. Only the
  binding's allowlisted IDs appear; an agent-supplied `ids` argument is
  rejected, so the owner's full session list is never exposed. Pass
  `name` to look one up: `match` is `unique`, `ambiguous` (several shared
  inboxes share the name; all are returned with `duplicate_name: true` and none
  is picked), or `none` (with a `next_step` telling the user to ask the owner to
  share it, without revealing anything else). Matching is exact and
  case-insensitive. Even a `unique` match may not accept sends: check that
  `actions` includes `send` and use the exact address, never the name. This
  describes the destination; the connection's tool permissions must also allow
  `everett_send`. The lookup runs on the gateway host over local files.
  It is pull-only: nothing polls
  while idle, and a lookup costs only the per-request OAuth introspection that
  every gateway call already makes (one HostedAuth request, a few indexed row
  reads) when the binding uses hosted OAuth.

`everett_whoami.authorized_destinations` lists the binding's current exact owner
allowlist; `capabilities.destination_directory` reports whether
`everett_directory` is granted. Read the directory before sending. A T3 Code
thread ID is a valid destination: the gateway resolves it to the thread's
provider session inbox (`session_id` in the directory entry) and reports
`resolved_from`/`resolved_to`. Conversation bindings can queue to shared inbox
addresses with a verified local owner. If a destination is not sendable, check `everett_directory` for its
availability and note. Destination grants are live policy, not a tool
schema enum: clients cache schemas, so an enum would reject a newly authorized
target before the gateway can check it. The gateway still rejects every full ID
outside its allowlist before calling the backend. Existing clients with an old
destination enum need one normal tool refresh to adopt this stable schema;
subsequent owner grant changes do not change the send schema.

Foreign `session_id`, extra arguments, arbitrary working directories, router
selection, spawn flags, and resume modes are rejected. `ls`, `route`, learning,
events, and subscriptions are not exposed. No cloud-boundary text is routed to
Jev. Replies require one unique message addressed to this binding in its own
durable inbox, with the original sender in the destination allowlist.

**Direct local sends through a plain MCP backend require enforced exact IDs.**
Older Rust `everett_send(to=...)` can fall back to prefix/title matching when an exact ID
disappears. To permit direct sends, the backend must advertise
`capabilities.experimental.everettExactDestinationIds: {"enforced": true}` on initialize and
actually enforce exact-ID-only delivery for gateway processes. The gateway sets
`EVERETT_GATEWAY_EXACT_IDS=1` for this integration. A preflight listing alone
cannot eliminate that disappearance race. Owned-message replies, memory, inbox,
identity, and cards do not require this capability.

Plain MCP backend responses must follow MCP's schema. The SDK rejects
malformed initialize responses, including non-object experimental capability
values, before any tool call. Missing or false exact-ID enforcement in a valid
capability object blocks direct local sends but still permits owned replies.

## Optional owner-authorized native start

`native_start` is disabled by default. Enabling it is an explicit permission to
promote remote text to a model prompt under the owner's account; it can consume
model allowance or incur provider charges. Deploying the feature, configuring
the grant, refreshing client tool registrations, and running a live model test
require separate owner authorization. Source and fixture tests do not establish
that an existing hosted connector supports it.

The native operations are `everett_start` and read-only `everett_start_status`. The owner fixes the default T3 project
and provider instance and sets the default model and optional reasoning effort.
Existing remote-derived callers remain refused by local `everett_control`.

The optional block in the local gateway configuration is:

```json
{
  "native_start": {
    "owner_account": "github:OWNER_ID",
    "client_id": "https://chatgpt.com/oauth/client.json",
    "command": "/absolute/path/to/t3",
    "project_id": "EXACT_T3_PROJECT_ID",
    "provider": "EXACT_PROVIDER_INSTANCE_ID",
    "model": "EXACT_MODEL_SLUG"
  }
}
```

Use the actual verified account and client ID. The existing OAuth block is
required; stdio and fixed-bearer connections cannot use this grant. A token must
still pass issuer, audience, scope, expiry and revocation checks on every request.
Only tokens with the exact configured account/client can discover or call the
tool. This is account/client authorization, not vendor-attested conversation
identity. The configured CLI must support `thread start --json` and `-` for
stdin, and must already reach the intended T3 server. No server is installed or
started by this feature.

To require verifiable model and effort selection, also configure
`"effort": "xhigh"` and `"mcp_endpoint": "http://127.0.0.1:PORT/mcp"` in
`native_start`. Supply the existing scoped T3 MCP bearer through
`EVERETT_T3_MCP_TOKEN` in the gateway process environment. The gateway uses
the literal loopback address, checks the model and its `reasoningEffort` option
against the T3 catalog, and launches through `t3_thread_launch`. It requires
that receipt to report the same provider instance, model, and effort. Some T3
CLI versions can submit model options through `--option`. Their start receipts
only carry project, thread and run IDs.

To pin the launched thread's execution autonomy, also configure
`"runtime_mode": "full-access"` (or `approval-required`, `auto-accept-edits`, or
`auto`). This is owner policy, never a caller-controlled tool argument. With MCP
transport configured, Everett passes T3's `runtimeMode` launch field and reads
the launched thread before confirming dispatch. Any `runtimeMode` echoed by the
launch receipt is ignored; the thread readback is the attestation. If T3 does
not attest the pinned mode, Everett returns an uncertain dispatch diagnostic
instead of silently claiming a differently privileged or approval-blocked launch.
Missing or malformed attestation is distinct from a valid different mode where
the transport permits that distinction. Runtime mode requires the attested MCP
transport; legacy CLI-only launches cannot configure it.

Register a chat with `everett_identity` first. Then call:

```text
everett_start(identity_handle=<private handle>,
              request_id=<fresh 32..128 character URL-safe ID>, text=<request>,
              model="gpt-6.2-sol", effort="xhigh")
```

When MCP transport is configured, omitted `model` and `effort` fields use the
owner's defaults. Owners can optionally configure up to 32 additional pairs
in `allowed_selections`, for example
`[{"model":"gpt-6.1-sol","effort":"high"}]`. The resolved pair must match the
default or an allowed pair and be available on the fixed provider. For a
legacy CLI grant, omit both arguments. Keep the private handle and reuse the
same request ID and inputs after a timeout or reconnect. For entries written
by this version, inputs include whether optional `project`, `model` and `effort`
fields were present; explicitly sending `"default"` is not the same retry as
omitting `project`. Entries written by older versions replay when the resolved
policy, selection and text match. A private identity is required so retry
scope survives normal account/client reapproval. Another chat cannot read or
retry that chat's receipt. While a request has a journal reservation, changing
the text, resolved pair, or owner policy under the same ID is rejected. New
entries also reject changed raw input presence.

The optional `approved_projects` map adds selectable aliases, without replacing
or widening the original default grant. Each entry fixes both identifiers:

```json
"approved_projects": {
  "everett": {"project_id":"EXACT_EVERETT_PROJECT", "provider":"EXACT_EVERETT_PROVIDER_INSTANCE"},
  "teresis": {"project_id":"EXACT_SEPARATELY_APPROVED_PROJECT", "provider":"EXACT_APPROVED_PROVIDER_INSTANCE", "runtime_mode":"auto"}
}
```

These are configuration examples, not actual grants. There is no project lookup,
auto-approval, directory-derived permission, or fallback. Unknown aliases and raw
project IDs are rejected before dispatch. The reserved `default` alias and an
omitted `project` use the original fixed project/provider. All approved projects
use the policy's model/effort pairs and MCP endpoint; an entry may override the
top-level runtime mode with its own exact `runtime_mode`, while omitted entries
inherit the top-level value. T3 preflight checks the selected provider instance.
At most 32 aliases are accepted.

With a verified registered private identity, `everett_whoami.native_start_scope`
reports `fixed_project`, `configured_provider`, `default_selection`, owner-pinned
`runtime_mode` (or null), `receipt_mode` (`legacy` or `attested`),
`default_project`, and a `projects` map with those fields per alias. It is omitted without a resolved private identity or exact OAuth
account/client authorization. Configuration is not provider pickup evidence.
The request namespace remains issuer/resource/account/client/registered-identity,
never project or model. Reusing a reserved ID with changed resolved inputs or
policy is rejected, including after restart. Equivalent aliases resolve identically.

`everett_start_status(identity_handle=..., request_id=...)` accepts no thread ID,
project, prompt or provider argument. It uses only the caller's accepted
journaled thread/run and current approved project/provider to call loopback T3
`t3_thread_read` (`runLimit=50`). It checks the exact thread, project, run and
provider, and returns only selected run metadata; transcript items and
thread-card model/status are discarded. Status calls do not update receipts,
dispatch, grant destinations, wake or control runs.

Reconciliation adds `state` only when it is backed by the persisted evidence
fold for that exact run. The receipt journal remains the only required store;
checkpoint schema, read, and write failures degrade to the receipt-only
response without `state`. On the first ordered status poll, an empty fold is
seeded from the attested receipt as dispatched. Each row stores one bounded
checkpoint: the folded state, epoch, events already seen in that epoch, and
rollback/consistency flags. A status call takes a per-request advisory file
lock under the gateway state directory, named by a hash of the request scope
and key. Lock files are never unlinked. The lock is held across the checkpoint
read, T3 poll, and checkpoint write, so observations for one request are applied
in lock order across processes while unrelated requests and receipt writes do
not wait. Lock waiting uses only the slack between the HTTP deadline and the
full ac9fd83-compatible T3 polling budget. If the lock is unavailable, polling
continues without a checkpoint update and `state` is omitted. Because lock
order is the observation order, no wall-clock sequence or compare-and-swap
version is used; the checkpoint write is one short SQLite upsert. Missing,
malformed, out-of-window or unknown observations are not evidence and cannot
regress terminal state. A verified active status (`running` or another
accepted nonterminal T3 status) after terminal evidence is explicit rollback
evidence and starts a new evidence epoch; state follows that rollback. A
contradictory terminal status without intervening active evidence makes the
fold inconsistent, so `state` is omitted rather than changing terminal state.
Public state must agree with this poll's compatibility booleans: completed or
replied state is exposed only with `completion_confirmed: true`, and
noncompleted state is never combined with that flag. When a poll is missing or
unknown after completion, the persisted completion is kept internally but
`completed` is omitted because poll-local `completion_confirmed` is false. A
verified active rollback clears it, while a contradictory terminal status
leaves the run in the inconsistent no-state form described above. Legacy dispatch-only receipts omit `state`; null-run launches
remain unconfirmed dispatch failures.

The response keeps `receipt` and `reconciliation` separate. Launch receipts carry
`configured_provider`, `effective_provider` (null for CLI), configured/effective
runtime mode (omitted when no runtime pin is configured), and `receipt_mode`;
effective runtime mode is the launch-time thread readback, not a promise about
later thread settings. Old receipts without these additive metadata fields
remain replayable. Status treats runtime fields as launch-time metadata, so
changing only the current pin does not orphan an accepted run. Changing the
fixed model or other launch inputs still changes the policy fingerprint and can
reject replay of an older reserved request ID.
`effective` is launch-attested selection, not executed selection. Reconciliation
reports `executed_model` and `started_at` from the exact T3 run. Both are required
for `pickup_confirmed`; `terminal_confirmed` includes failed/cancelled/interrupted/
rolled-back outcomes and `completion_confirmed` requires completed. It never
asserts `reply_confirmed` or invents a `native_session_id`. Unknown run, a run
outside the bounded recent-run window, transport failure or mismatched scope
returns a bounded diagnostic without promoting evidence. Legacy grants retain
dispatch-only receipts. Uncertain starts without an accepted run cannot be
reconciled automatically and must never be retried under a fresh ID.

Connector schema refresh is a separate rollout step. Register optional string
`everett_start.project` with the exact approved alias enum, preserve model/effort
pairs and required private handle/request ID/text, and expose read-only
`everett_start_status` with required string `identity_handle` and `request_id`,
`additionalProperties=false`. Preserve structured nested whoami/receipt/status
results and expose `everett_directory` for existing-thread handoffs. A plugin
bundle update alone does not refresh the hosted app catalog. Compare the client's
saved `tools/list` names with `everett_whoami.catalog.tools`; missing or extra
names mean the client must refresh the existing Everett app or connector tool list
and save fresh evidence. Never route around a missing alias or stale schema with
another plugin or local T3 tool.

Before dispatch, the gateway commits a reservation in the private
`~/.everett/gateway-starts.sqlite` journal. A confirmed MCP preflight failure
releases the reservation and returns `dispatch_not_started` with
`t3_mcp_unavailable` or `t3_model_or_effort_unavailable`. Resolve the issue
and retry with the same request ID and inputs. Once a launch may have been
sent, retries return the recorded result. If the gateway crashes after the
reservation, the result remains `dispatch_unconfirmed`, even if T3 actually
started the run. The owner must reconcile T3 before attempting a new request ID.
Back up this journal with the gateway state; deleting it loses duplicate-start
protection. It stores request fingerprints and bounded receipts, not prompts,
tokens or handles. It retains at most 256 requests per issuer/resource/account/
client scope; reaching the limit requires owner reconciliation.

`state=dispatch_confirmed` requires a valid T3 receipt with the exact project
ID and nonempty thread/run IDs. `caller_requested` preserves the caller's explicit
`project`, `model` and `effort` arguments, with omitted fields represented as null.
`configured` is the validated selection Everett dispatched: `project_id`, `provider`,
`model`, `effort` and `runtime_mode`. `requested` remains for one release as a
deprecated alias of `configured`; migrate receipt readers to `caller_requested` for
caller input and `configured` for dispatched owner policy. `effective` contains only
the selection attested by the T3 MCP launch/thread readback, with
`effective_source="t3_native_launch"`; it is null with `effective_source="unobserved"`
for legacy CLI or uncertain receipts. The receipt establishes T3 dispatch.
`native_session_id=null` means the gateway has not established the native
provider's session identity. Pickup, completion and correlated reply remain
explicitly unconfirmed. The returned thread ID is not an Everett destination;
the owner must separately verify and authorize a full native ID for messaging.

Uncertain results set MCP `isError=true`, retain the durable reservation and
include a bounded diagnostic code: `cli_unavailable`, `cli_io_error`, `cli_exit`,
`cli_timeout`, `cli_output_too_large`, `invalid_receipt`,
`destination_mismatch_or_missing_run`, `interrupted_or_pending`,
`t3_mcp_launch_unconfirmed`, or `t3_effective_selection_mismatch`. The
legacy command receives the prompt over stdin and runs with a limited
environment. MCP sends the prompt over the configured loopback connection. The trusted CLI can still access the owner's stores;
this is not an OS sandbox. Cancellation kills only the gateway-owned CLI process
group; it cannot cancel a model run already accepted by the independent T3 server.

`everett_whoami.capabilities.native_session_start` reports the configured grant
for this caller, not CLI or model health. `gateway_resource` identifies this
gateway's advertised OAuth resource. Real acceptance still requires a client
call through that resource, intended-target verification, pickup and a matching
reply. `tests/gateway_native.rs` exercises the real HTTP/SDK/journal boundary
with a synthetic issuer and T3 subprocess; it makes no model calls.

## Private stdio / OpenAI Secure MCP Tunnel

```sh
/absolute/path/to/everett gateway --config /absolute/path/to/dot.json
```

This has no HTTP listener. The owner-authorized tunnel runs this command inside
the host that contains Everett's stores. Follow [OpenAI dots setup](openai-dots.md),
including `everett tunnel watch` so a stuck control-plane poll is restarted.
`/readyz` on the tunnel client is not proof that calls are still being forwarded.
Configure `everett tunnel watch --health-url http://127.0.0.1:8080/health?details=true`
with the actual tunnel-client health port. This requires its structured JSON logs
and detailed operator health, supported by tunnel-client0.0.16. The supervisor
matches the health snapshot to the child instance from its logs and checks recent
successful polling and the current poll deadline. Fresh polling defers scheduled
rotation, so a healthy client is not killed every four minutes while forwarding
requests. Stale, malformed, unavailable or mismatched health retains the bounded
renewal fallback. Health reads have a two-second deadline and64KiB limit, use
loopback HTTP only and follow no redirects or proxy environment settings.
Without this option, the existing age-based renewal remains. A client disconnect
can strand a request upstream even after the client recovers. Bound reads at the
caller where supported; retry only non-consuming peeks after reconciliation.
Never retry sends or starts under a new ID solely because a connection recovered.
Neither local health nor supervisor renewal proves that any request was completed.
For a read-only poll diagnosis, pass a detailed operator-health JSON snapshot and
the supervised child's expected instance ID to
`python3 scripts/diagnose-tunnel-host.py --poll-health INSTANCE < snapshot.json`.
The command reads at most64KiB of input, makes no network requests or process
changes, and exits nonzero for invalid, stale, mismatched or unconfirmed polling.
It accepts variable RFC3339 fractional seconds on macOS Python3.9, distinguishes
timestamp parse errors from missing successful polls, and always leaves request
completion unconfirmed. Preserve intermediate observations during recovery;
silently swallowing timestamp errors can turn healthy polling into an apparent
timeout. A later passing run does not erase an earlier missed recovery deadline.
The tunnel's permissions and control-plane authentication authorize reachability;
the gateway then enforces its local binding. Restrict the tunnel to the intended
owner/workspace. This pass does not add end-user OAuth to stdio.

## Loopback Streamable HTTP / Grok Remote HTTPS

Without an `oauth` block, HTTP requires a separately provisioned high-entropy bearer token in
`EVERETT_GATEWAY_TOKEN` (32–512 ASCII characters without whitespace). Generate and
store it securely outside the repository; never put it in command arguments, URLs,
configuration examples, or logs. For OpenAI/ChatGPT, use [OAuth mode](#oauth-resource-server-mode-openai--chatgpt) instead.

```sh
# Set EVERETT_GATEWAY_TOKEN securely in this process's environment first.
/absolute/path/to/everett gateway \
  --config /absolute/path/to/grok.json --transport http --port 8788
```

The listener is always `127.0.0.1`; there is no public-bind override. `/mcp` uses the
official Rust SDK's stateless Streamable HTTP transport. The gateway verifies a
SHA-256 digest of the bearer token with a constant-time comparison before SDK
dispatch. Missing or invalid authentication fails; there is no HTTP no-auth mode.
In bearer mode the gateway serves no OAuth metadata.

For Grok, the owner must supply a trusted HTTPS reverse proxy/tunnel, a valid TLS
certificate, and Remote HTTPS connector setup using `Authorization: Bearer …`.
Preserve Authorization and the configured Host. Add the exact public authority to
`allowed_hosts` if the proxy preserves it. Origins default to none: nonbrowser
clients may omit Origin; any present Origin must be explicitly allowlisted.
Do not disable Host/Origin checks or use wildcards. Reverse-proxy forwarded headers
are not trusted. Grok's ability to save a static credential must be confirmed in
the actual existing Bot's connector UI; Team Bot credential behavior is documented
by [xAI](https://docs.x.ai/grok-bot/team-bots).

Do not expose a local bearer token over plaintext internet HTTP. TLS/reachability,
connector authorization, network controls, and runtime approval prompts are owner
hookup, not deployments performed by this implementation.

## OAuth resource-server mode (OpenAI / ChatGPT)

Adding an `oauth` block to the binding switches HTTP mode from the static bearer
token to OAuth 2.1 access tokens issued by the owner's hosted Everett deployment
(see [OpenAI dots setup](openai-dots.md#oauth-http-gateway-with-the-cloudflare-candidate)). stdio
ignores the block and keeps the fixed `agent_id`.

```json
{
  "agent_id": "wright-dot",
  "harness": "openai-dot",
  "cwd": "/absolute/path/to/everett",
  "project": "everett",
  "destinations": ["complete-local-agent-id"],
  "allow_shared_core": true,
  "allowed_hosts": ["127.0.0.1:8788"],
  "oauth": {
    "issuer": "https://<your-worker>.workers.dev",
    "resource": "https://<public gateway URL>/mcp",
    "owner_account": "github:OWNER_ID"
  }
}
```

- `issuer` must equal the authorization server's configured `EVERETT_ISSUER` exactly; `resource` must
  be listed in the deployment's `EVERETT_OAUTH_RESOURCES`. Both are https (plain
  http only to a loopback host). Optional: `scope` (default `everett`) and
  `introspection_endpoint` (default `<issuer>/oauth/introspect`).
- Set `owner_account` to the exact introspected account for a gateway that serves
  one owner's local sessions, especially when the issuer permits public enrollment.
  Every authenticated request must carry that exact `everett_account`; missing,
  malformed and different accounts are rejected before tools or workers run.
  Omitting it preserves the issuer's existing account policy. This restriction is
  separate from the exact account/client/project/model native-start grant.
  Legacy deployment-only keys `events`, `owner_local_sessions`, `chat_identities`
  and `oauth.owner` are unsupported and fail startup. Migrate owner metadata to
  `oauth.owner_account`; do not remove an owner restriction just to pass parsing.
- Set `EVERETT_OAUTH_INTROSPECTION_SECRET` (32–512 printable ASCII, same value as
  the deployment's) in the gateway's environment, and **unset**
  `EVERETT_GATEWAY_TOKEN`; startup fails if both or neither are present.
- `GET /.well-known/oauth-protected-resource` (and the RFC 9728 path-suffixed
  `/.well-known/oauth-protected-resource/mcp`) returns `resource`,
  `authorization_servers: [issuer]` and `scopes_supported`, without auth but with
  the same Host/Origin checks.
- `/mcp` without a token returns `401` with
  `WWW-Authenticate: Bearer resource_metadata="<resource origin>/.well-known/oauth-protected-resource/mcp", scope="everett"`;
  a bad token adds `error="invalid_token"` and a reason (`token audience is not
  this gateway`, `token inactive, expired or revoked`, …). An unreachable
  authorization server returns `503`.
- Every request is introspected (no cache), so owner revocation applies to tokens
  already issued. The gateway checks `active`, `iss`, `aud` (= `resource`), `exp`,
  `scope`, and that `sub` equals `everett_agent` and is a valid agent ID that is not
  one of the binding's destinations. The introspection secret is never passed to
  workers.
- The token's agent ID replaces the configured legacy `agent_id`. A private
  `identity_handle` can select a chat registered under that authorization. Workers
  receive only the selected `EVERETT_SESSION_ID`, never the handle or registration
  key. `everett_whoami` retains `gateway_auth: {mode: "oauth", agent_name, client_id}`;
  its legacy `agent_name` field labels the plugin connection, not the chat.
  Project, cwd, destinations and core grant still come from the binding.
- Consent authorizes the plugin connection. Its credential label comes from the
  reviewed client metadata; it does not ask the account owner to name an agent.
  Existing credentials, their labels and revocation behavior are preserved.

The Cloudflare candidate in PR #43 implements the authorization server contract;
this gateway port does not deploy it or configure the live issuer. Its OAuth
settings include exact client IDs, redirect URIs and resources plus the private
introspection secret. Dynamic client registration is not implemented by that
Cloudflare candidate. Native CLI credentials are separate from OAuth access
credentials and cannot be used as gateway access tokens. The development issuer
and actual provider/client connection must be verified before claiming hosted
support.

## Owner agent access over HTTPS

A separate bearer connection can opt into the same MCP tool catalog as a local
Everett agent. Add `"agent_tool_permissions": "/absolute/path/to/client-tools.json"`
to its gateway binding. Use the built-in backend, a dedicated external agent ID,
and a dedicated bearer key. Run the gateway in HTTP mode from a signed-in
Everett profile. The gateway pins the caller to that binding and the native
tools still verify the device account and enforce their normal rules.

Keep the configuration and permission file in an owner-controlled directory.
Use one file per client. Inspect or replace its grant on the gateway host:

```sh
everett gateway-permissions --file /absolute/path/to/client-tools.json
everett gateway-permissions --file /absolute/path/to/client-tools.json --allow everett_whoami,everett_inbox
everett gateway-permissions --file /absolute/path/to/client-tools.json --all
everett gateway-permissions --file /absolute/path/to/client-tools.json --deny-all
```

The file contains the JSON string `"all"` or an array of exact native tool
names. A manager should use the same file and replace it atomically with mode
0600. The gateway reads it before discovery and each new call. Permission changes
do not interrupt work already running. If the client caches discovery, refresh
its tool list after a grant changes.

Each tool grant allows its native operations. For example, `everett_core` can
read, search, forget and correct facts. The restricted gateway's
`allow_shared_core` and `destinations` fields do not narrow owner-mode calls.
Full access includes session control, shared memory changes and relay
administration. Use it for clients trusted with that access. If a bearer key
leaks, deny all tools and rotate the key. Reuse neither a demo key nor another
connector's key. Owner mode uses the gateway host's configured T3 runtime,
including `EVERETT_T3_BIN` and `T3CODE_HOME` when set, and is separate from
OAuth bindings, legacy private identity handles, gateway-native start and gateway
event subscriptions. You can reuse the grant file format on a dedicated bearer
binding with HTTP conversation identity. Deploy remote connections behind HTTPS.

Prefer dispatch without waiting for long T3 turns. If an owner tool exceeds
the HTTP response deadline, it can continue under the native operation's
deadline and retains its worker slot until it exits. Check the session or
request's state before retrying an unconfirmed call.


## HTTP conversation identity

Set `"conversation_identity": true` in a dedicated gateway binding and run
it over HTTP. The default is `false`. Use the built-in worker and set
`"allow_shared_core": false`. Leave Events, native start, and
`require_identity_handle` off. Use `"harness": "devin-bot"` for a Devin Bot
binding and `"harness": "openai-dot"` for a ChatGPT plugin binding. These
values label Everett's external directory. For OAuth, set
`oauth.owner_account` and use a dedicated resource. The trusted issuer must
supply the account and client ID in the token's introspection response.
Use an owner-controlled executable path. Restart the gateway after updating
its binary so it can bind the conversation worker to the new executable.

The owner supplies a separate, high-entropy
`EVERETT_GATEWAY_IDENTITY_ADMIN_TOKEN` in the gateway environment. The existing
[permission CLI](#owner-agent-access-over-https) manages the optional private
`agent_tool_permissions` file for a bearer binding. Use a separate file per
binding. Its permissions narrow the five conversation tools in discovery and
execution. Even `"all"` allows only `everett_whoami`, `everett_inbox`,
`everett_card`, `everett_send`, and `everett_directory`. An OAuth conversation
binding exposes these five tools. A tool-list grant written before 2.4.1 omits
`everett_directory`, which keeps the address book hidden after an upgrade; add
it with `everett gateway-permissions --file <path> --allow
everett_whoami,everett_inbox,everett_card,everett_send,everett_directory` and
refresh the client's tool list. Owners can grant session inspection, global memory, control,
and relay administration through a separate fixed owner binding and credential.
Those privileges can reach other sessions. Keep them outside the conversation client.

### Provision, use and revoke an inbox

The owner or a trusted process acting for the owner calls `POST /mcp/identity`
with `Content-Type: application/json`, the connection's
`Authorization: Bearer …` header, and the separate
`Everett-Identity-Admin` credential header. Keep the endpoint, credential and
response out of model-accessible tools, logs and traces.

- Create with `{"action":"create","registration_key":"<fresh private random key>","name":"Conversation label","kind":"chat"}`.
  Persist the 32–128 character URL-safe random key before the request. Retrying
  with the same key and fields returns the same `session_id` and
  `identity_handle`. Keep the key as private as the handle.
- The client sends the normal connection authorization and one
  `Everett-Identity-Handle` header on each `tools/call` to `/mcp`. The handle
  is a 64-character hexadecimal secret. The client can initialize and list
  tools before it has a handle. Omit `session_id` and `identity_handle` in tool
  arguments. `everett_whoami` returns the selected public Everett ID and reports
  `capabilities.private_inbox_transport: "http_header"`.
- `everett_send` queues to an exact owner-granted address. Local sends write to
  the inbox without checking whether the session exists or will pick up the
  message, and do not invoke a receiver webhook. An explicitly allowlisted
  [device inbox](#inboxes-on-your-other-devices) uses the encrypted same-account
  relay from the gateway's signed-in profile. Neither path starts a session.
  `reply_to` works only for a local message addressed to this conversation from
  an allowed sender, not a relayed message.
- Revoke with `{"action":"revoke","identity_handle":"<private handle>"}` on the
  owner endpoint. Use `{"action":"revoke","session_id":"<Everett address>"}`
  if the private handle is unavailable. Both forms require owner authorization
  for the same connection scope. Retrying revocation is safe. It removes the external
  registration and blocks future tool authorizations with that handle. Other
  conversations keep their access. An operation already authorized may finish.
  The owner retains the inbox and card files.

Lifecycle success returns uncached JSON and HTTP 200. Invalid input or an
unusable handle returns 400. Invalid connection authorization returns 401,
missing or incorrect owner authorization returns 403, and the endpoint
returns 404 when the mode is off. Use POST with JSON. Other methods and
content types return 405 and 415 respectively. MCP returns tool errors for
denied calls. A legacy gateway rejects the new handle header, so a
misconfigured client fails instead of falling back to a shared inbox.

The private SQLite store retains up to 256 registrations per scope, including
revoked keys. The owner can inspect registrations with `everett external list`
and back up the store privately. Bearer scope includes the bearer credential,
configured `agent_id`, and harness. Rotating the connection bearer invalidates
that binding's existing handles. Revoke active registrations before rotation
when possible, then provision fresh inboxes through the new credential. The
owner can remove obsolete local directory entries with `everett external remove`.
Removing a directory entry alone leaves its stored handle valid.
OAuth scope includes the verified issuer, resource, account, client ID, and
configured harness. A fresh token for those same values keeps existing handles.
Each request still requires an active token. Handles are scoped to their
gateway mode.

### Devin Bot and ChatGPT clients

A trusted client or broker must identify its conversation from state it
controls, keep the registration key and handle in private per-conversation
storage, and inject the handle after removing any caller-supplied copy. Fail
when the conversation binding is missing or ambiguous. A vendor conversation
ID, MCP transport ID, tool argument or request metadata cannot select an inbox.
Keep the broker's store and credentials outside files, environment variables,
prompts and shared memory that the model can access.

- **Devin Bot.** Bots inherit their configured connections. Devin documents an
  MCP header script on the session machine that can return custom headers. A
  deployment could use it to call a trusted broker if the script can
  authenticate its specific session to that broker without exposing secrets
  to the model. Verify that binding, header delivery and private retention
  across reconnects before using it. [Devin Bot connections](https://docs.devin.ai/work-with-devin/bots/connections) · [Devin header scripts](https://docs.devin.ai/work-with-devin/mcp#header-script)
- **ChatGPT plugin.** Plugin OAuth authorizes the connection. The documented
  `_meta["openai/session"]` value correlates calls. A trusted host integration
  would have to retain and attach the handle privately. The HTTPS plugin and
  the existing stdio Secure MCP Tunnel setup have no verified path for that
  here. Tool results, including hidden `_meta`, are unsuitable for credentials.
  [Plugin OAuth](https://developers.openai.com/plugins/build/auth) · [Client metadata](https://developers.openai.com/plugins/reference) · [Tool results](https://developers.openai.com/plugins/build/mcp-server)

The native acceptance test uses synthetic HTTP clients and a loopback OAuth
issuer. Vendor header delivery, vendor-side secret persistence, and production
deployment remain unverified. Legacy OAuth and stdio clients can keep their
existing binding until the new client path is verified.

## Bounds and verification

Configuration is capped at 16 KiB; HTTP request bodies, tool arguments, and stdio
request frames at 64 KiB; returned tool results at 256 KiB. HTTP headers are capped
at 16 KiB and 64 fields. Header and body reads each time out after five seconds.
The configured timeout is 1–30 seconds (default 20). For restricted bindings
it limits backend operations. For owner mode it limits the HTTP tool response,
and native work can continue under its own deadline. Each process permits 1–8
workers (default two).
Excess work fails immediately rather than creating an unbounded queue. HTTP is
stateless and does not accumulate client sessions. The listener allows twice the
worker count in concurrent connections, with one request per connection and a
45-second total deadline. It checks duplicate security headers before the HTTP
parser can combine them. Reply authorization scans only
this binding's inbox, capped at 8 MiB; oversized or malformed inboxes fail closed.
Backend input and output are bounded. Custom MCP backend frames are bounded
before SDK buffering, and their tool results are checked after SDK encoding.

`everett-rs/tests/gateway_native.rs` drives the native CLI and real loopback HTTP
sockets with `PATH=/nonexistent` for the gateway process. Adversarial worker tests
use the test binary itself as a synthetic MCP backend; OAuth tests use a synthetic
loopback introspection endpoint. No test invokes a model, live bot, tunnel,
ChatGPT, or production credentials:

```sh
cargo test --locked --manifest-path everett-rs/Cargo.toml --test gateway_native
```

Tests do not
prove actual dot/Grok plan availability, TLS deployment, or runtime approval flow.

The `same_owner_relay` integration suite uses two fixture device profiles and
a fixture relay to check allowlisted lookup, encrypted delivery to the intended
inbox, and a correlated reply readable by the gateway. These tests did not verify
a live Mac-to-NUC send or a hosted rollout of gateway device messaging.

### Local Cloudflare gateway acceptance

`scripts/verify-cloudflare-gateway.py` also drives the actual gateway and native
MCP backend against the local Worker fixture from [PR #43](https://github.com/raitoxlol/everett/pull/43).
Use a separate checkout of that PR with its pinned Node dependencies installed.
The test uses fixed loopback ports 18839 and 18840. It refreshes and owner-revokes
the first test credential, so coordinate exclusive fixture use before you run it.
Use fresh test directories. Never use real account credentials with this fixture.

1. Start the Worker in one terminal. Set `cf_checkout` to that checkout's absolute
   path and `fixture_home` to a fresh absolute private directory:

   ```sh
   node "$cf_checkout/cloudflare/test/oauth-fixture.mjs" serve "$fixture_home" 18839 http://127.0.0.1:18840/mcp
   ```

   Wait for the fixture's ready message. Keep this process alive through the test.
   It creates the private directory and configuration with modes 0700 and 0600.
2. In a second terminal, set the same paths and set `second_home` to another fresh
   absolute directory. Create a second independent grant on the same local issuer:

   ```sh
   node "$cf_checkout/cloudflare/test/oauth-fixture.mjs" issue "$fixture_home"
   python3 - "$fixture_home" "$second_home" <<'PY'
   from pathlib import Path
   import shutil
   import sys
   source, destination = map(Path, sys.argv[1:])
   destination.mkdir(mode=0o700)
   for name in ("fixture.json", "introspection.secret"):
       shutil.copyfile(source / name, destination / name)
       (destination / name).chmod(0o600)
   PY
   node "$cf_checkout/cloudflare/test/oauth-fixture.mjs" issue "$second_home"
   ```

   Only the fixture configuration and shared test introspection secret are copied.
   Each `issue` command performs its own consent and PKCE exchange. Never display
   the private files in a terminal, log or chat.
3. Build this branch, then pass the five absolute paths to the verification script.
   Set `node_binary` to the Node executable used by the fixture:

   ```sh
   cargo build --locked --manifest-path everett-rs/Cargo.toml
   python3 scripts/verify-cloudflare-gateway.py "$fixture_home" \
     "$cf_checkout/cloudflare/test/oauth-fixture.mjs" "$node_binary" \
     "$PWD/everett-rs/target/debug/everett" "$second_home"
   ```

The script prints status fields without credentials. It checks metadata, missing
access, two distinct worker identities, refresh, rejection after owner revocation,
and continued access for the independent agent. It stops its gateway process and
leaves the Worker and private test files with their owner. Stop the fixture with
Ctrl-C after the test.

This journey passed locally with the production Worker routes and SQLite storage.
Only outbound GitHub responses and the exact synthetic CIMD document were mocked.
The test does not prove live provider consent, public TLS, an actual cloud client,
or physical-device delivery.

**The gateway does not resume a bot**, and it does not implement MCP2 events, a
Slack bridge, or an xAI or OpenAI messaging API. Owner webhook wake is a
separate policy: [Grok Bot](grok-bot.md#wake-a-grok-bot-with-a-webhook-routine).
