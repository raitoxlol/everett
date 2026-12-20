# Everett 2.9.0

Everett now shows agents nine local MCP tools by default, down from 24. The tool list takes about 62% fewer bytes as compact JSON. Restart your MCP client after upgrading to refresh the list.

## Find sessions and track requests

- Use `everett_ls()` to list sessions or `everett_ls(query="release", limit=5)` to search. A query returns the same ranked results as `everett_search`.
- Use `everett_status()` for recent sends or `everett_status(to="alice")` to filter them, just like `everett_sent`. Pass `message_id` alone to check a reply.
- The other seven tools are `everett_route`, `everett_send`, `everett_inbox`, `everett_whoami`, `everett_learn`, `everett_recall` and `everett_skill`.

## Compatibility

Existing tool names still work when called directly. If your client needs to discover all 24 tools, start the server with `everett connect mcp --all-tools`. Native Hermes still gets the full list. Gateway permissions are unchanged.

## Install

On macOS or Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.9.0/install.sh -o everett-install.sh
EVERETT_VERSION=v2.9.0 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

On Windows x64, download `everett-x86_64-pc-windows-msvc.zip` and its matching `.sha256` file from this release. Use the [Windows setup instructions](https://github.com/raitoxlol/everett/blob/v2.9.0/README.md#windows-x64) to install and register Everett.

See the [full changelog](https://github.com/raitoxlol/everett/blob/v2.9.0/CHANGELOG.md#290-2026-12-21).
