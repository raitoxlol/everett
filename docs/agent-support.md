# Agent support and wake

This reference summarizes current local-agent capabilities. A supported integration
does not mean every agent can be woken: inbox hooks run at hook events, while live
wake is opt-in and depends on the host's session context.

## Local agents

Everett discovers eight local harnesses and can start new sessions through
their installed CLIs. Headless resume starts a separate CLI run against an
idle session. Idle interactive Hermes sessions support headless delivery with
a verified database generation. Use `--mode inbox` to bind delivery through pickup.

| Agent | Session discovery | Inbox pickup in an open session | Wake an existing session |
| --- | --- | --- | --- |
| Claude Code | Claude project transcripts | `UserPromptSubmit`, `PostToolUse`, or MCP polling | Interactive sessions: an `asyncRewake` wake watcher armed at `SessionStart` and re-armed on `Stop` (Claude Code 2.1.3xx, installed by `everett install-hooks --claude`) can wake an idle session. Background sessions: native nudge. Compatibility `--wake`; optional receiver policy |
| Codex | Codex session transcripts | Supported Codex hooks or MCP polling | An open Codex TUI (Codex 0.174+) is pinged with `codex queue`, which submits a fixed inbox nudge as its next turn. An idle closed session is resumed headlessly |
| OMP | OMP session files | Everett extension watcher, agent start, tool results, or MCP polling | Attached idle OMP 18.12.2 wakes through its live Everett extension; local `ping`/`auto` requires a fresh per-session capability |
| Pi | Pi session files | MCP polling; the Pi extension binds identity and records activity | Interactive sessions: the Everett extension holds an `everett hook pi_wake_watch` watcher from `session_start` and starts a turn with `pi.sendMessage(..., {triggerTurn: true})` |
| Hermes Agent | Profile session databases | Default native plugin hooks surface validated message-ID notices at turn, tool-result, and verify events; call `everett_inbox` to read contents. Manual/portable MCP setups poll | Native plugin's opt-in `live_wake` sends ID-only nudges for local inbox messages when a session route is available; manual/portable MCP has no wake. Inbox delivery supports CLI and chat-platform sessions |
| Grok CLI | Grok session files | `PostToolUse` or MCP polling | No native wake; Grok CLI is separate from Grok Bot |
| Devin CLI | Devin database and transcripts | MCP polling; Devin hooks bind identity but do not inject inbox messages | No native wake |
| Muse Code | `session-index.db` plus `session.jsonl` logs | `UserPromptSubmit`, `PostToolUse`, or MCP polling | No native wake |

Hooks require installation and support from the running harness version. Pickup
behavior varies by integration: some hooks inject message contents, while native
Hermes hooks surface message IDs that the agent reads with `everett_inbox`. Hooks do
not start a new turn in an idle agent, except for the OMP extension watcher described in the
[delivery policy](message-delivery.md#attached-omp-sessions) and the native Hermes
plugin's opt-in, local-inbox `live_wake`. Shared Hermes hosts need a session route
key for that wake. `hooked: true` reports integration support, not an observed
pickup.

T3 Code is an overlay on its Claude, Codex, or Grok sessions. Everett discovers
those threads and sends a fixed inbox nudge through `t3 thread send` for local
`ping` and `auto` delivery. The owning thread and T3 CLI must be available.
Provider CLI resume is refused because T3 owns the resume point. Explicit inbox
delivery queues without a nudge. T3 dispatch acceptance does not prove inbox
pickup or a reply. Actual T3-client acceptance remains separate from the
synthetic CLI/MCP tests.

## Cloud agents

| Agent | Connection and delivery | Wake |
| --- | --- | --- |
| OpenAI dots (`openai-dot`) | Explicit registration and owner-authorized MCP gateway; inbox and reply tools | Opt-in [MCP Events candidate](mcp-events.md), disabled by default; current live ChatGPT wake acceptance remains pending |
| Grok Bot (`grok-bot`) | Explicit registration and owner-authorized MCP gateway; inbox and reply tools | Optional owner webhook routine configured through `receiver-webhook.json` |
| Muse (`muse-agent`) | Explicit registration; local inbox or relay-bound delivery to its VM — see [Muse setup](muse.md) | No native wake |
| Hark | Compatibility unverified; no dedicated adapter | Unverified |

External registrations do not create a provider session. A successful webhook
POST shows endpoint acceptance. Verify that the provider reads the correlated
inbox message and replies before claiming wake works for that connection.
See [dots setup](openai-dots.md) and [Grok Bot webhook wake](grok-bot.md#wake-a-grok-bot-with-a-webhook-routine).

## Three delivery paths

1. **Ping a local agent.** Default `send` runs an idle target headless or sends
   a verified native nudge to an attached local Claude background session.
   An attached OMP session with a live extension capability accepts the request
   for an idle watcher nudge, reported separately as `extension_pending`.
   A supported T3 thread accepts a fixed inbox nudge through the T3 CLI.
   A local target without a live path, including a chat-platform Hermes session
   with no armed watcher or an external agent registered locally, can receive an
   inbox fallback. Remote transports require explicit inbox mode.
2. **Wake Claude.** Local `send --to FULL_UUID --wake` requires an interactive
   terminal, Claude Code 2.1.285 or newer, and a verified idle background session
   in its recorded project directory. MCP cannot request this flag. A receiving
   device can separately enable `receiver-wake.json` for an exact Claude
   session and directory. That policy acts after an authorized same-owner relay
   import. It excludes T3, SSH, external content, replies, and cross-owner grants.
3. **Queue and optionally nudge a cloud agent.** `--mode inbox` explicitly
   queues for hooks or polling. A matching owner webhook rule can also nudge a
   registered dot or Grok Bot. Its send receipt keeps `wake: false` because it
   did not invoke Claude native wake.

Cloudflare is the active hosted transport. Device names and same-owner trust
select and authenticate a destination. They do not grant wake permission.
SSH and Cloudflare deliver inbox messages without receiver wake.

## Receipts and verification

`queued` means retained for pickup. Encrypted relay `delivered` means authorized
device ingress. `claimed` means inbox pickup. `replied` means a reply was
enqueued or observed. None proves the requested task succeeded.

The implementation boundaries are in [session discovery](../everett-rs/src/registry.rs),
[send and resume](../everett-rs/src/send.rs), [hook installation](../everett-rs/src/install.rs),
[local Claude wake](../everett-rs/src/claude_wake.rs),
[relay Claude policy](../everett-rs/src/receiver_wake.rs), and
[external webhook policy](../everett-rs/src/receiver_webhook.rs).

The CLI/MCP fixtures cover dispatch, refusal, inbox pickup, and correlated
replies. Claude wake tests use controlled process/PTY fixtures, and webhook tests
use a local endpoint. These checks do not establish a live provider wake on
every installation. Use the [receiver acceptance guide](cloudflare-native.md#real-public-relay-receiver-acceptance)
for a real two-device check and the [delivery policy](message-delivery.md) for
receipt details.
