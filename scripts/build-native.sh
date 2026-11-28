#!/usr/bin/env bash
# Builds typo-blue as its server runs it, natively on macOS on Apple Silicon,
# and packs it into one tarball, the release:
#
#   typo-blue: the server, one binary with its templates, static files and
#     migrations compiled in. `typo-blue migrate` applies the migrations;
#     `typo-blue serve` serves the site and works the queues.
#   REVISION: the commit it was built from
#
# Configuration is read at run time from the environment (.env.sample), so
# nothing about the server is built in. CI's native job runs this on GitHub's
# macOS runner; infra's bin/bluegreen unpacks the tarball into a colour.
#
#   scripts/build-native.sh <tarball>
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <tarball>" >&2
  exit 2
fi
tarball=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
cd "$(dirname "$0")/.."

if [[ "$(uname -s)/$(uname -m)" != "Darwin/arm64" ]]; then
  echo "Builds for macOS on Apple Silicon only, where it runs; this is $(uname -s)/$(uname -m)." >&2
  exit 1
fi

cargo build --release --locked

out=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/typo-blue-native.XXXXXX")
trap 'rm -rf "$out"' EXIT

cp target/release/typo-blue "$out/"
git rev-parse HEAD > "$out/REVISION"

# Written under another name and moved, so nothing reads half a file.
tar -czf "$tarball.part" -C "$out" .
mv "$tarball.part" "$tarball"
echo "Built $(du -h "$tarball" | cut -f1) $tarball"
