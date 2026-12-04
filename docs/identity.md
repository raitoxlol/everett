# Identity support matrix

This matrix answers one narrow question: under one shared Everett account or
MCP connection, can Everett give each agent conversation its own inbox and its
own execution identity? It is about identity, not delivery, wake, or tool
permissions. "Attested" here means the value is fixed by the platform host,
Everett server, or authenticated transport before the model's tool call reaches
Everett. It is not cryptographic attestation, and it is not a boundary against
a same-user shell that can run arbitrary commands outside the MCP channel.

Verdicts:

- **supported**: Everett has a current per-session/conversation binding path
  that does not depend on the model supplying or retaining a shared secret.
- **partial**: a real host primitive or implementation path exists, but there
  is a lifecycle, release, coverage, or verification gap.
- **unsupported**: no documented host-attested per-conversation path exists;
  only a fixed inbox, self-declared label, or model-visible bearer remains.

## Glossary

- **Account identity**: the verified owner account, currently derived from a
  validated GitHub session or provider response, never request parameters
  (`cloudflare/src/hosted-auth.ts:263`). **Server-attested** after provider
  verification.
- **OAuth client/connection identity**: the approved OAuth client plus token
  family and resource; the gateway rebinds each request to the introspected
  agent, account, and client (`cloudflare/src/hosted-auth.ts:255`,
  `everett-rs/src/gateway.rs:594`). **Server-attested** after introspection;
  it identifies the shared connection, not one chat.
- **Persistent agent identity**: an enrolled Everett agent/device or hosted
  agent `agent_id` retained in `hosted_agents`
  (`cloudflare/src/hosted-auth.ts:259`, `cloudflare/src/hosted-auth.ts:276`).
  **Server-issued**; its display name and kind are owner- or client-declared
  labels.
- **Session identity**: the harness conversation/thread ID Everett binds from
  the launch environment, host process, hook record, or request metadata
  (`everett-rs/src/host.rs:323`, `everett-rs/src/mcp.rs:470`).
  **Host-attested only when supplied through those host paths**; the deprecated
  `session_id` tool argument is self-declared and cannot create identity
  (`everett-rs/src/mcp.rs:529`).
- **Inbox identity**: Everett's logical mailbox ID (`chat-*` or external
  registration) selected by a private identity handle
  (`everett-rs/src/gateway/identities.rs:137`,
  `everett-rs/src/gateway/identities.rs:198`). **Server-minted**; secure only
  to the extent the handle stays outside model-controlled input.
- **Execution identity**: the harness session passed to a resume/spawn command
  or a child environment when Everett dispatches work
  (`everett-rs/src/execution.rs:92`, `everett-rs/src/execution.rs:105`). It is
  an execution selector, **not authentication**.

## Matrix

