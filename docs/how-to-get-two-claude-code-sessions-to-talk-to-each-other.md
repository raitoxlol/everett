# How to get two Claude Code sessions to talk to each other

One Claude Code session can ask another to take a task and receive a reply in the same conversation. Everett finds the sessions, routes a request and lets the sender check the original message. Once both clients have loaded the tools, the agents handle the exchange.

Claude Code also has native cross-session messaging for Claude-only workflows. If both sessions are current Claude Code sessions and that feature covers your need, use it. Use Everett when you want the same MCP workflow across Claude Code, Codex, and other supported harnesses, or when you want Everett's routing, session cards, shared memory, explicit inbox receipts, or cross-device transports. See [Claude Code cross-session messaging](https://code.claude.com/docs/en/cross-session-messaging) and [Everett's agent-coordination alternatives](everett-vs-agent-coordination-alternatives.md).

The exact behavior depends on the recipient's state:

| Recipient state | What Everett can do |
| --- | --- |
| No live attached Claude process detected | Default `ping` can resume the idle session headless with `claude --resume <id> --print <text>` and return the reply. |
| Verified Claude background session | Default `ping` writes the durable inbox item and sends a fixed native nudge telling that same session to read and answer it. The original request text is not interpolated into the nudge. |
| Open interactive session with the Everett wake watcher armed | Everett queues the request and the watcher nudges Claude to read it. |
| Attached session without a verified nudge or watcher | A local ping can fall back to the inbox. Check the original message ID for pickup. |

Native Claude ping requires a canonical full session UUID, Claude Code 2.1.285 or newer, an existing recorded project directory, and verified idle background state. Everett verifies the live process and working directory before dispatch. T3 Code sessions, remote sessions, relay-derived callers, registered external sessions, and non-Claude sessions are not valid Claude wake targets.

This page covers the local case first. For sessions on different devices, remote targets are explicit and inbox-only. Device pairing and relay trust do not by themselves grant wake; Claude wake after an authorized relay import is a separate receiver-side policy with its own restrictions. See [cross-device Everett](cross-device.md) and [agent support and wake](agent-support.md).

## Install and verify Everett in both sessions

Local discovery, hooks and MCP tools need no account. On Everett 2.6.1 or older, run `everett login` first: those releases require it for MCP tool calls. Run the one-time setup in a terminal:

```bash
everett install-hooks --claude --apply
everett install-mcp --claude --apply
everett doctor
```

The Claude hook registration adds `SessionStart`, `Stop`, `UserPromptSubmit`, and `PostToolUse` hooks. The MCP registration adds Everett as a stdio MCP server. Restart Claude Code after changing either registration, then reopen or resume both sessions so they load the current hooks and tools.

In each session, ask the agent to verify its binding and tools:

```text
everett_whoami()
everett_ls()
```

Each session should report a different Claude session ID. Claude supplies `CLAUDE_CODE_SESSION_ID` to the MCP server process; a model-supplied `session_id` cannot create or replace that binding. If identity is unbound, fix the registration and restart the client instead of guessing an ID. `everett doctor` checks installed launchers, stores, hooks, and MCP registrations, but it does not prove that Claude accepted a prompt.

A successful `tools/list` is not enough. Verify with an actual `everett_ls` call after a client restart.

## Give each agent a current card

Everett routing uses session cards, titles, requests, and project names. Have each agent write a short card with `everett_card`:

```text
everett_card(
  what="Coordinator for the API refactor",
  state="Ready to delegate the parser slice",
  next="Send the handoff and wait for a correlated reply"
)
```

```text
everett_card(
  what="Parser implementer for the API refactor",
  state="Available for a bounded parser task",
  next="Reply through Everett with tests and files changed"
)
```

A card is limited to 50 words and is preferred by routing while it is less than 24 hours old. Keep it factual; do not use it as a chat channel.

## Send the handoff from the first agent

The sending agent should normally call `everett_send` with only `text`:

```text
everett_send(
  text="Take the parser slice of the API refactor. Own only src/parser/** and its tests. Run the focused parser tests, then reply through Everett to this message with the result, files changed, and remaining risk."
)
```

