#!/usr/bin/env bash
# M0 exit check: `astro-stack decode` matches rawpy (what the Python stacker uses) on the
# DxO DNGs of each test batch. Needs `uv` (for rawpy) and the test data.
#
#   scripts/check_decode_parity.sh [max_p99]      (default 0.0005 of full scale)
set -euo pipefail
cd "$(dirname "$0")/.."
max_p99=${1:-0.0005}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cargo build -q --release -p cli
status=0
for dng in testdata/batch03b/dxo-dng/A7400472_corrected.dng testdata/batch06a/dxo-dng/A7400513.dng; do
  [[ -f $dng ]] || { echo "skip: $dng not found"; continue; }
  name=$(basename "$dng" .dng)
  scripts/rawpy_decode.py "$dng" "$tmp/$name-rawpy.tif" > /dev/null
  target/release/astro-stack decode "$dng" -o "$tmp/$name-rust.tif" 2> /dev/null
  echo "== $dng"
  target/release/astro-stack compare --linear --max-p99 "$max_p99" "$tmp/$name-rust.tif" "$tmp/$name-rawpy.tif" || status=1
done
exit $status