| Platform | What the host gives Everett per conversation/session | Host-attested or model-controllable? | Everett today | Verdict |
| --- | --- | --- | --- | --- |
| ChatGPT conversations | OAuth authorizes the shared app; tool calls carry `_meta["openai/session"]`, an anonymized conversation correlation ID. | Host-supplied MCP metadata; the model does not control it as a tool argument, but Everett must treat it as correlation metadata rather than proof of user intent. | Everett does not consume `openai/session`. Chats can register logical inboxes, but legacy calls carry `identity_handle` as a model-visible tool argument; HTTP header mode has no verified ChatGPT broker. | **partial** — a documented per-conversation primitive exists, but Everett has no implemented mapping from it to a private handle. |
| ChatGPT Dots | Plugin permissions are shared across dots, ChatGPT, Work, and Codex; OpenAI documents no distinct dot ID on MCP calls. | Unverified whether `openai/session` is present and stable for every dot conversation. | Same logical-registration fallback as ChatGPT. | **unsupported** — no verified host-attested per-dot path; a single shared connection cannot distinguish dots. |
| ChatGPT Work | Work exists in current OpenAI documentation and shares plugin connections; no Work-specific MCP identity is documented. | Unverified whether Work calls always carry the ChatGPT conversation metadata. | Same logical-registration fallback as ChatGPT. | **unsupported** — no Work-specific attestation is documented; do not assume ChatGPT metadata semantics apply unchanged. |
| Codex local CLI | Codex hooks receive a current `session_id`; MCP configuration supports static/env/helper headers. Everett also expects per-call `_meta.threadId`. | Hook input is host-supplied. `_meta.threadId` is treated by Everett as host-overwritten, but current public MCP docs do not document it. | `everett mcp` accepts `_meta.threadId` as a Codex binding. Codex hook records are used for inbox injection, but Codex is not in the process-detection fallback set, so hooks alone do not bind MCP calls. | **partial** — a host hook primitive exists, but the MCP binding relies on undocumented/unreleased metadata. |
| Codex cloud/hosted | No current cloud documentation names a per-task identity field delivered to remote MCP servers. | None documented. | Registered external/logical inbox only. Legacy mode uses a bearer handle visible in tool arguments; strict HTTP mode requires private header injection that Everett cannot perform for Codex. | **unsupported** — no documented host-attested per-cloud-task identity. |
| Devin Bot | One Bot connection/sign-in is shared by the Bot's users and sessions. A header script can mint per-request headers on the session machine, but the docs do not say it receives that session's ID. | Static connection identity is host-attested; no documented per-conversation input to the header script. | `conversation_identity` could use header injection if a trusted broker can authenticate the session; Devin-side secret persistence and delivery are unverified. Otherwise only fixed inbox identity or a legacy model-visible handle. | **unsupported** — the shared Bot connection has no documented secure per-conversation handle path. |
| Devin cloud sessions | Devin hook stdin includes a stable per-session `session_id`; cloud sessions fire lifecycle hooks through plugins. | Host-supplied hook data; Everett's indirect hook-file/process binding is not a same-user shell security boundary. | `devin_bind` records the session and `everett mcp --harness devin` binds through the host process plus live hook record when hooks are installed. | **supported** — per-session identity is documented and Everett has a binding path, provided the hooks/plugin are installed. |
| Devin CLI (including inherited MCP config) | CLI hooks receive the same stable `session_id`. Inherited MCP config supplies the server definition only; it does not itself carry a session ID. | Host-supplied hook data; inherited config is user-controlled configuration, not identity. | Same hook-record plus `--harness devin` binding as cloud sessions. Without Everett hooks, an inherited stdio MCP entry is unbound. | **partial** — supported with Everett hooks, but inherited MCP configuration alone supplies nothing. |
| Grok Bot | Remote connectors use OAuth/static headers; tokens stay on the connector backend. Team Bot chats are private product conversations, but no per-chat MCP identity field is documented. | Connection/account identity is server-side; no documented per-conversation identity. | Everett can register one external inbox for a Bot and optionally nudge it. Separate chat inboxes would require legacy model-visible handles or an unverified private-header broker. | **unsupported** — one registered Bot inbox is shared by every chat; no documented per-chat attestation. |
| Grok CLI | Hook processes receive `GROK_SESSION_ID`; MCP config documentation shows `{{session_id}}` in a remote-header example. | Host-supplied in hooks. Public docs do not clearly state that stdio MCP servers receive `GROK_SESSION_ID`, which Everett expects. | Everett binds `GROK_SESSION_ID` from the MCP server environment and otherwise has no Codex-style request-metadata or process fallback. | **partial** — strong evidence of host session plumbing, but the exact stdio-MCP env contract Everett relies on is not verified in current docs. |
| Claude Code | Claude sets `CLAUDE_CODE_SESSION_ID` in stdio MCP server subprocesses; hook input also carries `session_id`. | Host-supplied, but an MCP subprocess retains the ID it was spawned with; docs say `/clear` updates hooks/Bash while the server can keep the old value, and `--continue` may use the startup ID. | Everett trusts the env var immediately and does not use Claude hook records as an MCP rebind path. | **partial** — direct host identity exists, but lifecycle transitions can leave Everett bound to a stale conversation. |
| Hermes profiles/sessions | Hermes native plugins run in the host and receive session lifecycle/context; profiles separate Hermes state. | Host/plugin-attested inside Hermes; the manual MCP fallback is weaker and can be static or ambiguous. | The Everett native plugin starts a per-session MCP bridge with `EVERETT_SESSION_ID` and passes the active profile scope; it covers CLI, TUI, Desktop, and gateway sessions. | **supported** — per-session and per-profile binding are native when the current plugin is installed. |
| T3 Code threads | T3 has durable thread IDs and provider-session scoped internal credentials; it does not document a per-thread identity offered to arbitrary third-party MCP servers. | T3 thread identity is host-controlled internally, but Everett normally sees only the underlying provider's session identity. | Everett maps T3 threads to Claude/Codex/Grok provider sessions in local T3 state and uses that provider binding where available; otherwise a thread needs a correctly launched `EVERETT_SESSION_ID` fallback. | **partial** — isolation follows the underlying provider session, not a documented T3-native identity assertion. |
| OMP | OMP extensions run inside the host and receive session events/context. The public pages fetched for this matrix show `ctx.sessionManager` use but do not explicitly document Everett's exact `getSessionId()` call. | Host extension context is host-controlled at the MCP boundary; exact session-ID API availability is not fully verified from public docs. | Everett's OMP extension reads the active session through `ctx.sessionManager.getSessionId()`, records the process binding, and `everett mcp --harness omp` binds to that host. | **partial** — the implementation path exists, but the exact public OMP API contract it uses is not verified in the fetched documentation. |
| Pi | Pi extensions run inside the host; shell tools receive `PI_SESSION_ID`/`PI_SESSION_FILE`, and extensions can register tools/MCP servers for the current session. | Host extension context is host-controlled at the MCP boundary. | Everett's Pi extension starts a session-bound MCP bridge with `EVERETT_SESSION_ID` and exposes tools through `registerTool`. | **supported** — the bridge is created per live Pi session rather than relying on model input. |
| Muse | Muse Code passes `MUSE_SESSION_ID` to stdio MCP servers. | Host-supplied environment. | Everett consumes `MUSE_SESSION_ID` directly for the MCP caller. | **supported** — the current public documentation matches Everett's binding. The separate Meta Muse VM agent remains a fixed external inbox, not a per-conversation identity. |

