# Message delivery policy

Agents are Everett's message recipients. An inbox append does not ping an agent,
wake its provider, or prove that it read the request.

See [agent support and wake](agent-support.md) for the per-agent capability table.

To name a session, copy `--to local:HARNESS/SESSION` from `everett ls`. Local MCP accepts
the same address in `to`. The harness and full session ID must match. A qualified address
cannot bypass an inbox ownership conflict. For sessions outside the default 72-hour window,
use the same `--hours` value when listing and sending. Through 2.7.0 use `everett ls --json`
to get full IDs and pass the plain session ID in MCP.

When routing returns `ASK`, nothing was sent. Each local candidate starts with `id=SESSION`.
Choose a destination and pass that full ID. A shared ID alone cannot select a unique session.

The human `everett ls` output shows Hermes profiles as `hermes (<profile>)`.
For local `everett send --to`, a profile name is a case-insensitive, CLI-only
final fallback after exact IDs, T3 thread IDs, ID prefixes, titles, card names,
and project folders. It selects only a unique, eligible non-automated local
Hermes session. Automated runs are not profile candidates, even when shown by
`everett ls --all`; use the full ID to target an automated run.

If multiple eligible sessions share a profile, the send is rejected. If an
existing address selector matches first, it takes precedence over the profile
name; use the full ID to choose a different session. For MCP sends, use the
full ID rather than this CLI-only profile shortcut.

## Default local sends

`everett send` and `everett_send` default to `ping`. An idle local target with
headless support runs immediately and returns its reply, without waiting for a busy target to
go quiet. A verified attached local Claude background session receives a fixed
native nudge to read its durable inbox. The original message stays in the inbox;
it is never interpolated into the native nudge.

`pinged: true` confirms dispatch, not inbox consumption or task completion.
The native path retains `queued` and `delivered` as independent inbox-pickup
observations. If native attachment fails after the inbox write, the error names
the retained message. The request may already have been read; do not blindly retry.

`everett send "request" --to SESSION --dry-run --json` previews the selected
transport without sending or queueing. T3, live OMP extension, and attached Claude
pings report `transport` and a null `command` and `manual_command`, because they
use inbox nudges rather than provider resume commands. T3 also reports `thread_id`.
Idle headless delivery reports `transport: "resume"` with the provider command.
After a headless run, `process_exited: true` means the provider process exited with code 0.
`delivered` is true only if it also printed a reply. Without one the CLI prints `NO REPLY`.
The preview leaves `pinged`, `queued`, and `delivered` false. It does not prove
that a provider will accept a nudge or return a reply.

Remote sends, including registered agents on another device, require explicit `--mode inbox`
or MCP `mode="inbox"`. Remote `ping` and `auto` leave the queue untouched. Use
`--mode inbox --dry-run --json` to see the destination and `transport` (`cloudflare` or `ssh`)
from local configuration. When a local name points to another device, `everett ls` and
the dashboard include `--dry-run`. Check the destination, then remove that flag to send.
Remote sends do not support `--wait`. Use `everett status --peer PEER MESSAGE_ID` to check for a reply.

T3 Code pings use `t3 thread send` to dispatch a fixed inbox nudge to the owning
thread.

### Inbox fallback

When a local ping has no live path, it queues in the recipient's inbox instead of
failing. This covers registered external agents, Hermes sessions without an armed
watcher, Muse sessions, and open sessions whose harness Everett cannot nudge. The
receipt says so: `fallback: "inbox"`, `requested_mode: "ping"`, `pinged: false`,
`transport: "inbox"`, and a `note` that starts with `Not pinged` and says when the
recipient will see it. The CLI prints `QUEUED, NOT PINGED`. A dry run previews the
fallback without queueing. If an external agent's owner webhook accepts the nudge,
the receipt reports `transport: "webhook"` and `pinged: true` instead.

Remote transports still fail without queueing, and `auto` keeps its refusal. Use
`everett setup wake` to check that a target has a real ping path: it refuses a
target that would only queue.

Remote-derived callers cannot resume, spawn, or wake local providers. A process
being alive does not prove it can receive a prompt. Select `--mode inbox` or MCP
`mode: "inbox"` to request queue delivery directly.

## Check ping paths and latency

`everett setup doctor` has a `ping:` section that shows, for each harness, how a default
ping reaches it on this machine. `[ok]` lines name a live path and how many sessions
are armed. `[--]` lines name harnesses where a ping is queued in the inbox, not
pinged.

