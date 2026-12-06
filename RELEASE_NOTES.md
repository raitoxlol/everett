# Everett 2.6.1

Everett 2.6.1 is a patch release. The main fix is that Everett can read and write current Teresis schema-4 memory databases.

- **Teresis memory.** Everett opens existing Teresis memory databases with schema versions 1 through 4 in place, without migrating or changing the schema version. It initializes only empty databases at schema 4, and refuses unknown or newer versions without touching the file. (#347)
- **MCP Registry packages.** Release tags now also publish per-platform `.mcpb` bundles and a `server.json` for the official MCP Registry. Publishing to the registry stays a separate authenticated step. (#345)
- This release also includes Hermes live-wake pinging with inbox fallback, tighter `everett_control` capability checks, and a security fix that stops passing credential-bearing `EVERETT_*` environment variables to spawned harnesses. See the changelog for the full list.

## Install

On macOS or Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.6.1/install.sh -o everett-install.sh
EVERETT_VERSION=v2.6.1 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

On Windows x64, download `everett-x86_64-pc-windows-msvc.zip` and its matching `.sha256` file from this release. Use the [Windows setup instructions](https://github.com/raitoxlol/everett/blob/v2.6.1/README.md#windows-x64) to install and register Everett.

See the [full changelog](https://github.com/raitoxlol/everett/blob/main/CHANGELOG.md#261-2026-12-06).
