# Everett 2.5.4

Everett 2.5.4 improves relay recovery, speeds up T3 session discovery and MCP inbox pickup, and checks each native archive before publication.

- **Relay recovery.** A newly authenticated receiver can reclaim an old WebSocket slot for its device and scan for queued messages. The public Cloudflare Worker also batches presence writes, skips unchanged expiry alarms, and uses one query for the device directory. The Mac and NUC exchanged a single request and correlated reply through the deployed relay after the update.
- **MCP inbox and T3 discovery.** An inbox batch is sized in one pass, and duplicate message IDs no longer produce duplicate entries. T3 discovery uses indexed provider joins. In local synthetic fixtures, the largest speedups were 54× for inbox pickup and 217× for T3 listing without lookup indexes. Results vary by workload and database indexes.
- **Hermes handoffs.** The native plugin finds Everett outside a service's reduced `PATH`, keeps `ping` as its default, and asks for approval before a broadcast resumes agents. It also reports when host isolation prevents idle wake.
- **Terminal onboarding.** Setup keeps accepting keyboard input after a terminal resize.
- **Install integrity.** Pinned installs check the downloaded archive and exact version before replacing an existing executable. Release builds check the extracted archive through the installer, CLI, MCP, gateway, tunnel, and plugin fixtures.

Install the runtime on macOS or Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.5.4/install.sh -o everett-install.sh
EVERETT_VERSION=v2.5.4 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

See the [full changelog](https://github.com/raitoxlol/everett/blob/v2.5.4/CHANGELOG.md).
