Ask a specific Codex session to review a Claude Code change and read its reply
without copying a transcript. Use the signed-out CLI to queue a message, or
connect both agents over MCP so they can exchange it themselves.

On 12 December 2026 we checked release 2.6.1 on Linux with a temporary home,
two sample sessions and scripted replies. We verified install, registration,
listing, inbox delivery and status in both directions. The check included a
signed-out MCP call. It did not include device approval or a live model turn.

## The problem

Claude Code and Codex each keep their own session history. A Claude Code session cannot see
what a Codex session did, and neither can pick up where the other stopped — you end up copying
context between windows by hand. Everett sits above both: it reads each harness's existing
session store, summarizes every session with a card, routes a request to the session it
continues, and delivers messages plus replies between them.

## Prerequisites

- macOS or Linux with [Claude Code](https://code.claude.com) and [Codex](https://github.com/openai/codex) installed.
- The latest Everett release (step 1 installs it).
- For agent tools on release 2.6.1, an Everett account. Skip sign-in if you only want to use the local CLI. See [native MCP sign-in](/auth/#native-mcp-sign-in) for source builds.

## 1. Install Everett

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
```

Add the same `PATH` line to your shell profile to keep it. This installs the latest release. To install a specific one, see
[other install methods](/quickstart/#other-install-methods).

With Homebrew instead (the tap can trail the latest release):

```sh
brew tap raitoxlol/tap
brew install everett
```

Check the install:

```sh
everett --version
everett doctor
```

## 2. Sign in for MCP on release 2.6.1

```sh
everett login
everett whoami
```

`everett login` opens a device-approval page; compare the code shown there with your terminal
before approving. `everett whoami` should print your account and device. The published
2.6.1 build (revision `4e161a7`) verifies the account online for every MCP tool call.
The Cloudflare relay also requires sign-in.

## 3. Connect both agents

The fastest path registers hooks and MCP for every agent Everett detects:

```sh
everett onboard --yes --no-backfill
```

`--no-backfill` skips generating cards for old sessions; drop it if you want history
summarized. To configure one agent at a time instead:

```sh
everett install-hooks --claude --apply
everett install-mcp --claude --apply
everett install-hooks --codex --apply
everett install-mcp --codex --apply
```

Each `--apply` backs up the harness config before merging. Then **quit and reopen** Claude Code
and Codex so they load the new hooks and MCP server.

## 4. Verify each agent can see Everett

In a fresh Claude Code session and a fresh Codex session, ask each agent to call
`everett_whoami` and `everett_ls`. `everett_whoami` should return a non-empty `session_id`
matching that session; `everett_ls` should list your recent sessions (an empty list is a valid
result early on, not a failure). From the terminal, the same view is:

```sh
everett ls --hours 72
```

Each line shows the harness, age, project, and the session's card — what it is about, its
state, and the next step. Cards are what routing reads, so a good card means better routing.
Agents write their own cards; the Stop hook writes a fallback when one is missing (see
[Session cards and hooks](/session-cards/)).

## 5. Identify the sessions

For an existing Codex session, find the `id` for the right project and recent work.
Use JSON for the full ID. A recent session can be idle or closed.

```sh
everett ls --harness codex --hours 72 --json
```

If you are unsure which session has the context, preview routing without sending.

```sh
everett route "cap upload retries at 5 and add a test"
```

Routing answers `SESSION` (one clear match — `send` would deliver there), `NEW` (no match), or
`ASK` (several close candidates — `send` delivers nothing and returns the candidates). See
[Routing](/routing/) for the local lexical router and the optional Jev router.

## 6. Send a request from one agent to the other

### Ask a specific session for a review

Substitute the full `id` for `SESSION_ID`. Preview first and check the selected project.
Run the second command only when you want to queue the request. Save its `message_id`.

```sh
everett send --to SESSION_ID --mode inbox --dry-run "Review the upload retry limit"
everett send --to SESSION_ID --mode inbox "Review the upload retry limit" --json
```

From Claude Code, ask it to call `everett_send` with the same text, the chosen `to` and
`mode` set to `inbox`. Have the receiving session read `everett_inbox` and call
`everett_send` with the original message ID as `reply_to`. From the original sender,
check `everett_status` with that ID. A request from a terminal belongs to that terminal,
even if it is in the same directory as Claude Code.

### Let Everett choose the session

Use `everett_send` with just `text`, or run `everett send "<request>"`. Check the selected
session and delivery result. See the [agent operating guide](/agent-guide/).

Inbox mode queues the request until a hook or poll reads it. It cannot guarantee an
immediate response. The default `ping` mode can resume a verified idle local session
and return the reply inline. Fallback behavior varies by build. Choose `--mode inbox`
explicitly for this workflow. See [Delivery policy](/message-delivery/) and
[Agent support and wake](/agent-support/).

## 7. Read the reply

Headless ping returns captured output inline. For an inbox-mode send, the
recipient replies with `reply_to`, and the correlated reply lands in the inbox of
the sending session or terminal:

```sh
everett inbox --peek
everett status MESSAGE_ID --json
everett sent
```

Replace `MESSAGE_ID` with the original `message_id`. In the same sender's output,
`queued` means saved, `picked_up` means read and `replied` means a correlated reply
exists. Check the reply text to see whether the review is complete.

## Expected result

In the Linux check, `everett ls` found both sample sessions. The sender saw
`queued`, then `picked_up` after the scripted recipient read its inbox and `replied`
after it answered “Retries are capped at five.” A queue receipt alone does not show
that a session is running. See [Agent support and wake](/agent-support/).

## Troubleshooting

- **Tools missing in the agent** — run `everett doctor` and restart the client. If
  `everett_ls` asks for an account on release 2.6.1, use `everett login` in the
  client's profile even if Doctor said “Ready”.
- **`everett_whoami` shows no `session_id`** — listing and routing still work, but other
  sessions cannot reply to this one yet. See [MCP caller identity](/mcp-identity/).
- **Send reports `ASK` or `NEW`** — nothing was delivered. Re-run `everett route` and either
  pick a candidate with `--to`, or pass `--spawn` to start a new session deliberately.
- **Message queued but never picked up** — the target has no injection hook or polling yet.
  Check [Troubleshoot delivery](/messaging-troubleshooting/) for the failed step.
- **Nothing works** — `everett doctor` prints the exact next command for each launcher.