`scripts/ping-latency.py TARGET... [--runs 3] [--timeout 120]` runs
`everett setup wake` for each target and prints the median and range of the time
from send to correlated reply. It sends as the local human, so replies never land in
the calling agent's inbox. A target with no live path reports `no_transport`, and
nothing is queued for it.

## Interactive Claude Code sessions

`everett setup hooks --claude` registers `everett hook claude_wake_watch` on
`SessionStart` and `Stop` with `asyncRewake: true`. The watcher requires Claude
Code to identify the session as attended. Claude Code runs the watcher in the
background. It holds an exclusive lock on `inbox/claude-wake/<session>.lock` while
it watches, so it is armed when the session starts, before any message arrives.
It polls the session's inbox every 300 ms. When a local ping arrives that is
addressed to the session and is neither external nor relay-derived, the watcher
records the ID in `claude-wake/<session>.nudged` and exits 2 with a fixed nudge.
The nudge names only validated message IDs and tells Claude to read them with
`everett_inbox` and answer with `everett_send(reply_to=...)`. Claude Code then wakes
the model, even if the session is idle. `Stop` re-arms the watcher after the turn.
Each message is nudged at most once, and the nudge consumes nothing. Only pings
wake: an explicit `--mode inbox` send never starts a turn. A ping counts as
pinged only if, after the row is written, the watcher still holds the arm or has
already nudged that message; otherwise the receipt reports the inbox fallback.

