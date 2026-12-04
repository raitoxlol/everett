# Everett 2.6.0

Everett 2.6.0 is a reliability release focused on getting messages to the right agent session. It also adds a Windows x64 beta.

- **Message recovery.** Everett keeps pending messages if an inbox is damaged and remembers wake attempts across restarts. It retries when Claude Code confirms it never sent the prompt. (#318, #323)
- **Duplicate deliveries.** Retries and different addresses for the same inbox no longer create extra copies of a message. (#318, #323)
- **Finding the right session.** Repeated or shortened excerpts no longer give a session extra weight when Everett chooses where to send a request. Everett also keeps a handoff tied to the intended Hermes profile, even if the profile was copied or another profile is broken. (#311, #320)
- **Windows x64 beta.** Use Everett for local sessions and inbox delivery, connect to Claude Code and wake its background sessions, keep tunnels running, and schedule memory merges. The PowerShell installer checks the download before replacing your existing copy.
- **Codex profiles.** Setup and `everett doctor` handle profiles on Windows network shares. If setup cannot restore a setting because of a permissions problem, it says so. (#317)

## If you're upgrading from 2.5.0

2.6.0 includes the inbox pickup and T3 session listing improvements from 2.5.4. In tests with synthetic data, inbox pickup through MCP was up to 54× faster. T3 session listing was up to 217× faster on databases without lookup indexes and about 1.3× to 6× faster on databases that already had them. [2.5.4 notes](https://github.com/raitoxlol/everett/blob/v2.5.4/RELEASE_NOTES.md)

## Install

On macOS or Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.6.0/install.sh -o everett-install.sh
EVERETT_VERSION=v2.6.0 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

On Windows x64, download `everett-x86_64-pc-windows-msvc.zip` and its matching `.sha256` file from this release. Use the [Windows setup instructions](https://github.com/raitoxlol/everett/blob/v2.6.0/README.md#windows-x64) to install and register Everett.

See the [full changelog](https://github.com/raitoxlol/everett/blob/main/CHANGELOG.md#260-2026-12-04).