## Rules Everett must follow

1. Never treat a self-declared `session_id`, display name, kind, title, or
   unverified `_meta` value as authentication. Everett correctly rejects a
   conflicting or unbound `session_id` tool argument (`everett-rs/src/mcp.rs:529`).
2. A connection token authenticates the connection. It does not authenticate
   the conversation. OAuth introspection supplies account/client identity
   (`everett-rs/src/gateway.rs:594`), but per-chat isolation still needs a
   separate host-attested selector or a private per-conversation credential.
3. Legacy `identity_handle` tool arguments are bearer secrets in model-visible
   input (`everett-rs/src/gateway.rs:704`). They provide practical logical
   separation for cooperative clients, not strong isolation from a confused or
   malicious model that can copy another visible handle. This limitation is why
   those rows are not `supported`.
4. HTTP conversation identity moves the same handle out of tool arguments into
   the `Everett-Identity-Handle` header (`everett-rs/src/gateway.rs:991`) and
   rejects `session_id`/`identity_handle` in arguments
   (`everett-rs/src/gateway.rs:677`). This changes the exposure surface: the
   model no longer needs to see or repeat the handle. It helps only when the
   vendor host or a trusted broker stores the handle privately and injects it
   after stripping caller-supplied copies. Everett cannot create that broker by
   configuration alone.
5. `_meta["openai/session"]` is useful correlation evidence, but OpenAI does
   not present it as a secret capability. If Everett ever maps it to an inbox,
   the mapping must be created server-side, bound to the authenticated
   account/client, rate-limited, and never bootstrap a secret merely because a
   model supplied a matching label.
6. Local env/extension/hook identity is attested only at the MCP boundary. A
   model or same-user process that can execute arbitrary shell commands outside
   that channel may impersonate a harness or edit configuration. Do not present
   local session isolation as a sandbox or multi-user security boundary.
7. If a platform cannot supply per-conversation identity securely, say
   `partial` or `unsupported`. Do not paper over the gap with a shared fixed
   inbox, a chat name, or a model-chosen label.

## Platform evidence used

Current documentation fetched for this matrix:

