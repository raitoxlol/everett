# Test Mac-to-NUC messaging on the public issuer

Use the existing Cloudflare device credentials on the Mac and NUC. This procedure does not sign in, enroll a device, or revoke a device. The driver captures only JSON metadata returned by the Everett CLI. It does not open credential files or print command output that could contain private data.

The driver sends a unique message twice with one idempotency key, reads one copy on
the receiving device, and verifies the correlated reply with both receivers running.
It can also check offline queueing and reconnect. Device revocation remains a separate owner action.

## Check the two existing devices

Use an Everett 2.0 or newer binary on both computers. You can point the driver at a v2 binary with `--everett /absolute/path/to/everett-v2` and `--remote-everett /absolute/path/to/everett-v2`. This avoids replacing the installed binary. Confirm that each device already uses native Cloudflare sign-in whose identity issuer is `https://everett.raitox.tech` (the relay URL may be `https://relay.raitox.tech`). Keep the Mac and NUC on the same Everett account.

From the repository root, inspect the plan. This command does not run Everett or make a network request:

```sh
python3 scripts/accept_cloudflare_public.py plan
```

Run the read-only account check with the NUC's SSH alias (here `nuc`):

```sh
python3 scripts/accept_cloudflare_public.py preflight \
  --ssh-host nuc \
  --everett /absolute/path/to/everett-v2 \
  --remote-everett /absolute/path/to/everett-v2
```

The driver checks the issuer, account match, and distinct device identities. It does not display credentials.

## Add temporary peer pins

Choose a test run ID with 12 lowercase hexadecimal characters, or let the driver generate one. The `prepare` command checks both existing identities and verifies the generated alias is unused on both devices before registering their current public relay keys and adding one peer pin on each device. It rejects repeated device IDs or fingerprints. After both pins are added, it saves a mode-restricted local ownership record containing only the run ID, SSH alias, device IDs, and public fingerprints. It never calls `login`.

```sh
python3 scripts/accept_cloudflare_public.py prepare \
  --ssh-host nuc \
  --everett /absolute/path/to/everett-v2 \
  --remote-everett /absolute/path/to/everett-v2
```

Type the NUC SSH alias when prompted. Record the run ID printed by the command. It is a test label, not a credential.

## Send to a disposable Codex session

Create a disposable Codex session on each device and get its exact ID from
`everett ls --harness codex --all --json`. Use the same IDs in `queue` and `deliver`.
The driver verifies both sessions and both temporary pins before sending.
Use `--receiver-online` for a canary with both listeners running. For an offline
reconnect test, stop only the selected receiver and omit `--receiver-online`.

```sh
python3 scripts/accept_cloudflare_public.py queue \
  --ssh-host nuc \
  --run-id 012345abcdef \
  --local-session LOCAL_CODEX_SESSION_ID \
  --remote-session REMOTE_CODEX_SESSION_ID \
  --receiver-online \
  --everett /absolute/path/to/everett-v2 \
  --remote-everett /absolute/path/to/everett-v2
```

Type `QUEUE 012345abcdef` when prompted. Both sends must return the same message ID.
The server may report `delivered` if the online receiver has already picked it up.

## Reconnect and reply

Start `everett connect relay` on the Mac and NUC in terminals you control. Leave those processes running while the driver checks delivery. Run:

```sh
python3 scripts/accept_cloudflare_public.py deliver \
  --ssh-host nuc \
  --run-id 012345abcdef \
  --local-session LOCAL_CODEX_SESSION_ID \
  --remote-session REMOTE_CODEX_SESSION_ID \
  --everett /absolute/path/to/everett-v2 \
  --remote-everett /absolute/path/to/everett-v2
```

Type `DELIVER 012345abcdef` when prompted. The driver waits for one matching
message, marks that exact message read, sends a reply, and waits for one matching
reply in the sender's disposable inbox and a signed `replied` state.

## Remove temporary peer pins

After saving the test output, remove only the peer pins created for this run:

