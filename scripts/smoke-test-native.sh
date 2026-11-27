#!/usr/bin/env bash
# Runs the release (scripts/build-native.sh) against a fresh PostgreSQL, as
# the server would, to catch what only fails when it runs: a file the
# standalone build did not trace, a native module built for another machine,
# a migration that does not apply. CI runs it on the tarball it just built; a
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
  node -e 'const s = require("net").createServer().listen(0, "127.0.0.1", () => { console.log(s.address().port); s.close(); });'
}

release=$work/release
mkdir "$release"
tar -xzf "$tarball" -C "$release"
for path in server.js migrate.mjs NODE_VERSION NEXT_PUBLIC drizzle/meta/_journal.json; do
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
  (cd "$release" && node migrate.mjs)
done

echo "Starting the server..."
port=$(free_port)
# As the server runs it: production, which starts the email worker in the
# same process, with the NEXT_PUBLIC_* it was built with.
(
  cd "$release"
  set -a
  # shellcheck disable=SC1091
  . ./NEXT_PUBLIC
  set +a
  NODE_ENV=production PORT=$port HOSTNAME=127.0.0.1 exec node server.js
) >"$work/server.log" 2>&1 &
server=$!
base="http://127.0.0.1:$port"
wait_for "the server to answer" 60 curl -fsS -o /dev/null "$base/"

echo "Requesting pages and assets..."
BASE=$base node -e '
const base = process.env.BASE;
const expect = async (path, type, status = 200) => {
  const response = await fetch(base + path, { redirect: "manual" });
  const contentType = response.headers.get("content-type") ?? "";
  if (response.status !== status || !contentType.startsWith(type)) {
    throw new Error(`${path}: ${response.status} ${contentType}`);
  }
  console.log(`  ${path} ${response.status}`);
  return response;
};
(async () => {
  const home = await (await expect("/", "text/html")).text();
  const chunk = home.match(/\/_next\/static\/[^"]+\.js/);
  if (!chunk) throw new Error("/ references no /_next/static script");
  await expect(chunk[0], "application/javascript");
  await expect("/favicon.ico", "image/");
})().catch((error) => {
  console.error(error.message);
  process.exit(1);
});
'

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
if grep -q "Failed to start email worker" "$work/server.log"; then
  echo "The email worker did not start." >&2
  exit 1
fi

echo "Smoke test passed."
