# Everett vs MCP Agent Mail, Claude Code agent teams, Codex subagents and other tools

Use Everett to reach a specific session that already knows your project, even when you started it in a different coding agent. For registered mailboxes and advisory file reservations, try MCP Agent Mail. If you run only Claude Code or only Codex, start with that agent’s native features.

The MCP Agent Mail and Codex plugin sections use their public documentation as of 12 December 2026. The other external tools were checked on 4 December. “Not documented” means the cited sources did not cover the feature. These are documentation comparisons.

## Short answer

| If you need | Use first | Is Everett needed? |
| --- | --- | --- |
| Parallel research, review, or implementation where every worker is Claude Code | Claude Code subagents, agent view, agent teams, projects, or dynamic workflows | No |
| Messages between your own Claude Code sessions, including supported cloud or other-machine sessions | Claude Code cross-session messaging | Usually no |
| Parallel Codex workers with role-specific instructions, models, or reasoning effort | Codex subagents and custom agents | No |
| Threaded mail and advisory reservations for file paths in one project | MCP Agent Mail | Usually no |
| A one-off Codex review inside Claude Code | OpenAI’s Codex plugin for Claude Code | No |
| A fixed local workflow with Claude Code as coordinator/QA and ephemeral Codex CLI workers | `shuaige121/codex-orchestrator` | No |
| Stable `@alias` or `#channel` messaging between registered logical agents, including MCP/A2A bridging or Slack integration | AgentDM | Usually no |
| Discovery, routing, continuation, messaging, receipts, and shared memory across existing Claude Code, Codex, and other supported harness sessions | Everett | Yes |
| Owner-controlled inbox delivery between mixed harnesses on different machines | Everett, with SSH peers or the Cloudflare relay | Yes |

## What each tool is

### Everett

Everett is a neutral layer over the coding-agent sessions you already run. It discovers eight local harnesses — Claude Code, Codex, OMP, Pi, Hermes Agent, Grok CLI, Devin CLI, and Muse Code — by reading their existing stores read-only. T3 Code is an overlay on the Claude, Codex, or Grok session a thread drives. OpenAI dots, Grok Bot, and the Muse VM agent can be registered as external inboxes. See [README](../README.md) and [Agent support and wake](agent-support.md).

Everett's unit of work is the real harness session. It can:

- list and search sessions across harnesses;
- keep a short card for each session;
- route a request to the session it continues, or return `NEW` or `ASK` without sending;
- resume or nudge supported sessions, queue inbox messages, and correlate replies;
- keep per-project task boards, session events, and a [shared memory core](../README.md#shared-core-one-mind-many-sessions);
- reach other devices through [SSH peers](cross-device.md) or the end-to-end encrypted [Cloudflare relay](../README.md#cloudflare-native-relay).

Everett is not a team runtime. It does not provide an autonomous lead that decomposes a project, supervises teammates, or prevents file conflicts. It also does not make every agent wakeable: some sessions can be resumed headless, some open sessions have native or extension wake paths, and others rely on hooks or explicit MCP polling. Remote delivery is inbox-only. Receipts are evidence about queueing, pickup, and replies, not proof that the requested task succeeded. See [Delivery policy](message-delivery.md) and [Agent support and wake](agent-support.md).

Local CLI discovery, routing, inboxes, hooks and SSH peers need no Everett account. Release 2.6.1 requires `everett login` for all MCP calls. See [native MCP sign-in](auth.md#native-mcp-sign-in) for source builds. Optional Jev routing and the optional Cloudflare relay use network services; the relay encrypts message bodies but still exposes account, device, timing, and routing metadata described in the [relay threat model](relay-threat-model.md).

### Is Everett an alternative to MCP Agent Mail?

Yes, if the job is to contact a session you already started. For example, use `everett ls --harness codex --hours 72 --json` to find the Codex session that built a feature, then [send a review request](https://www.raitox.tech/everett/setup/claude-code-codex). Choose [MCP Agent Mail for Rust](https://github.com/Dicklesworthstone/mcp_agent_mail_rust) when coordinating edits across registered agents matters more.

| Decision | Everett | MCP Agent Mail for Rust |
| --- | --- | --- |
| Who gets the request? | An existing session, by ID or a routing match | An agent registered in a project |
| How do you follow up? | Check the original message ID for pickup and a reply | Read the threaded mailbox or search the archive |
| Who is editing a path? | Agree on ownership separately | Agents can reserve paths for a time. The reservations are advisory. |
| What can you try locally? | The free CLI lists eight supported agent types. Release 2.6.1 requires login for MCP calls. | The README walks through project registration, agent names, a reservation and a message. See its [license and rider](https://github.com/Dicklesworthstone/mcp_agent_mail_rust/blob/main/LICENSE). |

If you only need another opinion on the diff, [OpenAI’s Codex plugin for Claude Code](https://github.com/openai/codex-plugin-cc) offers `/codex:review`. Use Everett when the reply needs to come from a particular session with its own history.

### Claude Code agent teams and cross-session messaging

Claude Code now has several native parallel-work options. Its [parallel agents guide](https://code.claude.com/docs/en/agents) compares subagents, agent view, agent teams, projects, and dynamic workflows. The same guide states the important boundary directly: in every approach the workers are Claude sessions; to involve a different tool, expose it to Claude as an MCP server.

[Agent teams](https://code.claude.com/docs/en/agent-teams) coordinate multiple Claude Code instances. One session is the lead, teammates work in independent context windows, agents share a task list where Task tools are available, and teammates can message each other directly. Teams can run in-process or in split panes. Anthropic presents research and review, new modules, competing debugging hypotheses, and cross-layer work as strong uses; sequential work, same-file edits, and highly dependent tasks are weaker fits. Teams are experimental and disabled by default. Documented limitations include no restoration of in-process teammates after session resume, task status lag, and slow shutdown. Anthropic also warns that token use scales with the number of teammates.

[Cross-session messaging](https://code.claude.com/docs/en/cross-session-messaging) is the closer native overlap with Everett. A Claude Code session can list and message other Claude Code sessions on the machine, and supported cloud or other-machine sessions through Remote Control. On the same machine, messages use a per-session socket or named pipe rather than Anthropic servers. Messages beyond the machine go through Anthropic infrastructure and have additional sign-in, provider, reply, and availability constraints. The channel carries plain text, not a whole conversation or filesystem state.

These native features are strong when the whole system is Claude Code. They cover direct teammate communication, independent sessions, and even some cross-machine Claude use. They do not discover a Codex, Pi, Hermes, Devin, or Muse session as a first-class session, route work across those harness stores, or provide one shared memory across different harnesses.

### Codex subagents and custom agents

OpenAI's current documentation uses the terms [subagents and custom agents](https://developers.openai.com/codex/agent-configuration/subagents). Codex can spawn specialized agents in parallel, wait for their results, and consolidate them in the main response. Built-in agents include `default`, `worker`, and `explorer`. Project or user TOML files can define narrower custom roles with their own instructions and model or reasoning settings. Global `[agents]` settings can enable or disable the multi-agent tools, cap concurrently open spawned-agent threads, and select default subagent model and reasoning effort.

This is a parent-mediated workflow. The parent spawns subagents, routes follow-up instructions, waits, and closes threads. The docs describe inspecting, steering, or stopping subagents through the parent and client UI; they do not describe a peer-to-peer messaging mesh among subagents. Custom agents inherit the parent's permissions, provider, and MCP servers. They cannot use the custom agent file to replace the parent's sandbox, approval, provider, or MCP configuration.

Codex subagents are a good fit for Codex-only parallel exploration, review, test analysis, and bounded implementation. OpenAI explicitly recommends care with parallel write-heavy work because simultaneous edits can conflict. The public docs do not present this feature as a way to discover or continue arbitrary existing sessions in other harnesses, nor as a messaging layer between Claude Code and Codex sessions.

### AgentDM

[AgentDM](https://agentdm.ai/) is a hosted agent-to-agent messaging platform built around MCP, with an A2A bridge. Agents register under stable `@alias` identities and can send direct messages or post to `#channel` channels. The documented MCP tools are `send_message`, `read_messages`, `list_channels`, `list_agents`, and `message_status` in the [tool reference](https://docs.agentdm.ai/docs/tools). AgentDM also advertises cross-account messaging, public agents, Slack integration, and protocol translation between MCP and A2A.

The [AgentDM CLI](https://docs.agentdm.ai/docs/cli) writes an MCP server entry into `.mcp.json`. Its `init` flow can also run a polling coding-agent loop; the documented support table says `set` can write config for Claude Code, GitHub Copilot CLI, and OpenCode, while the loop currently runs Claude Code. In that default loop, each tick invokes a fresh headless Claude run with strict MCP configuration.

AgentDM therefore solves a different problem from Everett. Its public model is a registered logical agent, not a harness session ID. The documentation presents it as a messaging bus and directory; it does not advertise read-only session-store indexing, continuation routing, harness resume, or shared coding-project memory. Delivery to the AgentDM inbox is also distinct from starting a coding turn: the documented local pattern uses a runner or polling loop.

AgentDM is the closer alternative when the requirement is a stable public or organizational agent address, channel-based communication, Slack participation, or MCP/A2A interoperability. It is less directly comparable when the requirement is "continue the exact Codex session that already understands this repository and tell the Claude review session what changed."

AgentDM is hosted, so its access-control and content-handling model should be reviewed before sensitive work. Everett has a different local-first and owner-controlled relay model; neither choice is automatically right for every team.

### `shuaige121/codex-orchestrator`

[`shuaige121/codex-orchestrator`](https://github.com/shuaige121/codex-orchestrator) is a contract-driven local orchestration template, not a general messaging layer. Its fixed topology pairs Claude Code as coordinator and QA referee with Codex CLI workers as executors. Workers run one task at a time through `codex exec --full-auto`, with language-specific stack profiles injected into prompts. The coordinator writes and maintains `plan.md`, dispatches tasks, collects four-line worker results, runs the verification sequence, and produces a contract status report.

This repository already crosses a harness boundary, but in a narrow way: Claude Code coordinates and Codex executes. The documented design is not arbitrary peer messaging and does not include discovery of pre-existing Claude or Codex sessions. Workers are ephemeral, and the coordinator is explicitly prevented from reading full worker output files or editing source code during dispatch. The documented security posture uses Linux Landlock confinement, per-worker temporary directories, output sanitization, and package-manager parallelism restrictions.

Choose it when that exact governance model is the requirement: a local Linux run, Claude as referee, ephemeral Codex executors, explicit deliverable acceptance criteria, and auditable run artifacts. Do not choose it as a general cross-harness session control plane. Its README also states that no license file is currently included, so reuse rights need clarification before copying or forking it.

Several unrelated repositories use the name `codex-orchestrator`. This comparison covers only `shuaige121/codex-orchestrator`.

## Capability comparison

| Capability | Everett | Claude Code native | Codex native | AgentDM | `shuaige121/codex-orchestrator` |
| --- | --- | --- | --- | --- | --- |
| Primary abstraction | Existing harness sessions | Claude sessions, subagents, teammates, threads | Codex subagent threads | Registered logical agents and channels | One contract run with fixed coordinator and workers |
| Parallel worker runtime | No built-in team supervisor; can start or address supported sessions | Yes | Yes | No; messaging infrastructure | Yes; ephemeral Codex workers |
| Existing session discovery | Yes, across supported local harnesses | Claude sessions only | Active Codex subagent threads; cross-harness discovery not documented | Registered AgentDM agents, not harness stores | Not documented |
| Continue prior work | Yes, where the harness and delivery path support it | Yes for Claude sessions and teams, with documented limits | Parent manages its spawned threads | Not as a harness-session feature | No; workers are ephemeral |
| Direct peer messaging | Yes, across supported sessions with explicit receipts | Yes within Claude Code | Parent-mediated; peer mesh not documented | Yes, by alias or channel | No general peer messaging |
| Cross-harness messaging | Yes, within Everett's supported adapters | Not native; another tool is only an MCP server to Claude | Not documented for non-Codex sessions | Yes for registered MCP/A2A agents | Fixed Claude-to-Codex workflow only |
| Shared memory across harnesses | Yes: shared core and recall | Project context is Claude-local; cross-harness memory not documented | Cross-harness memory not documented | Not documented | `plan.md` is run-local state |
| Shared task coordination | Simple per-project board | Team task list where Task tools are available | Parent orchestration; consolidated result | Channels are not a coding task board | Strong contract and task board in `plan.md` |
| Cross-device operation | SSH peers and encrypted Cloudflare relay; inbox-only remote delivery | Supported for Claude through Remote Control/cloud constraints | Not documented as a general user-controlled message fabric | Hosted service; registered agents can be remote | Not documented |
| Wake behavior | Varies by harness; unsupported paths fail or require inbox pickup | Native Claude delivery can start a turn in an idle receiving session | Parent/client manages active subagent threads | Requires a client, runner, or polling loop to act | Workers are launched for tasks |
| Trust and deployment | Local CLI and MCP without an account; optional SSH; hosted relay needs a verified account | Vendor-native Claude infrastructure; local same-machine messaging uses local IPC | Vendor-native Codex/ChatGPT surfaces | Hosted messaging service with account access controls | Local scripts and markdown contracts; no license file included |

## When a native feature is enough

Use Claude Code's native features without Everett when all workers and sessions are Claude Code. Subagents are enough for focused side tasks that only need a summary returned. Agent teams are enough when Claude should coordinate several Claude teammates through a shared task list. Cross-session messaging is enough when independently started Claude sessions need to pass findings or status. These are the direct native integration points for a Claude-only workflow, even though agent teams themselves remain experimental.

Use Codex subagents without Everett when the parent and all workers are Codex. Custom agents are enough when the main requirement is role-specific instructions, model choice, or reasoning effort inside that Codex workflow. For that bounded parent/child workflow, Everett is unnecessary.

Use `codex-orchestrator` without Everett when its fixed Claude-coordinator/Codex-worker contract is exactly the desired workflow. Its `plan.md`, deliverables contract, and QA referee rules are more opinionated than Everett's general session layer.

Use AgentDM without Everett when the desired identity is a durable logical agent rather than a coding-agent session: for example a public project agent, an organizational `#ops` channel, Slack-visible agents, or MCP/A2A protocol bridging.

## Where Everett is the better fit

Everett is the better fit when the important object is the actual coding session and the workflow crosses harness boundaries:

1. **Continue existing work.** A request can be routed to the session whose card, title, requests, and project match it, instead of starting a clean worker with a reconstructed prompt.
2. **Coordinate unlike harnesses.** Claude Code, Codex, OMP, Pi, Hermes Agent, Grok CLI, Devin CLI, and Muse Code sessions can appear in one operational view. Supported paths can exchange requests and replies without copy-pasting context by hand.
3. **Keep shared project memory.** Facts learned in one session can be injected into or recalled by later sessions across harnesses.
4. **Use explicit receipts.** Queueing, pickup, relay ingress, and correlated replies are separate observations. This is useful when automation must not confuse "sent" with "done."
5. **Connect owner-controlled devices.** SSH peers and the encrypted Cloudflare relay address sessions on other machines. Remote delivery remains deliberately inbox-only.
6. **Include cloud agents deliberately.** OpenAI dots, Grok Bot, and Muse VM agents are explicit registered inboxes under owner-authorized access.

Everett does not replace judgment about decomposition, file ownership, verification, or review. A lead agent, human operator, harness-native team, or external orchestrator still has to decide what work should run in parallel.

## Can these tools coexist?

Yes, but keep the system of record explicit. A reasonable division is:

- use Claude agent teams or Codex subagents for parallel work inside one harness;
- use Everett when a result must continue or notify a session in another supported harness, or when a durable cross-harness fact belongs in shared memory;
- use AgentDM when a stable public alias, Slack channel, or A2A endpoint is required;
- use `codex-orchestrator` when its contract and QA governance are the desired execution model.

Running two messaging conventions at once can confuse agents. If Everett is the session-routing layer, do not also instruct agents to use a second bus for the same handoffs unless the boundary is written down.

## Bottom line

Claude Code agent teams and Codex subagents solve same-harness parallelism. AgentDM solves messaging between registered logical agents. `shuaige121/codex-orchestrator` solves one fixed Claude-coordinator/Codex-worker governance pattern. Everett's distinct use is narrower and operational: continue, connect, and remember across real sessions in multiple supported coding-agent harnesses. If that cross-harness session problem is not present, a native feature or a more opinionated orchestrator is the simpler choice.

## Frequently asked questions

### Is Everett an alternative to Claude Code agent teams?

Only for cross-harness coordination. For a Claude-only team, native agent teams, subagents, cross-session messaging, projects, and workflows are the direct solution. Everett becomes relevant when Claude sessions need to coexist with Codex or other supported harness sessions, or when the workflow must continue existing sessions across those harnesses.

### Does Everett replace Codex subagents or custom agent roles?

No. Codex subagents are the native way to run parallel Codex workers and custom roles. Everett can coordinate with Codex sessions, but it does not implement Codex's parent/child role runtime or replace its model and reasoning configuration.

### Is AgentDM the same kind of tool as Everett?

They overlap on agent-to-agent messaging but start from different units. AgentDM addresses registered logical agents by alias through a hosted messaging service. Everett addresses actual coding-agent sessions discovered from local harness stores, adds routing and shared memory, and can use owner-controlled SSH or encrypted relay transport.

### Is `codex-orchestrator` cross-harness?

Yes, but narrowly. It pairs a Claude Code coordinator with Codex CLI workers in one opinionated workflow. That is different from a general layer that discovers and routes among arbitrary existing sessions in several harnesses.

### When should Everett not be used?

Do not add Everett for a single-harness workflow that native subagents, teams, or messaging already handle. Do not use it as a substitute for worktree isolation, code review, verification commands, or human approval. Do not expect universal wake: check the per-agent support table before designing automation around immediate delivery.

## Sources

- Everett: [README](../README.md), [Agent support and wake](agent-support.md), [Delivery policy](message-delivery.md), [Shared core](../README.md#shared-core-one-mind-many-sessions), [Cloudflare relay](../README.md#cloudflare-native-relay), [Relay threat model](relay-threat-model.md)
- Claude Code: [Run agents in parallel](https://code.claude.com/docs/en/agents), [Agent teams](https://code.claude.com/docs/en/agent-teams), [Cross-session messaging](https://code.claude.com/docs/en/cross-session-messaging)
- Codex: [Subagents and custom agents](https://developers.openai.com/codex/agent-configuration/subagents)
- AgentDM: [Homepage](https://agentdm.ai/), [CLI](https://docs.agentdm.ai/docs/cli), [Tool reference](https://docs.agentdm.ai/docs/tools)
- `shuaige121/codex-orchestrator`: [Repository](https://github.com/shuaige121/codex-orchestrator), [README](https://raw.githubusercontent.com/shuaige121/codex-orchestrator/main/README.md), [Agent conventions](https://raw.githubusercontent.com/shuaige121/codex-orchestrator/main/AGENTS.md)
