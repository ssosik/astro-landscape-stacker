#!/usr/bin/env bash
# Fetch the CI test batch (a GitHub release asset, see testdata/README.md), verify its checksum
# and unpack it into testdata/ci/. Used by CI before `cargo test`; locally, run it once.
#
#   scripts/fetch_ci_data.sh
set -euo pipefail
cd "$(dirname "$0")/.."

name=astro-ci-v1.tar.gz
sha256=794f6247004c94942e971b248382c1bd4f93ec9d6ede57b70d45a88b0a0efd9a
url=https://github.com/ssosik/astro-landscape-stacker/releases/download/ci-data-v1/$name
dest=testdata/ci

if [[ -f $dest/.sha256 && $(cat "$dest/.sha256") == "$sha256" ]]; then
  echo "testdata/ci is up to date"
  exit 0
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [[ -f testdata/ci-release/$name ]]; then
  cp "testdata/ci-release/$name" "$tmp/$name"   # a local copy, e.g. before the release exists
else
  curl -fsSL --retry 3 "$url" -o "$tmp/$name"
fi
actual=$( (sha256sum "$tmp/$name" 2>/dev/null || shasum -a 256 "$tmp/$name") | cut -d' ' -f1)
if [[ $actual != "$sha256" ]]; then
  echo "checksum mismatch for $name: $actual" >&2
  exit 1
fi
rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$tmp/$name" -C "$dest"
echo "$sha256" > "$dest/.sha256"
echo "unpacked $name into $dest"