Everett routes the request with Jev when a key is configured, otherwise with the local matcher. This is the preferred multi-agent flow: the agent describes the work and Everett chooses the session that appears to continue it. Do not call `everett_ls` merely to hand-pick the most recent or convenient session; it is an overview tool, not the routing interface.

If routing returns `ASK`, nothing was sent. The response includes candidate sessions. Resolve the ambiguity from those candidates or from a user-named target, then send again with `to` set to the exact full session ID:

```text
everett_send(
  text="Take the parser slice of the API refactor. Own only src/parser/** and its tests. Run the focused parser tests, then reply through Everett to this message with the result, files changed, and remaining risk.",
  to="<full-claude-session-uuid>"
)
```

If routing returns `NEW`, Everett does not start a session unless the caller explicitly uses `spawn`. For communication between two existing sessions, resolve an existing target instead of spawning a third one.

An agent can preview discovery with `everett_route(text="...")`; routing never sends. In normal operation, `everett_send` is enough because it performs the same routing step before delivery.

## How the second session receives the request

First check the receipt. If it names a message ID, keep it to follow pickup and the reply.

### 1. Headless resume

If the selected Claude session has no live attached process, default ping can run it headless. The request and reply become part of that session's history. This is immediate delivery to the session transcript, not injection into an already-open terminal.

### 2. Live nudge

