#!/usr/bin/env bash
# Builds typo-blue as its server runs it, natively on macOS on Apple Silicon
# with plain node, and packs it into one tarball, the release:
#
#   server.js and the rest of .next/standalone: only the files the server was
#     traced to use, beside the static files and public/ it does not serve
#     from the build
#   migrate.mjs and drizzle/: the migrations, with a runner that needs
#     neither drizzle-kit nor node_modules
#   NODE_VERSION: the node that built it, which the server runs it with
#   NEXT_PUBLIC: the NEXT_PUBLIC_* values compiled into the client bundle,
#     which a deploy checks against the server's .env
#
# On macOS on Apple Silicon, as the server is, because @node-rs/argon2 is a
# native module installed for the machine that builds. CI's native job runs
# it on GitHub's macOS runner; infra's bin/bluegreen unpacks the tarball into
# a colour.
#
#   NEXT_PUBLIC_URL=... NEXT_PUBLIC_DOMAIN=... NEXT_PUBLIC_R2_PUBLIC_URL=... \
#     scripts/build-native.sh <tarball>
#
# Expects the dependencies installed (pnpm install --frozen-lockfile).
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
# Compiled into the client bundle: built without them, it would link nowhere.
for name in NEXT_PUBLIC_URL NEXT_PUBLIC_DOMAIN NEXT_PUBLIC_R2_PUBLIC_URL; do
  if [[ -z "${!name:-}" ]]; then
    echo "$name is not set; the client bundle would be built without it." >&2
    exit 1
  fi
done

pnpm run build

# One file with drizzle-orm and pg inside. pg-native is an optional pg backend
# we do not install. The banner gives pg, which is CommonJS, the `require`
# that an ES module bundle lacks.
pnpm exec esbuild scripts/migrate.ts --bundle --platform=node \
  --format=esm --external:pg-native --outfile=migrate.mjs \
  "--banner:js=import { createRequire } from 'node:module'; const require = createRequire(import.meta.url);"

out=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/typo-blue-native.XXXXXX")
trap 'rm -rf "$out"' EXIT

cp -R .next/standalone/. "$out/"
mkdir -p "$out/.next" "$out/drizzle"
cp -R .next/static "$out/.next/static"
cp -R public "$out/public"
cp -R drizzle/meta "$out/drizzle/meta"
cp drizzle/*.sql "$out/drizzle/"
cp migrate.mjs "$out/"
node --version | sed 's/^v//' > "$out/NODE_VERSION"
for name in NEXT_PUBLIC_URL NEXT_PUBLIC_DOMAIN NEXT_PUBLIC_R2_PUBLIC_URL; do
  printf '%s=%s\n' "$name" "${!name}"
done > "$out/NEXT_PUBLIC"

# Written under another name and moved, so nothing reads half a file.
tar -czf "$tarball.part" -C "$out" .
mv "$tarball.part" "$tarball"
echo "Built $(du -h "$tarball" | cut -f1) $tarball"
