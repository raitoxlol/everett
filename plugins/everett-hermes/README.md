# Everett for Hermes Agent

Native Hermes Agent plugin (`plugin.yaml` + Python) for [Everett](https://github.com/raitoxlol/everett).

It connects Hermes to your local Everett runtime with per-session caller identity across CLI, TUI, Desktop, and shared messaging gateways. The portable `plugin.json` + `mcp.json` pair is retained only for other hosts that support Agent Plugins v1 but cannot load Hermes's native plugin manifest; that compatibility path registers an MCP server, not the native Hermes features.

## What it adds

- **Questions across local sessions** — [`everett_ask` and `everett_answers`](../../docs/ask.md) queue one question in up to 16 local inboxes and recover the independent answers for the bound Hermes session. Asking is queue-only. It requires a compatible Everett binary and the current verified Hermes installation.
- **Per-session bound Everett tools** (`everett` toolset): registers only tools declared in `plugin.yaml`, including `everett_directory` since plugin 0.2.1. It discovers their schemas from `everett mcp --harness hermes` and runs a bounded session-scoped stdio pool so shared gateways bind each conversation to its real Hermes session ID.
- **Prompt-cache-safe shared core**: registers a bounded `everett` system prompt section frozen once per new session, injecting card guidance and Everett's compact shared core without mutating the cached prompt mid-conversation.
- **Automatic inbox pickup**: skips missing inboxes with a `stat` check, verifies the active installation with Everett, streams validated `O_NOFOLLOW` + `0600` files directly with per-record bounds, and surfaces only validated message-ID notices in `pre_llm_call`, `transform_tool_result` (preserving JSON object structure), and `pre_verify`. Call `everett_inbox` to read message contents; raw sender text never enters hook nudges.
- **Session lifecycle and fallback cards**: binds per-session liveness on `on_session_start` without clobbering sibling Hermes sessions in the same gateway process and keeps live wake active across idle gaps after `on_session_end`. On `/new`, `on_session_reset` tears down the old session and binds the replacement, carrying the route key when available; `on_session_delete` clears session tracking and MCP resources without writing a fallback card, and `on_session_finalize` releases liveness and closes cached MCP processes. An `<!-- everett:auto -->` fallback card is created only when no card exists.
- **Ping by default**: `everett_send` pings the recipient when `mode` is omitted. Choose `mode: inbox` explicitly to queue a local message without invoking Everett’s owner webhook. Use `reply_to` to answer an inbox message.
- **Hermes sessions are pingable**: a session whose live-wake watcher is armed takes pings over Everett's `hermes-wake` transport. The message is queued and the watcher starts a turn within about a second. A Hermes ping with no armed watcher queues in the inbox as the fallback (`fallback: inbox`) instead of failing, and the message surfaces on the session's next turn. `--to <profile>` (MCP `to`) resolves to that profile's most recently active armed session, or while its host is starting, to the session the plugin most recently remembered.
- **Pingable across restarts**: the watcher remembers each wakeable session's route key in `<profile>/plugin-data/everett-hermes/wake-targets.json` (owner-only, up to 16 sessions seen in the last 14 days). It starts when the plugin loads. As soon as the host has a gateway injector, it restores those sessions and re-arms them, with no turn needed. Pings sent while the gateway is still booting are queued and woken once it can start turns. Closing or idle eviction keeps a session pingable; delete and `/new` forget its key. A per-session owner lock in the same directory keeps one watcher per session across Hermes processes.
- **Native `/everett` slash command**: `/everett status`, `/everett ls [hours]`, `/everett inbox`, `/everett card`, `/everett sent`, `/everett core`, and `/everett help` across CLI, TUI, Desktop, and gateway chats. With a valid bound session ID, `/everett card` works from local state. Inbox notices require the Everett executable. `/everett sent` reads local receipts for the session’s captured generation and works while signed out. The `everett_sent` MCP tool is local and works signed out.
- **Live inbox wake (on by default)**: a lightweight background watcher nudges active sessions via `ctx.inject_message` with validated local message IDs only (remote/relay traffic stays passive). It arms the session with `everett hook hermes_bind SID wake` so Everett knows it can ping it, and re-arms every 10 minutes. A refused nudge is retried on the next polls, then with a backoff capped at 30 seconds. Gateway and Desktop sessions also need `allow_gateway_injection: true` on the plugin entry. Live wake requires a session route key, which Hermes exposes to an in-process plugin only. It is therefore unavailable under `plugins.isolation: host` (see [Live wake under host isolation](#live-wake-under-host-isolation)); the plugin logs one line at load, and `/everett status`, `/everett inbox`, and the `everett_inbox`/`everett_status` tool descriptions say so. Set `live_wake: false` to turn it off.
- **Host isolation**: native tools, session binding, prompt context, and passive inbox hooks are unaffected; unread IDs still surface on ordinary turns. Keep host isolation enabled; `/everett inbox` lists unread message IDs from local session state, then use `everett_inbox` in an ordinary turn to read their contents. Live wake is the one feature that does not work there.

## Requirements

- **The Everett binary, installed separately.** This plugin is Python glue around the native
  `everett` executable; it does not bundle, download, or update that binary. Install Everett
  v2.5.0 or newer:

  ```sh
  curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/main/install.sh | sh   # ~/.local/bin, checksum-verified
  # or: brew tap raitoxlol/tap && brew install everett
  # or: cargo install --git https://github.com/raitoxlol/everett everett
  everett --version   # 2.5.0 or newer
  ```

  The plugin looks for `everett` in this order: the `binary` setting, `PATH`, then
  `~/.local/bin/everett`, `~/.cargo/bin/everett`, `/opt/homebrew/bin/everett`, and
  `/usr/local/bin/everett`. The fallbacks matter when Hermes runs as a launchd/systemd service
  with a minimal `PATH` such as `/usr/bin:/bin`. An explicit `binary` setting is authoritative,
  so a mistyped path is reported rather than silently replaced.

  With an older binary the plugin still loads, but each tool call returns an upgrade message
  naming the found path, its version, and the 2.5.0 minimum. Without any binary it registers its
  declared tools and each call lists every location checked plus the one install command.
  The plugin uses the local runtime's directory, not the hosted gateway's
  address book.
  Everett 2.4.1 labels exact IDs; runtimes that advertise `name` can filter those IDs
  by name. Either way, pass `ids`.
- No account is needed for local tools. Run `everett login` in the same local Everett profile only for
  Cloudflare relay and cross-device features. Everett 2.6.1 and older require it for every tool call.
- Hermes Agent `>=0.20` with native plugin support (tested on 0.23.3).

### Known issues

- **Everett installed but not found under a service manager.** launchd/systemd often start
  Hermes with a minimal `PATH`. The plugin checks `~/.local/bin/everett`, `~/.cargo/bin/everett`,
  `/opt/homebrew/bin/everett`, and `/usr/local/bin/everett` after `PATH`, so a Homebrew, cargo,
  or `install.sh` install is found without editing the service environment. If Everett is
  unavailable when a tool runs, follow the tool error: it lists every checked location;
  set `plugins.entries.everett-hermes.settings.binary` to the absolute path, or reinstall with
  `curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/main/install.sh | sh`, then
  restart Hermes.
- **Everett older than 2.5.0.** The plugin loads, but tool calls return a message naming the
  found path, its version, and the minimum instead of failing obscurely. Upgrade with
  `curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/main/install.sh | sh` or
  `cargo install --git https://github.com/raitoxlol/everett everett`.

- **Runtime lacks Hermes queue-only inbox support.** The native plugin checks the
  running binary for this capability. Update the Everett binary to enable new
  `mode=inbox` sends and broadcasts. Replies and inbox reads still work with
  Everett 2.5.0. Local inbox delivery skips Everett's owner webhook. Remote inbox
  delivery follows the receiving device's automation policy.

## Install

From GitHub:

```sh
hermes plugins install raitoxlol/everett#plugins/everett-hermes --no-enable
hermes plugins enable everett-hermes
```

From a local Everett Git checkout:

```sh
hermes plugins install "file:///absolute/path/to/everett#plugins/everett-hermes" --no-enable
hermes plugins enable everett-hermes
```

On a brand-new Hermes profile, `enable` can refuse once with "Plugin configuration changed since
this selection was read; retry" while Hermes finishes its first background dependency sync. Wait a
few seconds and run it again; config is unchanged until it succeeds.

Restart Hermes (or the Hermes gateway) after enabling. Remove it with `hermes plugins remove everett-hermes`.

If you previously added a manual `mcp_servers.everett` entry, remove it from the active profile's `config.yaml` so Hermes does not expose duplicate Everett tools. The default profile uses `~/.hermes/config.yaml`; `everett install-mcp --hermes` prints its manual fallback for that default path, so adapt it to the selected profile when using a named profile or custom `HERMES_HOME`. It does not edit configuration or support `--apply`. The manual entry has no session-ID override, so process detection can bind only one unambiguous interactive Hermes CLI session in the server's directory. An explicit `EVERETT_SESSION_ID` or `HERMES_SESSION_ID` binds that one session instead; it does not provide the native plugin's per-session gateway binding.

## Active Hermes profile and doctor

`everett doctor` inspects the selected profile's plugin files and `config.yaml`. It reports native plugin installation/enablement, recognizes an older portable package, and flags a manual `mcp_servers.everett` entry when it duplicates an enabled native plugin. It checks configuration state; it does not prove that a running Hermes client loaded the plugin or that a session call works.

Profile selection follows Hermes's home settings: a non-empty `HERMES_HOME` overrides the default root, with `~/` (or `~\` on Windows) expanded against OS `$HOME`; otherwise the root is `$HOME/.hermes` (not `EVERETT_HOME`). A valid non-`default` name in that root's `active_profile` selects `profiles/<name>` when that directory exists; otherwise the root/default profile is inspected. Edit settings and remove duplicate MCP entries in the selected profile's `config.yaml`.

### Profile scope

The plugin passes the context-resolved `HERMES_HOME` and `EVERETT_HERMES_PROFILE` to every Everett child it starts. Inside Hermes, `everett ls`, session search, routing and `everett_send` therefore discover sessions in the calling profile's `state.db`. For Hermes targets, use `mode: inbox` to queue against the selected database generation. Cross-profile access is an owner decision: set `hermes.cross_profile = true` in `~/.everett/config.toml`, or start Hermes with `EVERETT_HERMES_CROSS_PROFILE=1`. There is no tool argument for it, so a model cannot widen its own scope. With no profile passed (an `everett` binary run outside Hermes), listing keeps its previous all-profiles behaviour.

Inbox delivery, replies, and notices use the generation recorded in the Hermes
database. The plugin captures it when the session starts and confirms ownership
once Hermes persists the session row. Resumed sessions can do both at their
first pre-LLM hook. A warm MCP child checks that pin for every delivery call,
including relay sends and control actions that start, send, or wake sessions.
If the profile could not be verified at startup or the database generation
changes, reopen the session. Delivery requires a runtime that advertises
`everettVerifiedRecipientInbox` with `installationGeneration: 2` and a native
plugin that supplies the pin. Install updates to both before restarting Hermes
or its gateway.

Pickup waits until Everett can read the profile databases and verify one owner
for the session ID. Older Hermes rows without a generation binding require a
direct-terminal rebind if eligible. See [message delivery recovery](../../docs/message-delivery.md#local-send-receipts)
for legacy rows, restored databases, and relay registration.

## Portable and manual MCP alternatives

Use the portable `plugin.json`/`mcp.json` pair only with a non-Hermes host that accepts Agent
Plugins v1 metadata but not Hermes's native `plugin.yaml` manifest. It launches
`everett mcp --harness hermes` and provides MCP tools only; it does not register the Python plugin,
per-session native bridge, hooks, prompt context, skill, `/everett` command, automatic cards, or
live wake. The MCP server still needs `EVERETT_SESSION_ID`/`HERMES_SESSION_ID` in its environment
or a detectable Hermes process for session-bound calls. Use the native plugin
for inbox and delivery calls that require a generation pin.

The manual `everett install-mcp --hermes` entry is a separate basic setup for Hermes itself, not
the portable Agent Plugins fallback. Use it only instead of the native plugin; the printed entry
does not add the native plugin's per-session bridge, hooks, or commands, and a static session ID
binds only that one session. Use the native plugin for generation-bound delivery.

## Settings

Configure optional settings under `plugins.entries.everett-hermes.settings` in the active profile's `config.yaml` (the default profile uses `~/.hermes/config.yaml`):

```yaml
plugins:
  entries:
    everett-hermes:
      # Required by Hermes for live_wake to start turns in gateway and Desktop sessions:
      allow_gateway_injection: true
      settings:
        binary: ""              # Optional absolute path; otherwise PATH then well-known install dirs
        inject_core: true       # Freeze Everett core + card note into new session prompts
        inbox_hooks: true       # Surface unread validated message IDs on turn/tool/verify hooks
        auto_cards: true        # Write fallback <!-- everett:auto --> cards on session end
        live_wake: true         # Background watcher using ctx.inject_message (in-process only)
        wake_poll_seconds: 1.0  # Poll interval for live_wake (1.0-60.0s)
        max_cached_clients: 16  # Max per-session MCP subprocesses kept warm (1-64)
```

### Live wake under host isolation

With `plugins.isolation: host` Hermes imports this plugin into a separate plugin-host process and
talks to it only over `ctx`. `ctx.inject_message` still exists there, but it needs the target
session's route key, and Hermes gives out-of-process plugin code no session context: hook payloads
carry `session_id`, not the route key, and the task-local `HERMES_SESSION_KEY` that in-process code
reads is never bound in the host. A route key only reaches a plugin as a slash-command handler
keyword, which is not available for an idle session.

So with `live_wake: true` and host isolation the plugin does not start the watcher. It logs one
line at load, `/everett status` reports `Live wake: unavailable (plugins.isolation: host - no
session route key in Hermes's plugin host)`, and `/everett inbox` plus the `everett_inbox` and
`everett_status` tool descriptions say the same. Inbox pickup keeps working: unread IDs surface on
the session's next turn through `pre_llm_call`, `transform_tool_result`, and `pre_verify`, and
`/everett inbox` lists them without a turn. To get idle wake, run the plugin with
`plugins.isolation: in_process` (the default) and keep `live_wake: true`.

## Security model

- **No fabricated identity**: native tool calls require a valid Hermes session ID and never fall back to process-based heuristics. Foreign harness env vars (`CLAUDE_SESSION_ID`, `CODEX_THREAD_ID`, etc.) are stripped from child processes.
- **Allowlisted child environment**: the `everett` child gets only `PATH`, `HOME`, the locale/terminal/temp names, `XDG_*`, `SSH_AUTH_SOCK`, `HERMES_HOME`/`HERMES_PROFILE`, and `EVERETT_*`. Provider keys (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, ...) are never forwarded. The only secret added back is `TYPESAFE_API_KEY`, declared in `plugin.yaml` and read through `agent.secret_scope.get_secret`.
- **Account boundary**: local tools need no account. Everett verifies `everett login` online before any Cloudflare relay operation.
- **Untrusted inbox isolation**: inbox hooks and live wake traverse owned, non-group/world-writable ancestor directories and read only user-owned, private (`0600`) regular files via `O_NOFOLLOW` with per-record bounds, validate session and message IDs against strict ASCII patterns, exclude relay and named-peer records from live wake, and emit only constant-template notices containing IDs—never raw sender text.
- **Approval policy**: Hermes requires approval for every operation that can start or nudge a turn: any `everett_send` or `everett_broadcast` whose `mode` is not exactly `inbox` (a missing mode means ping, and unrecognized modes count too), replies included, plus `everett_retry`. Queue-only calls (`mode: "inbox"`, `everett_agent_send`) need no approval. A profile owner can set `allow_ping_without_prompt: true` under `plugins.entries.everett-hermes.settings` to grant standing permission for ordinary `everett_send` pings. Everett still applies its transport rules, and Hermes keeps its approval checks for broadcasts, spawns, resumes, automatic delivery, run-starting controls, and T3 wake retries. Headless Hermes runs started by Everett cannot start further runs. On Hermes hosts that expose final-tool authorization, the plugin registers `pre_tool_authorize` so the policy sees the final tool arguments after rewrites. Older hosts use the legacy `pre_tool_call` hook instead.
- **No recursion**: when Everett spawns Hermes with `EVERETT_SEND` set, prompt injection, inbox hooks, auto-cards, and live wake stay silent.

## What it runs and touches

- **Subprocesses:** the local `everett` executable only: `everett mcp --harness hermes` (a bounded
  pool of up to `max_cached_clients` stdio processes, closed when sessions finalize) and short
  `everett hook ...` / CLI calls for session binding, prompt context, cards, and `/everett`.
- **Files outside the plugin:** reads the current session's Everett inbox under `~/.everett/inbox/`
  (or `$EVERETT_HOME`) and writes a fallback card under `~/.everett/cards/` on session end when none
  exists. It does not read Hermes credentials or other sessions' inboxes.
- **Background work:** none by default. With `live_wake: true` in-process, one thread polls local
  inbox file metadata every `wake_poll_seconds` (1-60s) and calls `ctx.inject_message` with message
  IDs only. Under `plugins.isolation: host` no thread starts (see
  [Live wake under host isolation](#live-wake-under-host-isolation)).
- **Network:** the plugin opens no connections itself. The `everett` binary contacts Everett's
  account and relay service only for what you configure there (`everett login`, cross-device or
  hosted inbox delivery).
- **No telemetry and no self-update.** Updates come only from a new catalog pin.

## Verify

Validate the plugin with Hermes:

```sh
hermes plugins doctor plugins/everett-hermes --ci
hermes plugins validate plugins/everett-hermes
```

Run the unit and integration test suite:

```sh
python3 -m unittest discover -s plugins/everett-hermes/tests -v
```

Run the opt-in end-to-end smoke test against real `everett` and `hermes` executables (using isolated temp homes and loopback model/auth fixtures):

```sh
python3 plugins/everett-hermes/tests/smoke.py \
  --everett-binary /path/to/everett \
  --hermes-executable /path/to/hermes
```
