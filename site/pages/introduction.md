Everett is an open-source CLI and MCP server, written in Rust under the MIT license, that lets AI
coding-agent sessions see each other, hand off work, and reply. It works with Claude Code, Codex, OMP,
Pi, Hermes Agent, Grok CLI, Devin CLI, and Muse Code, and its default routing runs locally with no model call.

Everett reads the sessions your agents already run (read-only), keeps a short summary card for each one,
sends each new request to the right session, delivers messages and replies between agents,
and gives every session the same shared memory. You use it from the `everett` CLI;
your agents use it through `everett mcp`. It has no team supervisor: it does not split work
into tasks or prevent edit conflicts between agents.

The free CLI runs on macOS, Linux and Windows x64. Local CLI commands and SSH peers
need no Everett account. Release 2.6.1 requires `everett login` for every MCP tool call.
Ask your client to call `everett_ls`. A list, even an empty one, confirms it can use
the tool. See [account setup](/auth/) for the difference between release and source builds.

## Works with

| Kind | Agents |
| --- | --- |
| Local agents | Claude Code · Codex · OMP · Pi · Hermes Agent · Grok CLI · Devin CLI · Muse Code |
| Overlay | T3 Code threads, recognized through the underlying agent session each thread drives |
| Cloud agents | OpenAI dots, Grok Bot and the Muse VM agent, through registered external inboxes |
| Unverified | Hark |

A supported integration does not mean every agent can be woken. See
[Agent support and wake](/agent-support/) for the per-agent table.

## What it does

- **See every session.** `everett ls` lists recent sessions across every supported agent, one line each,
  by reading their existing files read-only. You do not need to launch sessions through Everett first.
- **Keep short summaries.** Each session gets a [card](/session-cards/) of 50 words or fewer: what it is
  working on, where it stands, and what is next. Agents write their own; hooks write a fallback.
- **Route to the right session.** `everett route "<text>"` finds the session a request belongs to and answers
  `SESSION`, `NEW`, or `ASK` with a confidence score. See [Routing](/routing/).
- **Send messages and get replies.** `everett send` routes and delivers: idle sessions run headless, verified Claude
  background sessions get a native inbox nudge, and replies land in the sender's inbox. See
  [Sending and live delivery](/live-delivery/).
- **Track status.** Sessions record `done`, `blocked`, `needs-input`, or `info` [events](/events/);
  blocked sessions notify you.
- **Share memory.** `everett learn` queues a project decision for the next [core merge](/shared-core/).
  By default it also tries to save a copy in `memory.db` for immediate lookup with `everett recall`.
- **Connect other devices.** Inbox-only [SSH peers](/cross-device/) or the end-to-end encrypted
  [Cloudflare relay](/cloudflare-relay/) connect sessions on other computers.

## How the pieces fit

```text
 harness stores (read-only)          Everett                         you / agents
 ───────────────────────────    ─────────────────────────    ───────────────────────────
 ~/.claude/projects        ─┐   discover → cards → route     everett ls / route / send
 ~/.codex/sessions          │   inbox  ~/.everett/inbox/      everett mcp  (everett_* tools)
 ~/.omp, ~/.pi, ~/.grok     ├─▶ events ~/.everett/events.jsonl everett dashboard (loopback)
 Hermes / Devin databases   │   core   ~/.everett/core/
 T3 Code statev2.sqlite    ─┘   peers  SSH · Cloudflare relay  hooks inject messages + core
```

A cloud agent can also reach an explicitly shared inbox on another device
signed in to the same account:

```text
 cloud agent → MCP gateway (exact inbox allowlist) → encrypted device relay → recipient inbox
 gateway inbox ← encrypted device relay ← correlated reply from the recipient
```

