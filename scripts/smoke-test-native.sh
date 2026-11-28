#!/usr/bin/env bash
# Runs the release (scripts/build-native.sh) against a fresh PostgreSQL, as
# the server would, to catch what only fails when it runs: a binary linked
# against a library the server lacks, a migration that does not apply, a
# template that does not render. CI runs it on the tarball it just built; a
# deploy takes only a commit whose run passed it. Locally:
#
#   scripts/build-native.sh /tmp/typo-blue.tar.gz
#   scripts/smoke-test-native.sh /tmp/typo-blue.tar.gz
#
# PostgreSQL is a throwaway cluster on a free loopback port, from the server
# binaries in $TYPO_TEST_PG_BIN (by default Homebrew's postgresql@18, which
# the server runs). Everything it starts is stopped, and everything it writes
# removed, on exit.
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <tarball>" >&2
  exit 2
fi
tarball=$1
pg_bin=${TYPO_TEST_PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/typo-blue-smoke.XXXXXX")
server=
pg_started=0
cleanup() {
  local status=$?
  [[ -z "$server" ]] || kill "$server" 2>/dev/null || true
  if [[ $status -ne 0 ]]; then
    for log in "$work"/*.log; do
      [[ -f "$log" ]] || continue
      echo "--- $(basename "$log")" >&2
      tail -n 50 "$log" >&2 || true
    done
  fi
  if [[ "$pg_started" == 1 ]]; then
    "$pg_bin/pg_ctl" -D "$work/pg" -m immediate -w stop >/dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

wait_for() {
  local description=$1 seconds=$2
  shift 2
  for _ in $(seq 1 "$seconds"); do
    if "$@" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  echo "Timed out waiting for $description." >&2
  return 1
}

free_port() {
  python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

release=$work/release
mkdir "$release"
tar -xzf "$tarball" -C "$release"
for path in typo-blue REVISION; do
  [[ -e "$release/$path" ]] || { echo "The release has no $path." >&2; exit 1; }
done

echo "Starting PostgreSQL..."
"$pg_bin/initdb" -D "$work/pg" --auth=trust --username=postgres --no-locale >"$work/initdb.log"
pg_port=$(free_port)
LC_ALL=C "$pg_bin/pg_ctl" -D "$work/pg" -l "$work/postgres.log" \
  -o "-h 127.0.0.1 -p $pg_port -k $work -c fsync=off" -w start >/dev/null
pg_started=1
"$pg_bin/createdb" -h 127.0.0.1 -p "$pg_port" -U postgres typo_blue
export DATABASE_URL="postgresql://postgres@127.0.0.1:$pg_port/typo_blue"

echo "Migrating, twice: the second run must find nothing to do..."
for _ in 1 2; do
  "$release/typo-blue" migrate
done

echo "Starting the server..."
port=$(free_port)
export SITE_URL="http://127.0.0.1:$port"
LISTEN=127.0.0.1:$port "$release/typo-blue" serve >"$work/server.log" 2>&1 &
server=$!
base=$SITE_URL
wait_for "the server to answer" 60 curl -fsS -o /dev/null "$base/"

echo "Requesting pages and assets..."
expect() {
  local path=$1 type=$2 status=${3:-200} got
  got=$(curl -sS -o /dev/null -w '%{http_code} %{content_type}' "$base$path")
  if [[ "$got" != "$status $type"* ]]; then
    echo "$path: $got, not $status $type" >&2
    return 1
  fi
  echo "  $path $status"
}
expect / text/html
expect /auth/signin text/html
expect /about text/html
expect /static/style.css text/css
expect /static/app.js text/javascript
expect /static/editor.js text/javascript
expect /favicon.ico image/
expect /.well-known/nodeinfo application/json
expect /@nobody text/html 404

echo "Checking a clean shutdown..."
kill -TERM "$server"
for _ in $(seq 1 30); do
  kill -0 "$server" 2>/dev/null || break
  sleep 1
done
if kill -0 "$server" 2>/dev/null; then
  echo "The server did not exit within 30s of SIGTERM." >&2
  exit 1
fi
server=
if grep -q " ERROR " "$work/server.log"; then
  echo "The server logged errors." >&2
  exit 1
fi

echo "Smoke test passed."
