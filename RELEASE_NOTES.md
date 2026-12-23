# Everett 2.9.1

This release fixes a way messages could be lost, makes hooks much faster, and adds one command to update Everett across the agents on a device.

## Reliable and faster hooks

- A hook now shows a message before it tidies up. Before, a hook stopped at its time limit could mark a message as read without showing it.
- On a synthetic history of 566 sessions and 909 live records on one Linux machine, the hook took about 5 ms with nothing new (about 450 ms in 2.9.0) and under 50 ms with a message (about 450 ms). `everett ls` took about 160 ms (about 470 ms). Run `scripts/bench-hooks.py` to repeat this.

## Update from one command

- `everett setup update --apply` installs the latest release, checks its checksum and moves Everett's hooks and MCP entries to it. `--rollback` undoes it. Agents can run it too.
- `everett setup update --auto on` does this daily. It is off by default.
- `everett setup doctor` lists the version each access point runs.

## Clearer receipts

- A headless agent that exits without a reply is reported as `NO REPLY` with `delivered: false`. It used to be reported as delivered. Check scripts that read `delivered` after a headless send. `process_exited` reports the exit.
- Relay messages wait 24 hours for a sleeping device instead of one.
- `everett setup doctor` warns seven days before the Cloudflare sign-in expires.

## Install

On macOS or Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.9.1/install.sh -o everett-install.sh
EVERETT_VERSION=v2.9.1 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

On Windows x64, download `everett-x86_64-pc-windows-msvc.zip` and its matching `.sha256` file from this release. Use the [Windows setup instructions](https://github.com/raitoxlol/everett/blob/v2.9.1/README.md#windows-x64) to install and register Everett.

See the [full changelog](https://github.com/raitoxlol/everett/blob/v2.9.1/CHANGELOG.md#291).
