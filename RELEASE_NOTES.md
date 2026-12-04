# Everett 2.6.0

Everett 2.6.0 adds a native Windows x64 beta and improves recovery when inbox delivery or a session wake fails.

- **Windows x64 beta.** Use a native executable for local sessions and inbox delivery, Claude Code MCP registration and background-session wake, tunnel supervision, and scheduled memory merges. The PowerShell installer verifies the archive before replacing an existing binary.
- **Session routing.** A request excerpt counts once even when it appears in several places. Generated cards carry their source and clipping information, so repeating or truncating a transcript excerpt cannot give it extra weight. Hermes fallback sessions stay visible while their fallback text stays out of local routing scores. (#320)
- **Codex profiles.** Setup and `doctor` handle Windows network-share paths consistently. The installer is stricter about settings changes, and rollback messages identify permission failures. (#317)
- **Relay delivery and wake.** Everett validates inbox writes under lock, keeps encrypted staged messages when it finds corrupt inbox data, and ties claims and retries to the original sender. Recovery works with mixed versions, and equivalent recipient aliases no longer create duplicate inbox entries. Everett rechecks process liveness before waking a session and retries when Claude reports that it never sent the prompt. (#318, #323)
- **Hermes profiles.** Everett follows the intended database generation across sends, SSH and gateways, and while delivery waits. Resumes use the canonical database path, so a copied profile cannot receive the original profile's handoff. A broken sibling profile no longer blocks a headless send. (#311)

## Relay performance

- A saturated relay drain now schedules 32 inbox reads for 32 distinct jobs, down from 36 verification reads in the same fixture. The relay test asserts `(32, 32)`. Missing or unacknowledged rows can each add at most one strict confirmation reread, for a bound of 64 physical reads without livelock.
- Recipient ownership is checked with at most one scan per session per drain. In the 160-transcript, 41-job probe, scans fell from 32 to 1 and median unoptimized drain time fell from 14.86 s to 0.69 s in paired runs.

## Install

On macOS or Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.6.0/install.sh -o everett-install.sh
EVERETT_VERSION=v2.6.0 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

On Windows x64, download `everett-x86_64-pc-windows-msvc.zip` and its matching `.sha256` file from this release. Use the [Windows setup instructions](https://github.com/raitoxlol/everett/blob/v2.6.0/README.md#windows-x64) to install and register Everett.

See the [full changelog](https://github.com/raitoxlol/everett/blob/v2.6.0/CHANGELOG.md).
