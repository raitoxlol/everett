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
  **Host-attested only when supplied through those host paths**. A
  conversation ID that arrives as request content (for example `_meta`) is
  correlation metadata unless Everett can verify the host wrote it, or the
  request also carries a private credential scoped to that conversation. The deprecated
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
| ChatGPT conversations | OAuth authorizes the shared app; tool calls can carry client-provided `_meta["openai/session"]`, `_meta["openai/subject"]`, and `_meta["openai/organization"]` correlation metadata. | Not authorization-grade attestation. OpenAI labels these `_meta` values client-provided; they are not a secret capability and their provenance is not independently verified by Everett. | Everett does not consume `openai/session`; tests require conversation metadata not to replace the gateway binding. Legacy calls can use a model-visible `identity_handle`; HTTP header mode has no verified ChatGPT broker. | **unsupported** — correlation metadata cannot authorize an inbox; support requires trusted host attestation or a private broker/injected credential. |
| ChatGPT Dots | Plugin permissions are shared across dots, ChatGPT, Work, and Codex; OpenAI documents no distinct dot ID on MCP calls. | Unverified whether `openai/session` is present and stable for every dot conversation. | Same logical-registration fallback as ChatGPT. | **unsupported** — no verified host-attested per-dot path; a single shared connection cannot distinguish dots. |
| ChatGPT Work | Work exists in current OpenAI documentation and shares plugin connections; no Work-specific MCP identity is documented. | Unverified whether Work calls always carry the ChatGPT conversation metadata. | Same logical-registration fallback as ChatGPT. | **unsupported** — no Work-specific attestation is documented; do not assume ChatGPT metadata semantics apply unchanged. |
| Codex local CLI | Codex sets `_meta.threadId` from the current thread when dispatching an MCP tool call. Codex hooks also receive `session_id`; for subagent hooks that is the parent session ID. | Host-written request metadata at the MCP dispatch boundary, not a model-supplied tool argument. | `everett mcp` first uses the launch-environment binding; when none exists, it falls back to `_meta.threadId` for local stdio (`everett-rs/src/mcp.rs:473`). Shipped in 2.0.0. Hook records still serve inbox/card context, not the MCP binding. | **supported** — the host writes the current thread identity on each MCP call and Everett consumes that binding. |
| Codex cloud/hosted | No current cloud documentation names a per-task identity field delivered to remote MCP servers. | None documented. | Registered external/logical inbox only. Legacy mode uses a bearer handle visible in tool arguments; strict HTTP mode requires private header injection that Everett cannot perform for Codex. | **unsupported** — no documented host-attested per-cloud-task identity. |
| Devin Bot | One Bot connection/sign-in is shared by the Bot's users and sessions. A header script can mint per-request headers on the session machine, but the docs do not say it receives that session's ID. | Static connection identity is host-attested; no documented per-conversation input to the header script. | `conversation_identity` could use header injection if a trusted broker can authenticate the session; Devin-side secret persistence and delivery are unverified. Otherwise only fixed inbox identity or a legacy model-visible handle. | **unsupported** — the shared Bot connection has no documented secure per-conversation handle path. |
| Devin cloud sessions | Devin hook stdin includes a stable per-session `session_id`; cloud sessions fire lifecycle hooks through plugins. | Host-supplied hook data; Everett's indirect hook-file/process binding is not a same-user shell security boundary. | `devin_bind` records the session, but `everett mcp --harness devin` must still match that record's PID to a recognizable Devin process above the MCP server. That cloud process layout has not been live-verified. | **partial** — the session primitive and binding implementation exist, but cloud binding needs a live process-layout check. |
| Devin CLI (including inherited MCP config) | CLI hooks receive the same stable `session_id`. Imported MCP configuration supplies the server definition only; it does not itself carry a session ID. Local imports differ from Devin Cloud imports, which are remote enterprise MCP servers (Private Preview) plus personal cloud plugins. | Host-supplied hook data when hooks run; inherited config is user-controlled configuration, not identity. | With hooks, `--harness devin` uses the live record. Without them, an explicit `EVERETT_SESSION_ID` can bind one server, or Unix session-store discovery can bind only when one new Devin session in the host directory is unambiguous. | **partial** — hooks can bind, and limited fallbacks exist, but configuration import alone supplies no per-session identity. |
| Grok Bot | Remote connectors use OAuth/static headers; tokens stay on the connector backend. Team Bot chats are private product conversations, but no per-chat MCP identity field is documented. | Connection/account identity is server-side; no documented per-conversation identity. | Everett can register one external inbox for a Bot and optionally nudge it. Separate chat inboxes would require legacy model-visible handles or an unverified private-header broker. | **unsupported** — one registered Bot inbox is shared by every chat; no documented per-chat attestation. |
| Grok CLI | Grok Build 1.0.4 or later passes `GROK_SESSION_ID` to tool commands and MCP servers; its stdio MCP launcher writes that variable into the child environment. Hook processes also receive it. | Host-supplied environment for the exact session. | Everett binds `GROK_SESSION_ID` directly from the MCP server environment. | **supported** — the versioned stdio contract matches Everett's binding for Grok Build 1.0.4 and later; older versions are unverified. |
| Claude Code | Claude sets `CLAUDE_CODE_SESSION_ID` in stdio MCP server subprocesses; hook input also carries `session_id`. | Host-supplied, but an MCP subprocess retains the ID it was spawned with. `/clear` updates hooks/Bash while the server can keep the old value; explicit `--resume <session-id>` supplies the resumed ID, while `--continue` or `--resume` without an explicit ID may supply the initial startup ID. | Everett trusts the env var immediately and does not use Claude hook records as an MCP rebind path. | **partial** — direct host identity exists, but lifecycle transitions can leave Everett bound to a stale conversation. |
| Hermes profiles/sessions | Hermes native plugins run in the host and receive session lifecycle/context; profiles separate Hermes state. | Host/plugin-attested inside Hermes; the manual MCP fallback is weaker and can be static or ambiguous. | The Everett native plugin starts a per-session MCP bridge with `EVERETT_SESSION_ID` and passes the active profile scope; it covers CLI, TUI, Desktop, and gateway sessions. | **supported** — per-session and per-profile binding are native when the current plugin is installed. |
| T3 Code threads | T3 has durable thread IDs and scopes credentials to provider instances ([T3 provider docs](https://github.com/pingdotgg/t3code/blob/main/docs/internals/03_providers.md)); it does not document a per-thread identity offered to arbitrary third-party MCP servers. A T3 thread ID is a destination alias, not a caller ID. | T3 thread identity is host-controlled internally, but caller identity must come from the underlying provider or a dedicated launch environment. | Everett's T3 mapping resolves destinations. For the caller, it uses the provider binding where available, otherwise a dedicated per-session `EVERETT_SESSION_ID` (a per-thread dedicated launch is not verified in T3); the in-thread [binding check](t3code.md#have-the-agent-verify-its-binding-first) compares `everett_whoami` with the provider session. | **partial** — caller isolation follows the provider or launch binding, not a documented T3-native identity assertion. |
| OMP | OMP extensions run inside the host and receive session events/context. Public extension types expose `ctx.sessionManager` as a `ReadonlySessionManager` that includes `getSessionId()`. | Host extension context is host-controlled at the MCP boundary. | Everett's OMP extension reads the active session through `ctx.sessionManager.getSessionId()`, records the process binding, and `everett mcp --harness omp` binds to that host. | **supported** — the in-process extension uses a public session-ID accessor and supplies the correct session when installed and loaded. |
| Pi | Pi extensions run inside the host; shell tools receive `PI_SESSION_ID`/`PI_SESSION_FILE`, and extensions can register tools/MCP servers for the current session. | Host extension context is host-controlled at the MCP boundary. | Everett's Pi extension prefers `registerMcpServer`, starting a session-bound MCP server with `EVERETT_SESSION_ID`; on older Pi versions it falls back to a `registerTool` bridge connected to that session. | **supported** — the bridge is created per live Pi session rather than relying on model input. |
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
   (`everett-rs/src/gateway.rs:677`). Each call still requires normal connection
   authorization, while provisioning requires the separate owner/admin credential
   on `POST /mcp/identity`; conversation mode also disables native start
   (`everett-rs/src/gateway.rs:332`). The resulting private inbox establishes
   mailbox identity only, not proof of a vendor conversation, user intent, or
   execution authority. The mode helps only when the vendor host or a trusted
   broker stores the handle privately and injects it after stripping
   caller-supplied copies. Everett cannot create that broker by configuration
   alone.
5. `_meta["openai/session"]`, `_meta["openai/subject"]`, and
   `_meta["openai/organization"]` are client-provided correlation metadata.
   Do not map a bare value to an inbox or treat it as proof of user intent.
   A supported design needs trusted host attestation (for example a host-signed
   per-conversation value) or a private broker that provisions and injects a
   secret handle outside model-visible input.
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
- Codex MCP, hooks, cloud, and dispatch source: <https://developers.openai.com/codex/mcp>, <https://developers.openai.com/codex/hooks>, <https://developers.openai.com/codex/cloud>, <https://github.com/openai/codex/blob/main/codex-rs/core/src/mcp_tool_call.rs#L672-L677>
- Devin MCP/header scripts, Bot connections, CLI MCP, configuration import, and hooks: <https://docs.devin.ai/work-with-devin/mcp#header-script>, <https://docs.devin.ai/work-with-devin/bots/connections>, <https://docs.devin.ai/cli/extensibility/mcp/configuration>, <https://docs.devin.ai/cli/reference/configuration/read-config-from>, <https://docs.devin.ai/cli/extensibility/hooks/lifecycle-hooks>
- xAI Grok Bot and CLI: <https://docs.x.ai/grok-bot/mcp>, <https://docs.x.ai/grok-bot/team-bots>, <https://docs.x.ai/build/features/hooks>, <https://docs.x.ai/build/features/mcp-servers>, <https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-shell/changelogs/1.0.4.md>, <https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-mcp/src/servers.rs>
- Claude Code environment, hooks, and MCP: <https://code.claude.com/docs/en/env-vars>, <https://code.claude.com/docs/en/hooks>, <https://code.claude.com/docs/en/mcp>
- Hermes MCP/CLI/plugin surface: <https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp>, <https://hermes-agent.nousresearch.com/docs/user-guide/cli>
- T3 Code provider identity internals: <https://github.com/pingdotgg/t3code/blob/main/docs/internals/03_providers.md>
- OMP extensions, MCP, and extension types: <https://omp.sh/docs/extension-authoring>, <https://omp.sh/docs/mcp>, <https://github.com/can1357/oh-my-pi/blob/main/packages/coding-agent/src/extensibility/extensions/types.ts>, <https://github.com/can1357/oh-my-pi/blob/main/packages/coding-agent/src/session/session-manager.ts>
- Pi extensions, MCP, and session environment: <https://docs.pi.dev/latest/extensions>, <https://docs.pi.dev/latest/mcp>, <https://docs.pi.dev/latest/environment-variables>
- Muse Code extension/configuration: <https://dev.meta.ai/docs/muse-code/extending>, <https://dev.meta.ai/docs/muse-code/configuration>

## What would make it supported

- **ChatGPT conversations**: trusted host attestation (such as a host-signed
  per-conversation value) or a trusted ChatGPT-side broker that privately
  provisions and injects `Everett-Identity-Handle` on every MCP request without
  exposing it to the model. Bare `_meta["openai/session"]` is not sufficient.
- **ChatGPT Dots and Work**: explicit OpenAI documentation or verifiable
  evidence of authorization-grade, host-attested per-conversation identity on
  MCP calls, plus the broker/private-header path above. Bare client-provided
  `_meta` is not sufficient.
- **Codex cloud/hosted**: a host-injected per-task header or documented
  per-task `_meta` field on remote MCP calls, plus server-side binding. Everett
  must verify that the host wrote the value, or validate a private credential
  scoped to that task; a bare task ID is correlation metadata.
- **Devin Bot**: a broker that authenticates the specific session before it
  provisions or injects that session's `Everett-Identity-Handle` (for example
  with a host-supplied secret the model cannot see), then strips and injects the
  header on every request ([gateway broker guidance](gateway.md)). A stable
  session ID alone, or a shared secret that does not identify the session, is
  not enough. A per-conversation connector credential would also work.
- **Devin cloud sessions**: a live cloud-session check proving that the MCP
  server process has the same recognizable Devin ancestor PID recorded by the
  hook, or a direct host-injected session env/header that removes process
  matching.
- **Devin CLI**: broad live verification of the no-hook session-store fallback,
  or a documented host-injected session env/header on stdio MCP servers;
  imported configuration alone cannot provide either.
- **Grok Bot**: a per-chat connector credential, or a host-supplied
  conversation/thread ID whose host provenance Everett can verify, on MCP calls, or support for dynamic host-injected headers bound
  to the private chat/channel.
- **Claude Code**: a host MCP rebind/refresh on `/clear`, `--continue`, and
  in-place resume, or an Everett hook-based rebind that is verified against the
  same host process rather than trusting a stale initial env value.
- **T3 Code threads**: a documented per-thread credential or header injected
  by T3 into third-party MCP calls, or a supported provider adapter API that
  passes the current T3 thread/session binding to Everett.
- **Meta Muse VM agent** (not Muse Code): a host-injected per-conversation
  header/token or explicit per-chat MCP connection. Its current external
  registration is one fixed inbox.
