# Connect two computers through Cloudflare

The native adapter uses the configured Cloudflare identity issuer, an optional
relay base URL, and a custom device approval protocol. Interactive setup offers
account-free local registration or explicit sign-in through `https://relay.raitox.tech`.
Account identity stays `https://everett.raitox.tech`. Existing custom issuer
configuration is preserved and still used as the connect URL when `base_url` is unset.
The public service accepts GitHub accounts into separate relay namespaces. For local
registration without an account, use [local setup](auth.md#register-local-agents-without-an-account).
The local CLI and SSH peers work signed out. On release 2.6.1, MCP tool calls
require `everett login` even for local actions. See [native MCP sign-in](auth.md#native-mcp-sign-in)
for source builds. Cloudflare relay operations require login and online account verification.

The [2.1.0 release notes](https://github.com/raitoxlol/everett/releases/tag/v2.1.0)
record physical public Mac/NUC delivery, real idle Claude wake/reply, second-account
namespace isolation, foreign native pairing/revocation denial and independent revocation.
Hostile browser request replay remains covered by synthetic-provider runtime tests.

## Approve and connect each computer

On each new computer, choose sign-in during first-run `everett` setup or run
`everett login` explicitly. Local-only setup does not authorize relay operations.
For a custom deployment, set `EVERETT_AUTH_PROVIDER=cloudflare`
and `EVERETT_AUTH_ISSUER` to that deployment's identity origin, optionally with
`EVERETT_AUTH_BASE_URL` / `[auth] base_url` when the relay hostname differs, or the
equivalent `[auth]` provider and issuer settings. GitHub approval always continues on
the identity issuer, so the GitHub app callback stays on that host. Peer pins stored
against either public hostname remain valid after the connect URL changes. A custom
deployment can set `relay_aliases` / `EVERETT_AUTH_RELAY_ALIASES` to the origins that
name one relay; that list replaces the public pair. These are public configuration values. Do not copy a credential
file, relay keys or an existing device identity to another computer.

1. Install Everett on each computer and run `everett` to begin automatic onboarding.
   Open the printed approval URL on your phone or any browser. Compare the full code and device
   name, then approve the same Everett account. The terminal polls outbound HTTPS and verifies
   the server identity. It needs no incoming port or localhost browser callback.
2. Run `everett relay register` on both computers, then `everett relay devices --names`.
   Same-owner devices trust the authenticated Cloudflare directory automatically. No
   fingerprint exchange or local pin is required. Each device has independent Ed25519
   and X25519 keys. Same-owner key rotation is discovered through active bundle checks.
3. Keep `everett relay` running on both computers. The receiver uses push notifications and
   makes no recurring inbox requests while idle. If a send stays queued, run `everett relay diagnose`
   on the receiving computer and check that its receiver is running for that Everett profile.
   Temporary failures retain encrypted staging and retry with backoff.
   The CLI does not install a background service. Receiver-side Claude wake is disabled
   unless the receiving owner writes the exact local policy described below.
4. Send with `everett send "test request" --to 'Other Computer/codex/EXACT_SESSION_ID' --mode inbox --idempotency-key first-test --json`.
   Use the unique device name from the directory. Duplicate names and incomplete
   directories are rejected. An exact `id:DEVICE_ID` selector needs no label metadata.
   Read on the recipient with `everett inbox --session EXACT_SESSION_ID --json`, then run
   `everett reply LOCAL_MESSAGE_ID "test reply"`. Check on the sender with
   `everett peer status 'Other Computer' REMOTE_MESSAGE_ID`. Queued means retained by the relay;
   claimed means the recipient read its inbox; replied requires a signed reply observation.
5. Revoke that computer from the owner approval page, or self-revoke with
   `everett logout --revoke-device --json` after registration. Verify the revoked listener
   stops and the other computer remains signed in. Local logout alone does not revoke
   server authorization. SSH peer pairing remains an optional advanced transport.

For a new same-owner message, the receiving profile must discover the exact
harness and session ID, or admit the exact Claude session and sender through an
enabled [receiver policy](#optional-receiver-side-claude-wake). Otherwise the
message stays queued until expiry. The relay stores ciphertext in transit,
with visible routing metadata. Fingerprint checks, signed observations, idempotency,
private durable staging and the three-hop bound are shared with the existing relay.
Cloudflare keys, pins and retry records live under `.everett/relay-cloudflare` beneath
`EVERETT_HOME` or `HOME`. Retired backend state is never loaded. This setup covers same-owner
device messaging; cross-owner delivery is supported only through private, explicitly granted
inboxes. See [cross-account addressed inboxes](agent-relay.md#cross-account-addressed-inboxes).
SSH pairing remains independent.

An [owner-bound MCP gateway](gateway.md#inboxes-on-your-other-devices) can use
this relay to queue to explicitly shared inboxes on the same account. Unlike the
CLI example above, a gateway binding must use an exact
`id:DEVICE_ID/HARNESS/SESSION_ID` address, not a device name. The physical
public-relay checks above do not verify this gateway path.

### Recovery after a relay URL change

Encrypted ingress and outgoing retry records retain the exact normalized origin
that supplied the ingress or was selected for the outgoing attempt. Keep that origin configured to finish any
in-flight work. Peer aliases still apply when resolving peers for new sends.
An outgoing retry through a different origin fails even if the account and
device keys match.

The daemon preserves older ingress files that have no recorded origin. If the
server still returns the envelope as pending, the daemon stages that delivery
under the server's verified origin and can publish it normally. An accepted
legacy stage that the server no longer returns stays on disk for recovery.
Older outgoing records for directly addressed inboxes can retry against their
stored deployment. Other older outgoing records remain available as local
receipts, with automatic and explicit replay disabled. Before sending again
with a new idempotency key, check whether the original was delivered.

New inbox rows record the supplying origin and include it in the local ID hash.
A retry can reuse a matching row and its acknowledgement, including a row
written through a currently configured alias of the same relay.
Pickup observations and explicit relay replies use the supplying origin, even when the same account and device
can also sign in to another relay. Return to the supplying relay to finish
those operations. Older inbox rows without an origin remain locally readable
and claimable. They cannot produce hosted pickup observations or explicit
relay replies because their original deployment is unknown. When you return to
the supplying relay, the same caller, parent and reply text reuse the saved
encrypted reply even if the session card changed.

If a complete inbox row is corrupt, hook pickup reports the queue path and
line number, delivers valid rows, and records their acknowledgements without
compacting the queue. The corrupt row also blocks sends and replies to that
inbox. The daemon keeps any encrypted stage awaiting local publication.

To repair the inbox, pause writes and pickup for that session. Back up the
reported `.jsonl` file, then remove only the reported corrupt line. Keep the
session's `.done` file so previously delivered messages stay acknowledged.
Resume pickup and retry the failed send or reply. The daemon retries its
retained stage automatically.

A cross-owner delivery can commit on the sender before the recipient commit
finishes. The daemon retains the stage on an ambiguous expiry response from
an older relay. Once the recipient expires, it uses a dedicated RPC to check
whether the sender already committed delivery. If the sender version lacks
that RPC, the stage stays available for retry after the sender is upgraded.

## Optional receiver-side Claude wake

Wake is off by default. To allow a narrowly scoped Mac-to-NUC wake, create
`$EVERETT_HOME/.everett/relay-cloudflare/receiver-wake.json` on the receiving NUC
Keep `HOME` and
`CLAUDE_CONFIG_DIR` pointed at the normal Claude account. The policy is local to that
Everett profile and must name one canonical project directory, one full Claude session
UUID. Omit `sender_device_id` to allow eligible same-owner senders:

Create the file with owner-only permissions (`chmod 600 receiver-wake.json`).

```json
{
  "version": 1,
  "enabled": true,
  "allow": [
    {
      "session_id": "38cab978-79c0-4f42-9aee-5c30d8aa6e4c",
      "cwd": "/home/nuc/Projects/example"
    }
  ]
}
```

Use the actual session UUID and cwd reported by `claude agents --json`. An optional
`sender_device_id` narrows the rule to one device; `"*"` has the same effect as omission.
Cross-owner grants, external content, T3 sessions,
replies and SSH inboxes cannot enable wake. Import and durable inbox write happen first.
An active, missing or blocked Claude session remains deferred until message expiry.
A restart can retry a wake interrupted during validation, including the sender trust lookup.
If the directory sync fails after the attempt rename, the relay tries to restore the
previous deferred state under the ledger lock. After a successful rollback, the relay
continues the drain and can retry that wake later. A confirmed connector launch failure
returns the wake to deferred when the ledger write succeeds. The relay also defers when
Claude's delivery status for the target's short session ID explicitly says the prompt
was not sent. It accounts for terminal escapes and wrapped lines when reading that status.
If the relay exits after recording the attempt, either before launch or while the connector
runs, recovery marks the remaining attempt uncertain and suppresses automatic retry.
The relay also suppresses a retry if the connector ran and reported ambiguous delivery
or exited without a receipt.

The relay checks the origin that answered the final sender lookup, then rechecks Claude's
state and PID liveness before verifying the pending inbox row and local authorization.
The wake ledger omits the import origin. After a lasting relay switch that preserves the
owner and device IDs, an older deferred wake uses the new relay for its sender lookup.
It compares the inbox and authorization revisions again after recording the attempt.
Claude, the inbox, and local authorization can change independently between their last
checks and attachment. The relay checks PID liveness again at attachment, and those
external checks and attachment run as separate operations.
Prompt receipt still does not prove a model reply. The Mac-to-NUC acceptance boundary is
the correlated reply arriving in the Mac sender session's inbox; the physical acceptance
commands remain a separate device check.

`receiver-wake.json` applies to one Claude session. It does not wake a registered
Grok Bot or OpenAI dot. Those inboxes use `receiver-webhook.json` in this same
relay directory. See [Grok Bot webhook wake](grok-bot.md#wake-a-grok-bot-with-a-webhook-routine).

### Real public-relay receiver acceptance

`scripts/accept_receiver_wake.py` runs the actual Mac-to-NUC acceptance journey against
the public Cloudflare relay. It expects the already released Mac CLI and existing isolated
Mac public profile, the candidate NUC CLI and its isolated public profile, pre-enrolled
same-owner device identities with reciprocal exact fingerprint pins, and two real idle
Claude background sessions on the NUC: one allowed session and one separate session for
the deny-path probe. The caller supplies the full UUIDs, canonical cwd, pinned IDs and
fingerprints, and an existing SSH alias. The script does not enroll devices, install
binaries, or read/copy credentials. A blocked, missing, busy, or unobservable Claude
session is a preflight failure before policy installation or listener startup.
Pass the exact existing Claude CLI path; the runner uses it for `claude agents --json`,
records its resolved path without querying a provider, and prepends its directory to the
owned NUC relay listener's `PATH` while retaining the system path.

Run from the repository on the Mac with a new path under an owner-only directory:

```sh
python3 scripts/accept_receiver_wake.py \
  --nuc-ssh nucbox \
  --mac-binary /ABS/PATH/TO/released-mac-everett \
  --nuc-binary /ABS/PATH/TO/candidate-nuc-everett \
  --nuc-claude-binary /home/nuc/.local/bin/claude \
  --nuc-sha256 EXPECTED_CANDIDATE_SHA256 \
  --source-commit FULL_CANDIDATE_SOURCE_COMMIT \
  --mac-device-id MAC_DEVICE_ID --mac-fingerprint MAC_FINGERPRINT \
  --nuc-device-id NUC_DEVICE_ID --nuc-fingerprint NUC_FINGERPRINT \
  --session-id ALLOWED_CLAUDE_UUID --denied-session-id DENY_PROBE_CLAUDE_UUID \
  --cwd /home/nuc/Projects/example \
  --manifest /path/in/owner-only-directory/receiver-wake-run.json
```

The runner checks profile ownership, both live Claude fixtures, exact peer pins and the
disabled default policy. It then installs one exact temporary rule, starts only its own
relay listeners, sends one unique public inbox request without sender-side wake, retries
the same idempotency key before and after an owned NUC listener restart, and verifies one
unchanged receiver job plus the exact real Claude reply in the Mac `human` inbox. A
separate unique request targets the real deny-probe session and must reach the NUC inbox
without creating a wake job, changing that session, or returning a reply. This second
request is required to prove denial; a missing deny fixture cannot pass acceptance.

The owner-only manifest records phases, exact IDs, message correlation, listener PIDs,
cleanup outcomes, the declared candidate source commit, and SHA-256 hashes of both binaries.
It also compares the NUC project tree before and after the probes and fails if tracked or
untracked project state changes. The candidate NUC hash must match the explicit
`--nuc-sha256` value before any mutation.
Pass explicit binary paths because
candidate build directories can change even when their names do not. The runner stops only
listeners it started and restores the policy only while its installed file identity and
bytes remain unchanged. SIGINT, SIGTERM, and Ctrl-C run cleanup and cannot produce `passed`.
Positive/negative relay checks alone leave the run `incomplete`: full v2 readiness also
requires independently verified evidence that an existing draft in the native Claude
composer survives the wake journey. This runner does not synthesize that evidence or accept
a boolean assertion in its place. A failed or uncertain cleanup also returns `incomplete`;
inspect the manifest before manual recovery. Offline coverage is
`python3 -m unittest -v scripts.test_accept_receiver_wake`; that suite does not exercise
the public relay or replace the real-device acceptance result.

## Reproduce isolated local acceptance

The backend PR provides `cloudflare/test/native-fixture.mjs`. Install its pinned dependencies
and start `node /ABS/BACKEND/cloudflare/test/native-fixture.mjs serve 18791` on a free loopback port.
The fixture runs the production Worker, HostedAuth and OwnerRelay. Only outbound GitHub is
synthetic. It denies other outbound calls, keeps temporary state and adds no public test routes.

Build the debug Rust binary, then run:

```sh
python3 scripts/verify-cloudflare-native.py \
  --binary /ABS/everett/everett-rs/target/debug/everett \
  --fixture /ABS/BACKEND/cloudflare/test/native-fixture.mjs \
  --node /ABS/node \
  --issuer http://127.0.0.1:18791
```

The harness creates and removes isolated temporary homes. It checks separate approvals,
signed registration and pins, an offline encrypted send, idempotent retry, durable inbox
pickup, signed claimed/replied status, encrypted reply, independent owner revocation and
preservation of retired account files. It never reads real account files. Stop the local fixture
with Ctrl-C. This harness proves the local Worker/native contract on one machine.
The separately verified physical Mac/NUC journey used independent temporary identities,
interrupted the private fixture connection, verified queued delivery after reconnect and
revoked the NUC while the Mac remained active. Real GitHub and public-issuer delivery
still need separate acceptance.
