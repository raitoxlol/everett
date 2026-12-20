# Troubleshoot message delivery

Use this guide when a session is missing, a send fails, or a queued request has
no reply. Keep the message ID from the first attempt until its outcome is known.

## Diagnose the failed step

Run `everett connect relay diagnose` for an offline JSON snapshot. The terminal command
works while signed out and with the receiver stopped. MCP clients using `--all-tools` can get
the same snapshot with `everett_agent_relay(action="diagnose")`. The snapshot is
local. Since 2.7.0 the diagnostic tool works [signed out](auth.md#native-mcp-sign-in).

The snapshot reports the receiver's held local leases, cached credential and
key-file presence, external registration counts, webhook configuration and retry
counts, and cached outgoing and encrypted ingress counts. `cached` or `present`
does not prove current server registration or authorization. `running` means
the local receiver holds its leases with a matching cached identity; it does not
prove that polling succeeds. Webhook configuration does not prove endpoint
acceptance. Bearer files are never opened by diagnostics.

Each cache or registration scan examines at most 256 directory entries. Private
JSON reads are capped at 256 KiB per file; receiver capability status has its
own smaller bound. Unsafe, oversized, or malformed records count as unreadable
and remain untouched. `truncated: true` means counts are partial. Cached queue
counts include all stored accounts. Expired encrypted ingress can still be
recoverable after an earlier delivery, so diagnosis does not delete it.

Output excludes message text, identifiers, webhook URLs, bearer paths, and
credential values. CLI diagnostics do not create or modify state. MCP uses its
normal call-metadata log; the diagnostic handler does not change relay state.
Use the checks below when you deliberately need a launcher probe or a remote
observation.

1. Run `everett --version` on each computer involved.
2. Run `everett setup doctor` on the sender and recipient. Check the reported executable,
   session stores, hooks, and MCP registrations. Doctor probes local launchers;
   it does not prove a provider received a prompt.
3. Run `everett ls --json` to find the exact target. For older sessions, run
   `everett --hours 168 ls --json`.
4. Preview a local send with
   `everett send "delivery check" --to SESSION --dry-run --json`.
5. If a request already exists, inspect the recipient's inbox with
   `everett inbox --session SESSION --peek --json`. A peek leaves messages unread.

For a remote destination, use `everett status --peer PEER MESSAGE_ID` with the
original peer and message ID. SSH status can import a correlated reply into the
sender's inbox. Hosted relay status queries signed observations. These commands
contact the selected peer or service, so they are not offline diagnostics.

| Observation | Meaning and next action |
| --- | --- |
| `fallback: "inbox"` or `QUEUED, NOT PINGED` | The request is already in the local inbox. Follow the original message ID with `everett status`. |
| Remote send refused with nothing queued | Check the destination, then explicitly select `--mode inbox`. |
| `status` cannot read an inbox or its acknowledgements | Restore file access and check the same ID. A read failure leaves pickup or reply unknown. |
| Dry-run has `command: null` | T3, OMP extension, and Claude background pings use a nudge. Check `transport`; do not substitute a provider resume command. |
| `queued: true`, `delivered: false` locally | The inbox has accepted the request. Check enabled hooks or have the target read its inbox. |
| `pinged: true` | Dispatch was accepted. Check pickup and a correlated reply separately. |
| OMP reports `extension_pending` and `pinged: false` | A live extension transport accepted the inbox item. A nudge and reply remain unconfirmed. |
| Remote state is `unconfirmed` | A local retry record exists, but server queueing is unconfirmed. Do not create a replacement request blindly. |
| `posted: false` | No enqueue acknowledgement was recorded locally. This does not prove the server never accepted the request. |
| Hosted state is `delivered` or `claimed` | Respectively, authorized device ingress or inbox pickup was observed. Task completion remains unconfirmed. |
| A send error names a retained message ID | Inspect that original message before retrying. The recipient may already have read it. |
| State is `expired` | The transport retention period ended. Check for an earlier pickup or reply before intentionally sending a new request. |

A saved authenticated reply keeps the status `replied` after request expiry.
An expired unconfirmed request no longer carries a retry instruction. Status
still checks the current account and peer; it does not rewrite the receipt.

See [message delivery policy](message-delivery.md) for receipt semantics and
[cross-device peers](cross-device.md) for SSH status and retry behavior.

## Check transport compatibility

Use the [agent support table](agent-support.md) for the current capability of each
harness. A process being alive does not establish a supported wake transport.

An idle local Codex session can be pinged outside a Git repository. If a new
headless Codex run cannot create its private reply file, check that Everett's
home is in a trusted location on a filesystem that supports private permissions.
See [Headless Codex](message-delivery.md#headless-codex).

T3 pings require the owning thread and the T3 CLI. Resume the thread through T3;
a provider CLI resume would fork its context. OMP requires a fresh extension lease
bound to the live process. Attached Claude pings require a full session UUID, an
existing project directory, and a verified background session. The preview checks
target metadata; `everett setup wake --to SESSION --dry-run --json` also performs
the proof command's bounded transport preflight.

Registered external sessions use explicit inbox delivery. Remote-derived callers
remain inbox-only. For Cloudflare, both computers need the selected account,
registered device keys, the required peer trust, and a running receiver. Use
`everett connect relay whoami` to verify the selected hosted identity. This contacts the
service. Follow [Cloudflare setup](cloudflare-native.md) and [account repair](auth.md)
before changing issuer or relay settings.

## Migrate an older registration

Inspect registrations before applying a repair. Run `everett setup hooks` and
`everett setup mcp` without `--apply`. Keep other servers and unrelated settings.

If a registration still calls the retired Python package, use
`everett setup hooks --apply` and `everett setup mcp --apply`. For an existing
Claude MCP launcher, use `everett setup mcp --claude --repair --apply` to save a
backup and repair its entry. Select the corresponding harness flag for other
clients. Restart the affected client, then run `everett setup doctor` again.

In a local interactive wizard, press `l` at the account screen to continue with
local setup. Applying local hooks and MCP registrations does not sign into a
harness provider. Restart the selected agents and verify the loaded Everett tools.

Do not copy credential files into a report or another computer. Credential
revocation, key rotation, account migration, and production receiver restarts need
their own deliberate operation. See [accounts](auth.md) for their distinct effects.

## Verify pickup and a correlated reply

For one explicit local target, run
`everett setup wake --to SESSION --timeout 120 --json`. This sends a canary and
asks the target for a nonce-bearing reply. The command can invoke the target's
provider. Its JSON records dispatch, pickup, and the matching reply separately.
Exit zero with `dry_run: false` proves the matching reply arrived within the budget;
read `picked_up` separately because a reply after a peek can pass without a pickup
observation. See [wake proof exit codes](message-delivery.md#wake-proofs).

For a deliberately queued path, send once with
`everett send "reply with delivery-check" --to SESSION --mode inbox --json`.
Have the recipient read that message and run
`everett inbox reply MESSAGE_ID "delivery-check"` from its bound session. From the
sending session, run `everett status MESSAGE_ID --json` with the original ID.
Check `picked_up` for inbox pickup and `reply.text` for the answer. Status
can show the reply after an inbox read, for as long as Everett retains both
records. For a remote target, use `everett status --peer`.
An enqueue receipt, HTTP success, process heartbeat, or provider acceptance alone
does not pass this check.

Record the binary versions, target, transport, original message ID, receipt state,
and correlated reply. Exclude tokens, credential contents, and private message
bodies from shared diagnostics.
