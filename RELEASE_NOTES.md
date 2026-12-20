# Everett 2.8.0

Everett now has nine top-level commands, down from 39. Existing 2.x commands and agent registrations still work. Run `everett --help` to see the new layout.

## Find a session and follow a request

1. Run `everett setup` for local setup. Press Enter twice to review what will change, then `a` to apply. Sign-in is optional for local use.
2. Run `everett ls`. Copy the `--to` line for your session and paste it after `everett send "Review this change" --mode inbox --dry-run` to preview delivery. Remove `--dry-run` to queue the message without starting a live agent turn.
3. Run `everett status` to see which requests are queued, picked up or answered. Use `everett status MESSAGE_ID` to read a reply.

Use `everett ls --peer NAME` to find sessions over SSH and `everett status --peer NAME MESSAGE_ID` to check a remote request. Remote sends require `--mode inbox`.

## Other changes

- Setup skips historical counts. Directory lookups reuse T3 discovery results, and exact sends skip unrelated session cards.
- The CLI and local MCP share the same delivery rules. If Everett cannot read the evidence for a delivery, the status list shows `UNKNOWN`. JSON and MCP listings keep their existing formats.
- Setup, inbox replies, events, memory, account actions and connections each have their own place in help. For example, use `everett memory recall "release checklist"` to search shared memory.

## Install

On macOS or Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.8.0/install.sh -o everett-install.sh
EVERETT_VERSION=v2.8.0 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

On Windows x64, download `everett-x86_64-pc-windows-msvc.zip` and its matching `.sha256` file from this release. Use the [Windows setup instructions](https://github.com/raitoxlol/everett/blob/v2.8.0/README.md#windows-x64) to install and register Everett.

See the [full changelog](https://github.com/raitoxlol/everett/blob/v2.8.0/CHANGELOG.md#280-2026-12-20).
