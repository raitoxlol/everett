# Everett control capability matrix

Generated from `everett-rs/src/capability.rs`; do not edit by hand.

Selection applies only when starting a new session. Everett does not infer effective provider, model, or effort after dispatch.

## Operations

| Harness | Create | Resume | Steer | Cancel | Wake | Inbox | Read | Hooked |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| t3 | supported | supported | partial<br>thread send can start, queue, or steer a turn, but never interrupts or promises pickup | impossible<br>the t3 CLI exposes no interrupt or cancel command | supported | partial<br>queue-only inbox pickup is manual inside the provider session | supported | false |
| claude | supported | supported | impossible<br>no verified harness surface injects into a running headless turn | unsupported<br>Claude has a background-stop surface, but Everett does not own or verify an interactive process it may stop | unsupported<br>everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume | supported | supported | true |
| codex | supported | supported | impossible<br>no verified harness surface injects into a running headless turn | impossible<br>no verified non-interactive cancel surface exists for sessions Everett does not own | unsupported<br>everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume | supported | supported | true |
| omp | supported | supported | partial<br>the optional Everett OMP extension can steer pending inbox text after a tool result | impossible<br>no verified non-interactive cancel surface exists for sessions Everett does not own | unsupported<br>everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume | supported | supported | true |
| pi | supported | supported | unsupported<br>Everett's Pi integration has no verified steer surface | impossible<br>no verified non-interactive cancel surface exists for sessions Everett does not own | unsupported<br>everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume | partial<br>queues only; the installed Pi extension exposes MCP tools but no automatic inbox consumer | supported | false |
| hermes | supported | partial<br>only verified CLI sessions in the selected Hermes installation/profile resume | unsupported<br>Everett has no verified active-turn steer surface for Hermes | impossible<br>no verified non-interactive cancel surface exists for sessions Everett does not own | unsupported<br>everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume | supported | supported | true |
| grok | supported | supported | impossible<br>no verified harness surface injects into a running headless turn | impossible<br>no verified non-interactive cancel surface exists for sessions Everett does not own | unsupported<br>everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume | supported | supported | true |
| devin | supported | supported | impossible<br>no verified harness surface injects into a running headless turn | impossible<br>no verified non-interactive cancel surface exists for sessions Everett does not own | unsupported<br>everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume | partial<br>queues only; Devin hooks bind identity but do not automatically consume inbox messages | partial<br>ATIF JSON transcripts read; SQLite-backed sessions are not readable yet | false |
| muse | supported | impossible<br>muse exec --session-id only assigns a session id; muse resume is interactive and accepts no prompt | impossible<br>no verified harness surface injects into a running headless turn | impossible<br>no verified non-interactive cancel surface exists for sessions Everett does not own | unsupported<br>everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume | supported | unsupported<br>Everett's Muse transcript adapter is not implemented | true |

Wake cells are scoped to `everett_control action=wake`. `everett_send mode=ping` is separate: T3 bindings, exact verified attached Claude background sessions, and live OMP watcher extensions can be nudged conditionally; consumption is not confirmed. Other harnesses have no immediate wake surface.

## Selection

| Harness | Provider | Model | Effort | Verified CLI |
| --- | --- | --- | --- | --- |
| t3 | supported | unsupported<br>the protocol-4 local runtime does not reject unknown exact models before thread creation; use the attested T3 MCP gateway path instead | unsupported<br>t3 exposes --option id=value, but option ids and accepted values depend on the selected provider instance and model; Everett has no deterministic safe mapping | t3 v0.1.12-nightly.20261124.5191: thread start/send/show help |
| claude | impossible<br>only T3 starts accept provider | unsupported<br>no local exact-model catalog or verified strict pre-launch rejection exists | supported<br>low, medium, high, xhigh, max | claude 2.1.336: --help |
| codex | impossible<br>only T3 starts accept provider | supported<br>`-m`<br>validation: catalog | supported<br>low, medium, high, xhigh, max, ultra | codex-cli 0.174.0: exec --help and bundled model catalog |
| omp | impossible<br>only T3 starts accept provider | unsupported<br>the CLI fuzzy-matches model selectors, so Everett cannot prove the exact model before launch | supported<br>minimal, low, medium, high, xhigh, max | omp 19.4.3: --help |
| pi | impossible<br>only T3 starts accept provider | unsupported<br>the CLI fuzzy-matches model selectors, so Everett cannot prove the exact model before launch | unsupported<br>pi clamps --thinking to the selected model's levels, so Everett cannot validate the exact effective effort before launch | pi 1.8.0: --help |
| hermes | impossible<br>only T3 starts accept provider | unsupported<br>no local exact-model catalog or verified strict pre-launch rejection exists | supported<br>minimal, low, medium, high, xhigh, max, ultra | Hermes Agent 0.23.3: chat --help |
| grok | impossible<br>only T3 starts accept provider | unsupported<br>no local exact-model catalog or verified strict pre-launch rejection exists | supported<br>minimal, low, medium, high, xhigh, max | grok 1.0.100: --help plus local CLI validation text |
| devin | impossible<br>only T3 starts accept provider | unsupported<br>no local exact-model catalog or verified strict pre-launch rejection exists | impossible<br>the devin CLI has no effort flag | devin 3000.16.16: --help |
| muse | impossible<br>only T3 starts accept provider | unsupported<br>no local exact-model catalog or verified strict pre-launch rejection exists | supported<br>minimal, low, medium, high, xhigh, max, ultra | Muse Code 1.4.25: --help, exec --help, resume --help |
