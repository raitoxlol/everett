#!/bin/sh
# Install or update the prebuilt everett binary from GitHub releases.
#   curl -fsSL https://raw.githubusercontent.com/raitoxlol/everett/main/install.sh | sh
# EVERETT_VERSION=vX.Y.Z pins a release; EVERETT_INSTALL_DIR overrides ~/.local/bin.
set -eu

repo="raitoxlol/everett"
version="${EVERETT_VERSION:-latest}"
dir="${EVERETT_INSTALL_DIR:-$HOME/.local/bin}"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Linux-x86_64) target=x86_64-unknown-linux-musl ;;
  Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-musl ;;
  *) echo "everett: no prebuilt binary for $(uname -s) $(uname -m); use: cargo install --locked --git https://github.com/$repo everett" >&2; exit 1 ;;
esac

if [ "$version" = latest ]; then
  base="https://github.com/$repo/releases/latest/download"
else
  base="https://github.com/$repo/releases/download/$version"
fi
archive="everett-$target.tar.gz"

tmp="$(mktemp -d)"
staged=""
trap 'rm -rf "$tmp"; if [ -n "$staged" ]; then rm -f "$staged"; fi' EXIT
curl -fsSL "$base/$archive" -o "$tmp/$archive"
curl -fsSL "$base/$archive.sha256" -o "$tmp/$archive.sha256"
# Check the downloaded archive itself. The manifest cannot select another input.
if ! read -r expected listed extra < "$tmp/$archive.sha256" ||
   [ "${listed#\*}" != "$archive" ] || [ -n "$extra" ]; then
  echo "everett: checksum manifest does not name $archive" >&2
  exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum < "$tmp/$archive")"
else
  actual="$(shasum -a 256 < "$tmp/$archive")"
fi
if [ "${actual%% *}" != "$expected" ]; then
  echo "everett: checksum mismatch for $archive" >&2
  exit 1
fi

tar -xzf "$tmp/$archive" -C "$tmp"
mkdir -p "$dir"
if [ -d "$dir/everett" ]; then
  echo "everett: install destination is a directory: $dir/everett" >&2
  exit 1
fi
staged="$(mktemp "$dir/.everett-install.XXXXXX")"
install -m 755 "$tmp/everett-$target/everett" "$staged"
if ! installed_version="$("$staged" --version)"; then
  echo "everett: downloaded binary failed its version check; existing installation preserved" >&2
  exit 1
fi
case "$installed_version" in
  everett\ [0-9]*) ;;
  *) echo "everett: downloaded binary returned an invalid version; existing installation preserved" >&2; exit 1 ;;
esac
first_line="$(printf '%s\n' "$installed_version" | head -n 1)"
if [ "$version" != latest ] && [ "$first_line" != "everett ${version#v}" ]; then
  echo "everett: expected $version, got $first_line; existing installation preserved" >&2
  exit 1
fi
mv -f "$staged" "$dir/everett"
staged=""
echo "installed $first_line to $dir/everett"

# Print commands that work when pasted as they are. Unless a plain `everett`
# already runs this copy, first put its folder ahead on PATH.
bin="$(CDPATH='' cd -- "$dir" && pwd)"
found="$(command -v everett || true)"
echo
if [ ! "$found" -ef "$bin/everett" ]; then
  if [ -n "$found" ]; then
    printf '%s comes first on your PATH. Put this install ahead of it (add the line to your shell profile to keep it):\n' "$found"
  else
    printf '%s is not on your PATH. Run this (and add the line to your shell profile to keep it):\n' "$bin"
  fi
  if [ "$bin" = "${HOME:-}/.local/bin" ]; then
    echo '  export PATH="$HOME/.local/bin:$PATH"'
  else
    printf "  export PATH='%s':\"\$PATH\"\n" "$(printf '%s' "$bin" | sed "s/'/'\\\\''/g")"
  fi
fi
# Pinned releases can predate the grouped commands.
setup=onboard
doctor=doctor
case "$("$bin/everett" --help)" in
  *"everett setup "*) setup=setup; doctor="setup doctor" ;;
esac
echo "Back up settings and connect detected agents:"
echo "  everett $setup --yes --no-backfill"
echo "Check the setup:"
echo "  everett $doctor"
echo "To review changes first, run \`everett $setup\` without flags."
