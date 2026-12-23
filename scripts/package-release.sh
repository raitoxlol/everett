#!/bin/sh
# Build the release archive from an already built native Everett binary.
set -eu

if [ "$#" -ne 3 ]; then
    echo "usage: $0 TARGET BINARY OUTPUT_DIR" >&2
    exit 2
fi
case "$1" in
    x86_64-unknown-linux-musl|aarch64-unknown-linux-musl|x86_64-apple-darwin|aarch64-apple-darwin) ;;
    *) echo "everett: unsupported release target: $1" >&2; exit 2 ;;
esac

name="everett-$1"
binary="$2"
out="$3"
root="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
mkdir -p "$out"
work="$(mktemp -d "$out/.everett-package.XXXXXX")"
trap 'rm -rf "$work"' EXIT

mkdir "$work/$name"
install -m 755 "$binary" "$work/$name/everett"
cp "$root/LICENSE" "$work/$name/LICENSE"
cat > "$work/$name/README.md" <<'EOF'
# Everett

Everett routes requests, messages, skills, and shared memory across supported
coding-agent sessions from a CLI or MCP client.

Try `./everett ask --demo` before setup. It runs a question through three
temporary inboxes with scripted replies. No login or model access is needed.

Run `./everett --version` to verify the binary starts. Put the executable on
your PATH, then run `everett onboard --yes --no-backfill` to apply local setup
and `everett doctor` to check it. Local MCP tools need no account; `everett login`
is only for the Cloudflare relay.

See the [Quickstart](https://github.com/raitoxlol/everett#quickstart) and
[agent support guide](https://github.com/raitoxlol/everett/blob/main/docs/agent-support.md).
EOF
(
    cd "$work"
    COPYFILE_DISABLE=1 tar --no-xattrs -czf "$name.tar.gz" "$name"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
    else
        shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256"
    fi
)
mv -f "$work/$name.tar.gz" "$out/$name.tar.gz"
mv -f "$work/$name.tar.gz.sha256" "$out/$name.tar.gz.sha256"