The [gateway queues the send](/gateway/#inboxes-on-your-other-devices); the
recipient must read the message and reply.

Everett keeps session cards and inboxes under `~/.everett/` by default. Learned facts can
also go into the [shared SQLite database](/shared-core/). The `everett_tasks` board lives
at `<project>/.everett/tasks.json`. A headless resume lets the harness append to its own history.

## Common questions

### What is Everett?

Everett is an open-source CLI and MCP server, written in Rust under the MIT license, that lets AI coding-agent sessions see each other, hand off work, and reply. It works with Claude Code, Codex, OMP, Pi, Hermes Agent, Grok CLI, Devin CLI, and Muse Code, and its default routing runs locally with no model call.

### Which agents does Everett work with?

Everett discovers sessions from eight local agents: Claude Code, Codex, OMP, Pi, Hermes Agent, Grok CLI, Devin CLI, and Muse Code. T3 Code threads are recognized through the agent session each thread drives. OpenAI dots, Grok Bot, and the Muse VM agent connect through registered external inboxes. ChatGPT connects through the Everett hosted plugin, Everett Local, or the MCP gateway.

### Does Everett call a language model to route requests?

Default routing is local and makes no model call. Jev is an optional router that needs its own API key and sends routing context to its API. Sending a request to a session runs the installed agent, which may contact its own model provider.

### Is Everett free and do I need an account?

Everett is free under the MIT license. The local CLI, hooks, MCP registration and SSH peers work without an Everett account. Release 2.6.1 requires `everett login` and an online check for every MCP tool call. Source builds with signed-out local MCP still need login for Cloudflare relay actions. Your agent provider may charge for model use.

### How do I install Everett?

On macOS and Linux, run `curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/main/install.sh | sh`. The script verifies the release checksum and installs to `~/.local/bin`. Homebrew users can run `brew install raitoxlol/tap/everett`. Windows x64 support is in beta and uses a PowerShell installer. Everett is not published on crates.io, PyPI, or npm; the packages named `everett` there are unrelated projects.

### Can every agent be woken when a message arrives?

No. Claude Code, OMP, Hermes, and T3 Code have local wake or nudge paths with different requirements. Other agents read new messages from their inbox through a hook or the `everett_inbox` tool. A delivery receipt shows that a message was queued or picked up; it does not show that the task is done.

### Does Everett coordinate a team of agents?

No. Everett has no team supervisor. It does not split work into tasks, assign workers, or prevent edit conflicts between agents. It finds sessions you already run and carries requests and replies between them.

### Is Everett free?

Yes. Everett is open source under the MIT license, and the source is on GitHub at https://github.com/raitoxlol/everett.

## Where to go next

| If you are… | Start with |
| --- | --- |
| Installing for the first time | [Quickstart](/quickstart/), then [Onboarding wizard](/onboarding/) |
| Connecting two agents end to end | [Connect Claude Code and Codex](/claude-code-codex/) or [Two Claude Code sessions](/two-claude-code-sessions/) |
| Choosing a coordination approach | [Everett and alternatives](/everett-alternatives/) |
| Learning the vocabulary | [Core concepts](/concepts/) |
| An AI agent with Everett tools | [Agent operating guide](/agent-guide/) and [MCP tools reference](/mcp/) |
| Looking up a command | [CLI reference](/cli/) |
| Connecting a second computer | [Cloudflare relay](/cloudflare-relay/) or [SSH peers](/cross-device/) |
| Connecting ChatGPT, a dot, or Grok Bot | [Integrations](/chatgpt/) |
| Debugging | [Troubleshooting](/troubleshooting/) |

## Reading these docs as an agent

Every page is also published as plain Markdown: append `.md` to the page path (for example
`/quickstart.md`) or use **View Markdown** in the page header. [`/llms.txt`](/llms.txt) lists
every page with a one-line summary and a *read when* hint, and [`/llms-full.txt`](/llms-full.txt)
concatenates the whole site into one file.

The pages are generated from `README.md` and `docs/` in the
[Everett repository](https://github.com/raitoxlol/everett); the repository is the source of truth.