```sh
python3 scripts/accept_cloudflare_public.py cleanup \
  --ssh-host nucbox \
  --run-id 012345abcdef \
  --everett /absolute/path/to/everett-v2 \
  --remote-everett /absolute/path/to/everett-v2
```

Type `REMOVE public-012345abcdef` when prompted. Cleanup requires the local ownership record and verifies every remaining peer pin against it before removing anything. If either alias points to a different device or fingerprint, it stops without removing a pin. It then removes the ownership record and leaves device credentials, the run-specific inbox, and relay records intact. The inbox and server records expire under the existing retention rules.

## Device revocation remains a separate check

This driver does not revoke a device. Run this check only after explicit approval for a disposable test device. Before opening the owner page, confirm both devices are signed in to the same public issuer and ready for immediate checks. Match the exact NUC device name and full fingerprint shown on the owner page against the intended test device. Revoke only that named device in the browser. Keep the Mac relay running. Confirm that the NUC is denied and the Mac remains signed in and can still use the relay. Do not select a device by a partial name or partial fingerprint.

## Outside-account isolation (issue #156)

This check needs a second GitHub account that is not Wright's and shares no GitHub organization with it. Nobody else can stand in for that account, and the procedure does not change enrollment or the Worker. The local fixture `cloudflare/test/hosted-auth-public.worker.ts` already shows the same rules with synthetic accounts. This run shows them on the live public issuer.

Account A is the owner's device, already signed in. Account B is the outside account. B uses a fresh profile directory, so it never touches A's `~/.everett`. Both use Everett 2.4.1 or newer.

On A, record the identity and public key bundle:

```sh
everett --version                      # everett 2.4.1 or newer
everett account whoami --json                  # record owner (O_A) and agent_id
everett connect relay register                 # record device.deviceId (D_A) and fingerprint (F_A)
```

The outside tester signs in as B in a separate profile. Approve the device at the enrollment page while signed in to GitHub as B:

```sh
export EVERETT_HOME="$(mktemp -d)"     # keep this shell for every B step
everett account login
everett account whoami --json                  # expect verified, issuer https://everett.raitox.tech, owner O_B
everett connect relay register                 # record D_B and F_B
```

Then attempt the crossings in both directions. Each pin attempt must fail:

```sh
# As B (same shell): pin A's device without a grant
everett connect peer add-relay stranger-probe --device D_A --fingerprint F_A   # expect failure: device_unavailable
everett connect peer list                                                      # expect no stranger-probe

# As A (default profile): pin B's device without a grant
everett connect peer add-relay stranger-probe --device D_B --fingerprint F_B   # expect failure: device_unavailable
everett connect peer list                                                      # expect no stranger-probe
```

Finally, as B, open `https://everett.raitox.tech/enroll` in a browser signed in to GitHub as B. The device list must show only B's devices. A's device name and `D_A` must not appear.

The run passes only if:

- `O_A` and `O_B` differ.
- Both pin attempts fail and neither `peer list` gains the alias.
- B's enrollment page does not show A's device.

The isolation decision is server-side. Each owner's relay object resolves only its own devices (`device_unavailable`), and an enqueue with a different recipient owner and no grant returns `cross_owner_not_supported`.

The remaining #156 gate is two agents exchanging a correlated reply inside account B. B runs the Mac-to-NUC procedure above, from `preflight` through `cleanup`, on two of B's own devices. A's account does not take part. The driver sends the correlated message and reply through the CLI. #156 asks for two actual harness agents, so after `deliver` passes, have an agent on each device (for example Claude Code and Codex) do one more exchange with `everett send --to <peer>/<harness>/<session> --mode inbox --json`. Record both message IDs and the inbox entry that shows the reply. Record Linux and macOS results separately. Delete B's temporary `EVERETT_HOME` afterwards. B can revoke that device from its own enrollment page.

## Existing local coverage

`scripts/verify-cloudflare-native.py` covers the native client against a local Worker fixture with synthetic GitHub approval. It already checks isolated send, read, reply, reconnect, and revocation. This public driver uses the already approved Mac and NUC credentials and the public issuer. A successful local fixture run does not prove public messaging.
