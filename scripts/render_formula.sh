#!/bin/sh
# Print the Homebrew formula for the prebuilt binaries: render_formula.sh VERSION DIST_DIR
set -eu
version="$1"
dist="$2"
base="https://github.com/raitoxlol/everett/releases/download/v$version"

sha() {
  archive="everett-$1.tar.gz"
  if ! read -r digest listed extra < "$dist/$archive.sha256" ||
     [ "${listed#\*}" != "$archive" ] || [ -n "$extra" ] || [ "${#digest}" -ne 64 ]; then
    echo "everett: invalid checksum manifest for $archive" >&2
    return 1
  fi
  case "$digest" in
    *[!0-9a-f]*) echo "everett: invalid SHA-256 for $archive" >&2; return 1 ;;
  esac
  printf '%s\n' "$digest"
}

asset() {
  printf '      url "%s/everett-%s.tar.gz"\n' "$base" "$1"
  printf '      sha256 "%s"\n' "$2"
}

mac_arm="$(sha aarch64-apple-darwin)"
mac_intel="$(sha x86_64-apple-darwin)"
linux_arm="$(sha aarch64-unknown-linux-musl)"
linux_intel="$(sha x86_64-unknown-linux-musl)"

cat <<RUBY
class Everett < Formula
  desc "Let your agents talk to each other across sessions and machines"
  homepage "https://github.com/raitoxlol/everett"
  version "$version"
  license "MIT"

  on_macos do
    on_arm do
$(asset aarch64-apple-darwin "$mac_arm")
    end
    on_intel do
$(asset x86_64-apple-darwin "$mac_intel")
    end
  end

  on_linux do
    on_arm do
$(asset aarch64-unknown-linux-musl "$linux_arm")
    end
    on_intel do
$(asset x86_64-unknown-linux-musl "$linux_intel")
    end
  end

  def install
    bin.install "everett"
  end

  test do
    assert_equal "everett #{version}", shell_output("#{bin}/everett --version").lines.first.chomp
  end
end
RUBY
