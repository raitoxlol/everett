# Everett 2.5.0

The Hermes plugin (0.2.2) asks the user before the model starts or resumes another agent run. Child processes get an allowlisted environment, so provider keys stay with the CLI that owns them, and the binary no longer reads Hermes's `.env` (#296).

Hermes listing, search and resume stay inside the calling profile. To allow cross-profile access, set `hermes.cross_profile = true` in `~/.everett/config.toml`. This is the behaviour change behind the minor version.

Gateways can name shared inboxes in an address book and reach allowlisted inboxes on the owner's other devices (#281, #289). See the changelog for every fix since 2.4.1.

Install the runtime on Linux or macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/v2.5.0/install.sh -o everett-install.sh
EVERETT_VERSION=v2.5.0 sh everett-install.sh
export PATH="$HOME/.local/bin:$PATH"
everett --version
```

See the [full changelog](https://github.com/raitoxlol/everett/blob/v2.5.0/CHANGELOG.md).
