#!/usr/bin/env bash
# Replay end-to-end against the running demo stack
#   docker compose -f docker-compose.yml -f docker-compose.demo.yml up --build -d
# 1. A small trace file with two sessions, a transaction, bind parameters and an expected error
#    is replayed into a scratch database; its writes and the summary are checked.
# 2. A saved trace of the demo workload is replayed read-only on the demo database, and the
#    replayed statements show up in the live trace under the replay's application name.
# Uses pg_profiler_replay from the UI image.
set -euo pipefail
export MSYS_NO_PATHCONV=1   # Git Bash on Windows would rewrite container paths
dc() { docker compose -f docker-compose.yml -f docker-compose.demo.yml "$@"; }
sql() { dc exec -T db psql -U postgres -v ON_ERROR_STOP=1 -qAt "$@"; }
replay() { dc exec -T ui pg_profiler_replay "$@"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
db_url() { echo "postgres://postgres:postgres@db:5432/$1"; }

# ---- 1. a hand-made trace into a scratch database
sql -d postgres -c "DROP DATABASE IF EXISTS replay_scratch" -c "CREATE DATABASE replay_scratch"
sql -d replay_scratch -c "CREATE TABLE orders (id int PRIMARY KEY, note text)"
dc exec -T ui sh -c 'cat > /tmp/e2e-replay.ndjson' <<'EOF'
{"type":"trace","format":1,"name":"e2e replay","max_query_len":2048,"max_param_len":1024}
{"type":"statement","seq":1,"pid":1,"start_time":"2026-01-01T00:00:00.000+00:00","query":"BEGIN","nesting":0,"exec_time_ms":0.1}
{"type":"statement","seq":2,"pid":2,"start_time":"2026-01-01T00:00:00.100+00:00","query":"INSERT INTO orders VALUES ($1, $2)","params":"$1 = '2', $2 = 'it''s two'","nesting":0,"exec_time_ms":1}
{"type":"statement","seq":3,"pid":1,"start_time":"2026-01-01T00:00:00.200+00:00","query":"INSERT INTO orders VALUES ($1, $2)","params":"$1 = '1', $2 = NULL","nesting":0,"exec_time_ms":1}
{"type":"statement","seq":4,"pid":1,"start_time":"2026-01-01T00:00:00.300+00:00","query":"SELECT count(*) FROM orders WHERE note <> '$1'","nesting":0,"exec_time_ms":1}
{"type":"statement","seq":5,"pid":1,"start_time":"2026-01-01T00:00:00.400+00:00","query":"COMMIT","nesting":0,"exec_time_ms":0.1}
{"type":"statement","seq":6,"pid":2,"start_time":"2026-01-01T00:00:00.500+00:00","query":"INSERT INTO orders VALUES ($1, 'dup')","params":"$1 = '1'","nesting":0,"exec_time_ms":1,"sqlstate":"23505"}
{"type":"statement","seq":7,"pid":2,"start_time":"2026-01-01T00:00:00.600+00:00","query":"SELECT $1","nesting":0,"exec_time_ms":1}
{"type":"statement","seq":8,"pid":2,"start_time":"2026-01-01T00:00:00.600+00:00","query":"SELECT 1","nesting":1,"exec_time_ms":1}
EOF

out=$(replay --file /tmp/e2e-replay.ndjson)
grep -q '8 statements (7 top level, 1 nested), 2 sessions' <<<"$out" || fail "dry run: wrong count: $out"
grep -q '^6 statements can be replayed' <<<"$out" || fail "dry run: wrong replayable count: $out"
grep -q '1 skipped: the parameters were not captured' <<<"$out" || fail "dry run: no skip reason: $out"
grep -q 'nothing was run' <<<"$out" || fail "a dry run should not run anything: $out"
[ "$(sql -d replay_scratch -c 'SELECT count(*) FROM orders')" = "0" ] || fail "the dry run wrote rows"

out=$(replay --file /tmp/e2e-replay.ndjson --target "$(db_url replay_scratch)" --execute --report /tmp/e2e-report.ndjson)
grep -q 'ran 6 statements: 5 succeeded, 1 failed as in the trace, 0 failed only in the replay' <<<"$out" \
  || fail "the replay did not go as the trace: $out"
[ "$(sql -d replay_scratch -c "SELECT string_agg(id || ':' || coalesce(note, '-'), ',' ORDER BY id) FROM orders")" = "1:-,2:it's two" ] \
  || fail "the replay wrote the wrong rows"
[ "$(dc exec -T ui sh -c 'wc -l < /tmp/e2e-report.ndjson' | tr -d '\r ')" = "7" ] || fail "the report should have a line per top-level statement"

# speed 0 keeps the order within each session only (which session inserts id 1 first may change)
sql -d replay_scratch -c "TRUNCATE orders"
out=$(replay --file /tmp/e2e-replay.ndjson --target "$(db_url replay_scratch)" --execute --speed 0)
grep -q 'ran 6 statements: ' <<<"$out" || fail "the fast replay did not run: $out"
[ "$(sql -d replay_scratch -c 'SELECT count(*) FROM orders')" = "2" ] || fail "the fast replay wrote the wrong rows"
sql -d postgres -c "DROP DATABASE replay_scratch WITH (FORCE)"

# ---- 2. the demo workload, read only
sleep 3
sql -d postgres -c "SELECT pg_profiler_trace_delete(id) FROM pg_profiler_traces WHERE name = 'e2e replay source'" >/dev/null
sql -d postgres -c "SELECT pg_profiler_trace_save('e2e replay source', '{\"top_level_only\": true, \"application\": \"checkout\"}')" >/dev/null
out=$(replay --source "$(db_url postgres)" --trace 'e2e replay source')
grep -q 'statements can be replayed' <<<"$out" || fail "the saved trace could not be read: $out"
grep -q '^0 statements can be replayed' <<<"$out" && fail "nothing of the workload can be replayed (parameters not captured?): $out"
out=$(replay --source "$(db_url postgres)" --trace 'e2e replay source' --target "$(db_url postgres)" \
        --read-only --speed 8 --execute --application-name e2e-replay)
grep -q 'ran [1-9][0-9]* statements: [1-9]' <<<"$out" || fail "the read-only replay ran nothing: $out"
grep -q 'skipped [0-9]*: it writes (--read-only)' <<<"$out" || fail "a read-only replay of pgbench should skip its writes: $out"
n=$(sql -d postgres -c "SELECT count(*) FROM pg_profiler(100000) WHERE application_name = 'e2e-replay'")
[ "$n" -gt 0 ] || fail "the replayed statements are not in the trace"
sql -d postgres -c "SELECT pg_profiler_trace_delete(id) FROM pg_profiler_traces WHERE name = 'e2e replay source'" >/dev/null
echo "replay end-to-end OK"
