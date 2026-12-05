#!/usr/bin/env bash
# Standby end-to-end against the demo with a hot standby
#   docker compose -f docker-compose.yml -f docker-compose.demo.yml -f docker-compose.standby.yml up --build -d
# Checks that the standby keeps its own statistics in memory, refuses to save a trace itself,
# and that its web UI (port 8081) saves and records its trace into the primary.
set -euo pipefail
base="${UI_STANDBY_URL:-http://localhost:8081}"
dc() { MSYS_NO_PATHCONV=1 docker compose -f docker-compose.yml -f docker-compose.demo.yml -f docker-compose.standby.yml "$@"; }
psql_on() { local svc=$1; shift; dc exec -T "$svc" psql -h localhost -U postgres -d postgres -v ON_ERROR_STOP=1 -qAt "$@"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
jar=$(mktemp)
trap 'rm -f "$jar"' EXIT
H='X-Profiler-UI: 1'

[ "$(psql_on standby -c 'SELECT pg_is_in_recovery()')" = "t" ] || fail "the standby is not in recovery"
r=$(psql_on standby -c "SELECT pg_profiler_trace_save('nope')" 2>&1 || true)
grep -q 'a standby cannot save a trace' <<<"$r" || fail "saving on the standby should say why it cannot: $r"
# the standby's statistics are its own: none of the primary's archived intervals
own=$(psql_on standby -c "SELECT count(*) FROM pg_profiler_runtime_stats r \
                           WHERE EXISTS (SELECT 1 FROM pg_profiler_hist_stats h WHERE h.interval_start = r.interval_start AND h.queryid = r.queryid)")
[ "$own" = "0" ] || fail "the standby's statistics include the primary's history ($own rows)"

# some reads on the standby to record
reads() { for i in $(seq 1 "$1"); do psql_on standby -c "SET application_name = 'standby-reads'" -c "SELECT count(*) FROM pgbench_branches WHERE bid = $i" >/dev/null; done; }
reads 5

for i in $(seq 1 60); do [ "$(curl -s -o /dev/null -w '%{http_code}' "$base/healthz" || true)" = "200" ] && break; sleep 2; done
[ "$(curl -s -o /dev/null -w '%{http_code}' -c "$jar" -X POST -H "$H" -H 'Content-Type: application/json' \
     -d '{"user":"admin","password":"admin"}' "$base/api/login")" = "200" ] || fail "login on the standby UI failed"
get() { curl -s -b "$jar" "$base$1"; }
post() { curl -s -b "$jar" -X POST -H "$H" -H 'Content-Type: application/json' -d "$2" -w '\n%{http_code}' "$base$1"; }
st=$(get /api/traces)
grep -q '"in_recovery":true' <<<"$st" && grep -q '"archive_configured":true' <<<"$st" || fail "the standby UI status is wrong: $st"

# save the standby's buffer: it lands on the primary
r=$(post /api/traces/save '{"name":"e2e standby buffer","filter":{"application":"standby-reads"}}')
[ "$(tail -1 <<<"$r")" = "200" ] || fail "the standby's buffer could not be saved: $r"
row=$(psql_on db -c "SELECT source || '|' || state || '|' || (statements > 0) || '|' || (server LIKE '%(standby)') FROM pg_profiler_traces WHERE name = 'e2e standby buffer'")
[ "$row" = "client|done|true|true" ] || fail "the saved standby trace on the primary is wrong: $row"

# record the standby, then stop
r=$(post /api/traces/start '{"name":"e2e standby recording","filter":{"application":"standby-reads"},"duration_s":300}')
[ "$(tail -1 <<<"$r")" = "200" ] || fail "a standby recording could not be started: $r"
rid=$(head -1 <<<"$r" | grep -o '"id":[0-9]*' | head -1 | cut -d: -f2)
sleep 2
reads 7
for i in $(seq 1 20); do
  n=$(psql_on db -c "SELECT statements FROM pg_profiler_traces WHERE id = $rid")
  [ "$n" -ge 7 ] && break
  sleep 1
done
[ "$n" -ge 7 ] || fail "the standby recording collected $n statements, expected at least 7"
grep -q '"stopped":true' <<<"$(post "/api/traces/$rid/stop" '{}')" || fail "the standby recording could not be stopped"
row=$(psql_on db -c "SELECT state || '|' || (note LIKE '%stopped by hand%') FROM pg_profiler_traces WHERE id = $rid")
[ "$row" = "done|true" ] || fail "the stopped standby recording is wrong: $row"
# the standby sees the traces once they are replicated
for i in $(seq 1 20); do
  [ "$(psql_on standby -c "SELECT count(*) FROM pg_profiler_traces WHERE name LIKE 'e2e standby%'")" = "2" ] && break
  sleep 1
done
grep -q 'e2e standby recording' <<<"$(get /api/traces)" || fail "the standby UI does not list the recording"

psql_on db -c "SELECT pg_profiler_trace_delete(id) FROM pg_profiler_traces WHERE name LIKE 'e2e standby%'" >/dev/null
echo "standby end-to-end OK"