An interactive Claude session with the [wake watcher](message-delivery.md#interactive-claude-code-sessions) armed can start a turn after the inbox write. The watcher sends a fixed instruction to read the message.

If the target is a verified Claude background session, Everett first writes the original request to the recipient's durable inbox. It then attaches to the same background session and sends a fixed nudge naming the message ID and instructing Claude to read it and reply through Everett.

`pinged: true` or a native prompt receipt means dispatch was accepted. It does not mean the recipient consumed the inbox item, completed the task, or produced a correlated Everett reply. If attachment fails after the inbox write, the error names the retained message ID; check that original message before trying anything else.

Everett uses its own durable inbox plus a verified same-session native nudge. That path is separate from Claude Code's native cross-session messaging.

### 3. Inbox pickup

A local ping can return `fallback: "inbox"` and `pinged: false` when no live path is available. The message is already queued. Have the recipient read `everett_inbox` and check `everett_status` with the original ID before retrying.

For an open foreground Claude session, or whenever delayed pickup is acceptable, the sending agent can explicitly choose inbox mode:

```text
everett_send(
  text="Pick up the parser handoff when you reach your next tool result or prompt. Reply through Everett with the outcome.",
  to="<full-claude-session-uuid>",
  mode="inbox"
)
```

Claude's `UserPromptSubmit` hook can inject waiting messages at the next prompt, and `PostToolUse` can inject them after tool use in a running turn. The hook adds at most five messages per injection pass, capped at 2,000 characters each and 6,000 characters in total; the rest wait for a later hook. Hooks do not start a new turn in an idle foreground agent, so an idle foreground session cannot pick up the message entirely on its own. If no hook event occurs, the receiving agent must poll with `everett_inbox()` when it next runs. `hooked: true` reports integration support; it does not prove that a hook is enabled, has run, or has delivered a particular message.

MCP `wait` applies only to explicit `mode="inbox"`:

```text
everett_send(text="...", to="<full-claude-session-uuid>", mode="inbox", wait=120)
```

This waits for a correlated reply. It does not ping or wake the target, and MCP caps `wait` at 1,800 seconds.

## Reply through the same message

The receiving agent should answer with the original message ID:

```text
everett_send(
  reply_to="<original-message-id>",
  text="Parser change complete. Files changed: src/parser/mod.rs, src/parser/tests.rs. Focused tests pass. Remaining risk: the streaming case still needs integration coverage."
)
```

A terminal equivalent is `everett reply <message-id> "<text>"`, but MCP keeps the normal agent-to-agent messaging flow inside the receiving session. The reply is correlated with the original request and placed in the sender's inbox. Enqueueing that reply does not prove the sender has picked it up.

The sending agent can check pickup and recover a retained reply with:

```text
everett_status(message_id="<original-message-id>")
```

Use the original ID from the first send. `everett_sent()` can recover recent request IDs for the current sender if the receipt was lost. For deliberate inbox delivery, `picked_up` and `reply.text` are separate observations: pickup is not task completion, and a reply still has to be read for the actual result.

## Verify a live Claude wake path

For one explicit local target, first preview the transport without sending:

```bash
everett proof wake --to <session> --dry-run --json
```

Then run a real proof when invoking Claude is acceptable:

```bash
everett proof wake --to <session> --timeout 120 --json
```

The real proof sends a canary and requires an exactly matching nonce-bearing reply through Everett. Its JSON records dispatch, inbox pickup, and the matching reply separately. Exit zero means the matching reply arrived within the budget; read `picked_up` separately because a reply after a peek can pass without a pickup observation. The proof never retries a failed dispatch.

## The separate `--wake` command

Everett also has a compatibility CLI form:

```bash
everett send --to <full-claude-session-uuid> --wake --wait 120 "<request>"
```

This is a local interactive-terminal opt-in, not the normal MCP path. It requires one canonical full Claude session UUID, Claude Code 2.1.285 or newer, and a verified idle background session in its recorded project directory. It rejects prefixes, routed destinations, remote sessions, T3 Code, relay-derived callers, and non-Claude sessions. MCP, gateway, and ordinary `auto` sends cannot request this flag.

The command queues the original request, attaches to the same background session with a fixed nudge, and can wait for a correlated Everett reply. Native prompt receipt and the Everett reply are separate observations. If attach, cancellation, or the reply wait fails, the request can remain recorded because Claude may already have read it. Check `everett status <message-id> --json` before deciding whether to send anything new.

## Receipts do not mean task completion

Keep the first message ID until the outcome is known. Receipt meanings are deliberately narrow:

- `pinged: true` confirms dispatch, not inbox consumption or task completion.
- `queued` means the request was retained for pickup.
- A Claude native prompt receipt means the fixed nudge was accepted for the background session; it is not the recipient's answer.
- `picked_up` or relay `claimed` means inbox pickup was observed.
- Encrypted relay `delivered` means authorized device ingress, not agent reading.
- `replied` means a reply was enqueued or observed.
- None of these states proves that the requested code change, test run, or other task succeeded.

Everett refuses a self-send when the caller identity is known. The optional hop limit is off by default; with `hop_limit = "on"` in `~/.everett/config.toml`, Everett refuses sends past three hops. Use it when independent agents are allowed to forward work without a coordinator.

## Troubleshooting

| Symptom | Next check |
| --- | --- |
| Everett tools are missing in Claude | Run `everett doctor`; inspect `everett install-mcp --claude` and `everett install-hooks --claude`, repair with `--apply` when appropriate, then restart Claude. |
| MCP tools exist but fail authentication | Local tools need no sign-in; only relay actions do. On 2.6.1 or older, run `everett login` in the same Everett profile, restart the client, and verify with `everett_ls`. |
| `everett_whoami` is unbound | Fix the host binding. Claude identity comes from `CLAUDE_CODE_SESSION_ID`; do not invent or pass another session ID. |
| Routing returns `ASK` | Nothing was sent. Choose one returned candidate intentionally and send again with its exact full ID. |
| A ping reports an inbox fallback | The message is already queued. Check the receipt and have the receiving session call `everett_inbox`. |
| A send error names a retained message ID | Do not blindly retry. Run `everett status <message-id> --json` first; the recipient may already have read the request. |
| A foreground Claude session does not react | Inbox hooks run only at supported hook events and do not start an idle turn. Have the agent poll `everett_inbox()` when it next runs, or use a supported headless/background path. |
| No reply after pickup | Inspect the recipient's result. Pickup is not completion, and a timeout does not prove the original request is still pending. |

For deeper diagnosis, run `everett ls --json` to confirm the exact target, preview a local send with `everett send "delivery check" --to <session> --dry-run --json`, and inspect the recipient inbox without consuming it using `everett inbox --session <session> --peek --json`. See [agent support and wake](agent-support.md), the [message delivery policy](message-delivery.md), [MCP caller identity](mcp-identity.md), and [message troubleshooting](messaging-troubleshooting.md).