- OpenAI Apps/MCP metadata and auth: <https://developers.openai.com/plugins/reference#_meta-fields-the-client-provides>, <https://developers.openai.com/plugins/build/auth>, <https://developers.openai.com/plugins/build/mcp-server>
- OpenAI Dots and Work: <https://help.openai.com/en/articles/20001529-dots-privacy-security-and-safety-faqs>, <https://help.openai.com/en/articles/20001275-chatgpt-work-and-codex>
- Codex MCP, hooks, and cloud: <https://developers.openai.com/codex/mcp>, <https://developers.openai.com/codex/hooks>, <https://developers.openai.com/codex/cloud>
- Devin MCP/header scripts, Bot connections, CLI MCP, and hooks: <https://docs.devin.ai/work-with-devin/mcp#header-script>, <https://docs.devin.ai/work-with-devin/bots/connections>, <https://docs.devin.ai/cli/extensibility/mcp/configuration>, <https://docs.devin.ai/cli/extensibility/hooks/lifecycle-hooks>
- xAI Grok Bot and CLI: <https://docs.x.ai/grok-bot/mcp>, <https://docs.x.ai/grok-bot/team-bots>, <https://docs.x.ai/build/features/hooks>, <https://docs.x.ai/build/features/mcp-servers>
- Claude Code environment, hooks, and MCP: <https://code.claude.com/docs/en/env-vars>, <https://code.claude.com/docs/en/hooks>, <https://code.claude.com/docs/en/mcp>
- Hermes MCP/CLI/plugin surface: <https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp>, <https://hermes-agent.nousresearch.com/docs/user-guide/cli>
- T3 Code provider identity internals: <https://github.com/pingdotgg/t3code/blob/main/docs/internals/03_providers.md>
- OMP extensions and MCP: <https://omp.sh/docs/extension-authoring>, <https://omp.sh/docs/mcp>
- Pi extensions, MCP, and session environment: <https://docs.pi.dev/latest/extensions>, <https://docs.pi.dev/latest/mcp>, <https://docs.pi.dev/latest/environment-variables>
- Muse Code extension/configuration: <https://dev.meta.ai/docs/muse-code/extending>, <https://dev.meta.ai/docs/muse-code/configuration>

## What would make it supported

- **ChatGPT conversations**: server-side support in Everett for the documented
  `_meta["openai/session"]` correlation ID, or a trusted ChatGPT-side broker
  that privately provisions and injects `Everett-Identity-Handle` on every MCP
  request without exposing it to the model.
- **ChatGPT Dots and Work**: explicit OpenAI documentation or verifiable
  evidence that each dot/Work conversation sends a stable host-controlled
  conversation ID on MCP calls, plus the Everett mapping/broker above.
- **Codex local CLI**: public documentation that Codex overwrites per-call
  `_meta.threadId` at the MCP dispatch boundary, or a documented session-scoped
  MCP env/header. Alternatively, Everett could consume Codex's documented hook
  `session_id` as a supported MCP rebind path.
- **Codex cloud/hosted**: a host-injected per-task header or documented
  per-task `_meta` field on remote MCP calls, plus server-side binding.
- **Devin Bot**: documentation that the session machine header script receives
  a stable session identifier or can authenticate to a broker with a secret not
  visible to the model; then strip and inject `Everett-Identity-Handle` in the
  broker. A per-conversation connector credential would also work.
- **Grok Bot**: a host-supplied conversation/thread ID or per-chat connector
  credential on MCP calls, or support for dynamic host-injected headers bound
  to the private chat/channel.
- **Grok CLI**: explicit confirmation that stdio MCP servers receive
  `GROK_SESSION_ID`, or documented support for `{{session_id}}` in stdio `env`
  entries. Remote HTTP servers could use the documented header substitution if
  its interpolation contract is specified.
- **Claude Code**: a host MCP rebind/refresh on `/clear`, `--continue`, and
  in-place resume, or an Everett hook-based rebind that is verified against the
  same host process rather than trusting a stale initial env value.
- **OMP**: public documentation for the exact session-id accessor used by the
  Everett extension, or a documented OMP-native per-session MCP env/header.
- **T3 Code threads**: a documented per-thread credential or header injected
  by T3 into third-party MCP calls, or a supported provider adapter API that
  passes the current T3 thread/session binding to Everett.
- **Meta Muse VM agent** (not Muse Code): a host-injected per-conversation
  header/token or explicit per-chat MCP connection. Its current external
  registration is one fixed inbox.