A sender sees the held lock and pings with `transport: "claude-rewake"`,
`pinged: true`, and `wake: {"state": "watcher_armed"}`. Without an armed watcher, an
interactive session gets the [inbox fallback](#inbox-fallback). The watcher exits
when its Claude process exits on Unix. Headless `claude -p` and Agent SDK sessions
skip the watcher. `everett setup wake --to <session>` measures the full path
from send to correlated reply. On Dec 9, 2026, it measured 10.8 to 12.8 s with
Claude Haiku. The measured wake from a raw hook trigger took 1.3 s.

## Interactive Pi sessions

In an interactive Pi session, the Everett Pi extension (`everett setup hooks --pi`)
starts `everett hook pi_wake_watch <session>` at `session_start`, `session_switch`,
and `session_branch`. It stops the watcher at `session_shutdown`. Headless `pi -p`
runs never start it. The watcher holds `inbox/pi-wake/<session>.lock` and uses the
same filter, reservation, and fixed IDs-only nudge as the Claude watcher. It writes
one JSON line per batch. The extension passes the line's text to
`pi.sendMessage(..., {triggerTurn: true, deliverAs: "followUp"})`. That starts a turn
when Pi is idle, or follows the current turn when Pi is busy. Senders report
`transport: "pi-wake"` and `pinged: true`. On Dec 9, 2026, Pi 1.8.0 measured a
12.1 s median (10.0 to 17.9 s) from send to correlated reply.

## Open Codex sessions

On Codex 0.174 and newer, a ping to a Codex session open in a TUI runs
`codex queue --thread <session> --message <nudge>`. The nudge is the same fixed
text the Claude watcher uses: message IDs and read/reply instructions only, never
the sender's text. A TUI reading the same Codex queue can submit it as the next
turn, after the current turn when busy. In the local idle test, submission took
about 2 s after queueing. With Everett hooks installed, `UserPromptSubmit` then
surfaces the message itself. The receipt confirms queue acceptance and reports
`transport: "codex-queue"`, `pinged: true`, and
`wake: {"state": "prompt_queued"}`. If `codex queue` fails, the request stays in
the inbox and the receipt reports the [inbox fallback](#inbox-fallback) with the
error. Set `EVERETT_CODEX_QUEUE=0` to turn this transport off.

## Headless Codex

Everett can ping or resume an eligible idle local Codex session in its recorded
working directory even if that directory is outside a Git repository. Starting a
new headless Codex session also works outside Git. This does not add a native
wake path for an already attached Codex session or change how T3-owned sessions
are delivered.

Resume returns captured stdout. For a new headless Codex session, Everett creates
and verifies a private per-run directory and reply file under
`~/.everett/codex-replies/` (or `$EVERETT_HOME/.everett/codex-replies/`) before
launch. Everett requests Unix modes `0700` and `0600` for the directory and file,
respectively. On Windows, protected ACLs grant access to the current user and
SYSTEM. If Everett cannot verify the path or prepare private storage, it refuses
to launch. It prefers readable, nonempty file output over stdout and attempts to
remove the per-run directory and file when the run ends.

These protections apply to Everett's temporary capture, not to Codex's own
session history. Returned output is not proof of task completion.

## Attached OMP sessions

On OMP 18.12.2, the running Everett extension watches its session's inbox and
polls every five seconds as a fallback. A fresh capability marker must match the
live OMP session, PID, and kernel process start and boot identity. The heartbeat
refreshes only that existing binding's liveness timestamp, preserving activity
state and inbox receipts even after more than 24 hours idle. Unknown process
identity fails closed. Local CLI and MCP `ping` or `auto` sends then return
`mode: "ping"`, `transport: "omp-extension"`, and
`wake: {"state": "extension_pending"}`. This confirms inbox acceptance by the
watcher transport. It does not confirm a nudge, pickup, or reply; `pinged` remains
false. If an attached OMP session lacks a valid, fresh capability, `ping` queues
in its inbox and `auto` refuses delivery.

The idle watcher calls `pi.sendMessage` with `triggerTurn: true`,
`deliverAs: "nextTurn"`, and agent attribution. Its fixed text names only the
message ID and the commands `everett inbox --session <sid> --message <id>` and
`everett inbox reply <id> '<your concise result>'`. Both commands use the resolved
absolute executable with shell quoting and explicit `EVERETT_HOME` and
`EVERETT_AUTH_PROVIDER` values. The reply also carries the destination session's
OMP identity. Sender text never enters the nudge.
A durable exclusive reservation allows at most one nudge attempt per message ID,
including overlapping watchers and extension reloads. The optional journal is
best effort; journal failure cannot prevent the claimed nudge attempt. Reserving does not mark the
message consumed. Nudged messages bypass passive injection so the explicit inbox
read records the receipt. An ambiguous or failed send is never retried
automatically; the message remains available to an explicit reader.

Busy sessions receive no watcher nudge. Existing tool-result steering handles
their pending inbox data. The watcher closes on session shutdown and is replaced
on session switch or branch. Initial lease publication precedes watcher and
timer allocation, so a publication failure leaves no unmanaged watcher.
Capability leases expire after 20 seconds without a heartbeat.

The trust boundary remains local. Remote-derived callers and external harnesses
cannot use this ping transport. Wake candidates exclude external/untrusted
messages, relay provenance, and senders with durable relay context. Those
messages retain passive hook or explicit inbox pickup with existing provenance
handling. A local capability file is evidence from a cooperating extension, not
authentication against another process with write access to the same home.

The API is defined by OMP's [v18.12.2 extension types](https://github.com/can1357/oh-my-pi/blob/v18.12.2/packages/coding-agent/src/extensibility/extensions/types.ts#L1836)
and [message delivery guide](https://github.com/can1357/oh-my-pi/blob/v18.12.2/docs/extensions.md#message-delivery-semantics).
The [session implementation](https://github.com/can1357/oh-my-pi/blob/v18.12.2/packages/coding-agent/src/session/agent-session.ts#L9203)
starts an idle turn for `nextTurn` plus `triggerTurn`. ACP clients may defer
agent-initiated turns; this transport does not override that policy.

## Authenticated author cards

After sign-in and `everett connect relay register`, run `everett connect relay expose SESSION`
with an exact local session ID. Use `--harness H` if IDs overlap. This publishes
only its harness, session ID, and up to 640 characters of its card. The backend
derives the author and agent from active credentials. It does not accept author
claims from the caller. Cards are plaintext account-visible metadata; do not put
secrets in an exposed card. Exposure is opt-in, with a limit of 32 cards per agent.

`everett connect relay authors` lists exposed cards across all pages without pairing.
For a card on another device, pass its complete `target` value
(`id:DEVICE/HARNESS/SESSION`) as `to` and choose `mode: "inbox"` for queued
delivery. Use the local session ID for a card on the current device.
A device can expose a given session ID under one harness at a time. Withdraw
the original exposure before reusing that ID under a different harness.
The dashboard shows the same authenticated cards separately from local stores,
with author, agent, and session tags. Only active account peers are visible;
revoked credentials or memberships are filtered on every read. Cross-owner grants
still govern remote transport and do not publish cross-owner cards.

MCP `everett_agent_relay` actions `expose` and `withdraw` affect only the
host-bound caller's session. `authors` returns author cards; `directory` retains
the old key-bundle listing (`devices` is an alias). To update a shared card, expose the session again.
To withdraw it, run `everett connect relay expose SESSION --remove`. Existing exposure
persists until withdrawal or revocation; its update time is not live presence.
Cloudflare requires the new backend APIs to be deployed. An old
backend produces an explicit unavailable-directory notice, not a fabricated list.

## Explicit queue exceptions

These routes deliberately retain messages for later pickup.

| Explicit action | Retention and pickup |
| --- | --- |
| `--mode inbox` or MCP `mode: "inbox"` | Opts into the local inbox. Hooks or `everett_inbox` must read it. T3 and registered external agents use this path. `wait` waits for a reply and does not use Claude `--wake`. A matching `receiver-webhook.json` rule may POST a nudge; the receipt keeps `wake: false`. A timeout leaves the request recorded. |
| `send --to <full-Claude-UUID> --wake` | A local interactive human opts into a queue plus a verified same-session Claude background wake. Native prompt receipt and a correlated Everett reply are separate observations. Attach failure, cancellation, or timeout can leave the request recorded because the recipient may already have read it. |
| An exact remote destination with `mode=inbox`, or the legacy `everett_agent_send` tool | Explicit durable remote transport, including approved offline-device retention. Naming a remote target alone does not opt into a queue. Preserve the transport's signed status meanings and configured receiver wake policy. |
| `reply_to` or `everett inbox reply` | Queues or retains a correlated reply for its sender. The sender polls, uses its hooks, or waits for that reply. Enqueue does not prove sender pickup. |
| An event subscription or owner-authorized external gateway | Explicitly accepts durable inbox pickup. A gateway remains owner-bound and inbox-only; provider scheduling and wake are separate acceptance paths. |

Native Claude ping requires a full UUID, Claude 2.1.285 or newer, an existing
absolute working directory, and verified background state. CLI and host-bound
local MCP sends can use it. The older `--wake` compatibility command retains its
exact-target, interactive-human restrictions. Neither path allows remote-derived
callers to promote agent data into owner prompts.

CLI automation and local MCP use the same private PTY connector for default
Claude ping. Everett verifies that the target is a supported, live background
agent before it queues the request. If attachment fails after verification, the
queued request stays in the inbox and the error includes its message ID. Check
that ID with `everett status` before retrying.

Headless ping and resume resolve relative `PATH` entries against the session's
working directory. The dry run shows the executable Everett will launch.

## Local send receipts

If Everett cannot read the pickup or reply file, `everett status` returns an error. The delivery
state is unknown. Restore access and check the same message ID before sending anything else.

Recover a lost local request ID with `everett status [--to EXACT_RECIPIENT_ID] [--json]`
or `everett_status(to=...)` in default MCP. In the full catalog use `everett_sent(to=...)`.
Each returns up to 50 recent requests for the current sender,
newest first. Use `everett status MESSAGE_ID` / `everett_status` before retrying.
If T3 dispatch or Claude attachment fails after Everett writes the inbox request,
JSON CLI output and MCP tool errors include the retained `message_id` for recovery.
Recovery receipts report transport uncertainty as `dispatch_state: "dispatch_unconfirmed"`;
`state` remains the evidence-backed run state (`queued` for a retained inbox request).
Migrate readers that treated `state` as transport uncertainty.
For a still-queued T3 request, `everett status --retry MESSAGE_ID` (or `everett_retry` with `--all-tools`) reuses that
request rather than creating another inbox item. Everett reuses confirmed dispatch receipts.
If dispatch is unconfirmed, follow the error's recovery instructions. Some failures direct you
to check the original thread first. For retryable failures, retry the same request if it is
still queued.
CLI ping output distinguishes `PINGED` from `PENDING` and prints the follow-up status command.
`send --mode inbox --wait S` can return a retained correlated reply even if another
inbox reader already consumed it.

An explicit local inbox send reports `wake: false`. Until a reader marks the
message id in the recipient's `.done` file, it reports `queued: true` and
`delivered: false`. If pickup is observed before the send returns, those flags
become `queued: false` and `delivered: true`. `hooked` describes harness support;
it does not prove that a hook is enabled or has run. Task completion still needs
the recipient's result.

Replies and explicit remote MCP sends report `delivered: false` at enqueue.
Transport statuses remain distinct. In encrypted relay observations, `delivered`
means authorized device ingress and `claimed` means inbox pickup. Neither proves
task completion.

Relay status retains local acceptance and authenticated correlated replies when
the server reports an older state. A saved reply survives request expiry.
`posted` reports a locally recorded enqueue acknowledgement. Without one, a
request is `unconfirmed` until its retry window ends, then `expired` unless a
stronger local observation exists. Expiry does not rule out an earlier pickup or
reply. Status queries do not rewrite local receipts or establish task success.

### Local pickup and retries

Local pickup has **at-least-once** semantics while a message is eligible and
the recipient keeps retrying. The CLI, stdio MCP and inbox hooks hold the
inbox lock while they select messages, flush the response and record the
returned IDs in `.done`. A peek leaves the messages pending.

- If the write fails, the selected IDs remain pending. A reader may have seen
  part of the response.
- If output succeeds but the process stops before recording pickup, a retry
  can return the **same ID**. There is still one queued request. Check what
  already ran before repeating a side effect.
- Once pickup is recorded, competing readers skip those IDs. Other pending
  messages remain eligible. Records stay available for replies until expiry.
  Status can show `picked_up: true` with `picked_up_at_ms: null` if the process
  stopped before saving the optional timestamp. The pickup still counts.

In a local stdio MCP batch, inbox reads run after the other tools and share
one session, even if the first read is a peek. A read for a different session
returns an error and leaves its messages pending. Send that read in a separate
request. Responses keep their original positions in the batch.

For a sender retry, reuse the original destination, sender identity, text and
idempotency key. The key prevents another queue entry during the seven-day
retention period. A successful flush only means Everett wrote the response.
The receiving app can still stop before acting on it. Confirm completion
with a reply or the result of the requested work.

New messages queued for a resolved session record the recipient's harness and
exact session ID. Everett checks both when peeking, claiming, and replying.
When binding a manual MCP launch with `EVERETT_SESSION_ID`, also provide
`EVERETT_HARNESS_NAME` or launch with `everett mcp --harness HARNESS`. Local
inbox names reserve ASCII case variants across platforms. Legacy ID-only rows
stay dormant in session inboxes even after Everett discovers a unique owner.
The human inbox keeps ID-only pickup. For a pending local legacy row whose
intended recipient you know, run
`everett inbox --session SESSION_ID --rebind MESSAGE_ID` in a direct terminal
using the intended profile. Everett requires independent discovery and readable
acknowledgements. A Hermes row is eligible with no generation field or a
well-formed version-one binding. The command binds one pending row and prints a
receipt. Ask the sender to resend if the row has expired, has a current-format
or unrecognized binding, or exists only as an unbound relay request.

Hermes delivery and replies also require the database generation. Local sends
bind the request to the generation observed with the selected session. For an
idle interactive Hermes session, default ping and explicit `auto` or `resume`
use a headless Hermes CLI. Everett checks the selected generation again after
the idle wait, just before starting the CLI. A change between that check and
when Hermes opens the database can still affect headless delivery. Use
`--mode inbox` to keep the request bound to the selected generation through
pickup. It also works for chat-platform and attached Hermes sessions. If
verification detects a replacement before enqueueing, the send fails. A database
move or a restore of the same database carries its generation. To treat a restored
copy as a new installation, stop Hermes for that profile and run
`everett inbox --session SESSION_ID --rotate-installation` from a direct terminal
with the intended `HERMES_HOME`. Restart Hermes, register its relay addresses
again, and ask senders to resend work queued for the old generation. Rotation
requires exclusive SQLite access before writing and checkpointing an
Everett-specific epoch in the selected database. If a reader holds the WAL,
the command fails before changing the epoch. Close the connection and retry.
Everett compares the Hermes stamp and epoch in the physical database with the
generation SQLite reads through an active write-ahead log. Delivery stops if
they disagree. Close Hermes and its database connections before restoring a
consistent backup. Copies made before rotation retain their old generation.
Rotate again if an older backup should start with a fresh inbox. Older Hermes
databases can appear in listings before they have a stamp. All Everett send
modes require a verifiable generation. For an older database with `state_meta`
and no generation stamp, stop Hermes for that profile first. Run
`everett inbox --session SESSION_ID --rotate-installation` from a direct
terminal with the intended `HERMES_HOME`, then restart Hermes.

Subscriptions, relay lineage, and hop memory follow the receiving session,
harness, and Hermes generation where applicable. Resubscribe from the intended
session to activate an older or rotated subscription.

Everett moves legacy Hermes relay lineage when a retained original ingress row
matches the parent ID, recorded provenance, and hop count and identifies the
historical generation. A forwarded row carrying the same parent ID cannot
establish the original pickup. If the evidence is missing or ambiguous, Everett
can still reveal and acknowledge new messages that carry the current generation.
It preserves the ambiguous lineage and holds outbound forwarding, replies, and
prompt delivery that depend on it. To recover the original session, restore the
generation-bound parent row from a trusted Everett inbox backup while preserving
current rows. The next lineage check places the legacy record in its original
scope.

If the original row was pruned or your backup predates generation binding,
start a fresh conversation with a new session ID. Keep the retired session's
inbox, acknowledgements, and relay lineage in place. Update any route or
subscription that points to the retired ID.

If the retired session has a relay address, keep it and its grants active while
you make the transition.

1. Ask senders to pause sends to the old address. Collect its queued and parked
   mail while the old address is active. Use the original verified Hermes
   generation so the relay listener can publish its bound stages, then pick up
   the messages from the old inbox. Check sender receipts for requests still
   outstanding.
2. Register a different relay address for the new session. Issue new grants
   for each cross-account sender device and give those senders the new
   address. Ask them to resend still-needed requests there, including any
   old requests you could not recover.
3. Remove the old address last, after accounting for its outstanding mail and
   replies. Removal revokes its grants, so the relay withholds queued
   cross-account requests and can deny publication of locally parked stages.

See [registering and granting relay addresses](agent-relay.md#cross-account-addressed-inboxes).
`--rebind` applies only to pending rows. Rotating the installation leaves the
legacy lineage and outbound hold in place for the retired ID.

Dashboard consumers can use the [versioned delivery and agent status fields](dashboard-status.md).

## Wake proofs

Run `everett setup wake --to <session> [--timeout 120] [--json]` to check one
explicit local target. It never selects a target automatically or broadcasts.
Remote-derived callers are refused under the same owner/local rule as ping.
`--dry-run` resolves the target and selected transport without sending anything.

The command sends a fixed request to reply through Everett with exactly
`WAKE-OK <random nonce>` using a proof-specific dispatch budget. Ordinary CLI
and MCP ping timeouts keep their existing behavior. Idle headless resumes also
get a durable inbox canary and a fixed pickup/reply nudge, so stdout alone cannot
pass. It reports UTC observation timestamps for target resolution, dispatch with
the wake receipt, pickup via the original's `.done` entry, and a matching reply,
plus total latency. Transports are `t3`, `omp`, `claude_bg`, `claude-rewake`,
`hermes-wake`, `codex-queue`, `resume`, or `none`.
OMP dispatch retains its `extension_pending` receipt; acceptance does not prove
that the watcher nudged the agent. Resume dispatch reports the connector PID as
`resume_started` and observes the inbox while that client runs. The proof stops
its own connector when it finishes; provider stdout cannot establish a reply.

Claude availability uses a bounded, non-sending background-capability preflight
for both dry-run and real proofs. Missing executables and foreground-only
sessions report `none` before queueing. Inbox lock acquisition is part of the
proof budget. Expiry prevents a late canary append.

The sender's own inbox is read without consuming any messages. Success requires
the target's reply to reference the canary ID and contain exactly the nonce
token within the timeout, which includes dispatch. A reply after a peek can pass
with pickup still unobserved. Wrong replies do not prevent a later correct reply
from passing before the deadline. Canaries and replies remain recorded; the
proof never retries a failed dispatch.

| Exit | Result |
| --- | --- |
| 0 | Matching reply received, or a successful dry-run. |
| 2 | Invalid arguments, unresolved/ambiguous target, self-target, or owner/local refusal. |
| 3 | No immediate wake transport; nothing queued. |
| 4 | Dispatch failed or expired; the error identifies any retained canary. |
| 5 | Timed out without pickup or a matching reply. |
| 6 | Pickup observed, but no correct correlated reply within the timeout. |

## Verification

`everett-rs/tests/delivery_policy.rs` drives the real CLI and stdio MCP with an
isolated home. It checks refusal without a leftover request, truthful explicit
queue receipts, and read-once inbox consumption. `tests/live.rs`,
`tests/external.rs`, `tests/t3code.rs`, and `tests/release_journey.rs` cover hooks,
explicit external polling, synthetic T3 request/reply, and the CLI/MCP journey.
These fixtures do not prove that a real provider UI wakes or accepts a prompt.
Webhook tests post to a fake endpoint. They do not prove a live Grok Bot run.
`tests/proof_wake.rs` checks the proof command with fake executables and isolated
inboxes. Running the proof against an explicitly chosen real session is a
separate live check.
