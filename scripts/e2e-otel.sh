#!/usr/bin/env bash
# OTLP export end-to-end against the demo with a collector
#   docker compose -f docker-compose.yml -f docker-compose.demo.yml -f docker-compose.otel.yml up --build -d
# Runs a top-level statement, a statement inside a DO block and a failing one, and checks in the
# collector's output that the spans have the ids, parent links, status and attributes the
# extension recorded. Then stops the collector, checks that statements still run and that the
# exporter counts its failures and recovers when the collector is back.
set -euo pipefail
export MSYS_NO_PATHCONV=1   # Git Bash on Windows would rewrite container paths
dc() { docker compose -f docker-compose.yml -f docker-compose.demo.yml -f docker-compose.otel.yml "$@"; }
sql() { dc exec -T db psql -U postgres -d postgres -v ON_ERROR_STOP=1 -qAt "$@"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
info() { sql -c "SELECT $1 FROM pg_profiler_export_info()"; }
collector_log() { dc logs --no-log-prefix --since "$t0" otel-collector 2>&1; }

for i in $(seq 1 60); do [ "$(info running 2>/dev/null || true)" = "t" ] && break; sleep 2; done
[ "$(info running)" = "t" ] || fail "the exporter is not running: $(sql -c 'SELECT * FROM pg_profiler_export_info()')"
[ "$(info endpoint)" = "http://otel-collector:4318" ] || fail "unexpected endpoint: $(info endpoint)"

# the demo workload sends hundreds of spans a second: pause it, so the collector's output stays small
dc stop workload >/dev/null 2>&1 || true
trap 'dc start workload >/dev/null 2>&1 || true' EXIT
sleep 3

# ---- spans with the right ids, parents, status and attributes
run() { dc exec -T -e PGAPPNAME=otel-e2e db psql -U postgres -d postgres -qAt "$@" >/dev/null 2>&1 || true; }
# only what the collector printed since now
t0=$(date -u -d '-5 seconds' +%Y-%m-%dT%H:%M:%SZ)
run -c "SELECT 1 AS otel_marker_top"
run -c "DO \$\$ BEGIN PERFORM 2 AS otel_marker_inner; END \$\$"
run -c "SELECT 1 / 0 AS otel_marker_error"

ids() { # marker -> trace|span|parent|nesting of the newest statement with that text
  sql -c "SELECT s.trace_id || '|' || s.span_id || '|' || coalesce(s.parent_span_id, '') || '|' || p.nesting
            FROM pg_profiler(5000) p JOIN pg_profiler_spans(5000) s USING (seq)
           WHERE p.application_name = 'otel-e2e' AND p.query LIKE '$1' AND p.query NOT LIKE '%pg_profiler(%'
           ORDER BY p.seq DESC LIMIT 1"
}
top=$(ids 'SELECT 1 AS otel_marker_top%')
inner_select=$(ids 'SELECT 2 AS otel_marker_inner%')
err=$(ids 'SELECT 1 / 0 AS otel_marker_error%')
do_span=$(ids 'DO %otel_marker_inner%')
for v in "$top" "$inner_select" "$err" "$do_span"; do [ -n "$v" ] || fail "a statement was not recorded (track = all?)"; done
IFS='|' read -r top_trace top_span top_parent _ <<<"$top"
IFS='|' read -r do_trace do_span_id do_parent _ <<<"$do_span"
IFS='|' read -r in_trace in_span in_parent in_nesting <<<"$inner_select"
IFS='|' read -r err_trace err_span _ _ <<<"$err"
[ -z "$top_parent" ] && [ -z "$do_parent" ] || fail "top-level statements should have no parent"
[ "$in_trace" = "$do_trace" ] && [ "$in_parent" = "$do_span_id" ] || fail "the statement in the DO block is not its child: $inner_select vs $do_span"
[ "$top_trace" != "$do_trace" ] || fail "two top-level statements share a trace"

for i in $(seq 1 30); do
  collector_log | grep -qE "ID +: ($in_span|$err_span)\$" && collector_log | grep -qE "ID +: $err_span\$" && break
  sleep 1
done
log=$(collector_log)
span() { grep -E -B2 -A9 "^ +ID +: $1\$" <<<"$log"; }
s=$(span "$top_span"); [ -n "$s" ] || fail "the collector got no span for the top-level statement"
grep -qE "Trace ID +: $top_trace" <<<"$s" || fail "wrong trace id: $s"
grep -qE "Parent ID +: *\$" <<<"$s" || fail "a top-level span should have no parent: $s"
grep -qE "Name +: SELECT postgres" <<<"$s" || fail "wrong span name: $s"
s=$(span "$in_span"); [ -n "$s" ] || fail "the collector got no span for the nested statement"
grep -qE "Trace ID +: $in_trace" <<<"$s" && grep -qE "Parent ID +: $in_parent" <<<"$s" || fail "the nested span is not linked to the DO block: $s"
s=$(span "$err_span"); [ -n "$s" ] || fail "the collector got no span for the failing statement"
grep -qE "Status code +: Error" <<<"$s" || fail "the failing span has no error status: $s"
grep -q "db.response.status_code: Str(22012)" <<<"$log" || fail "no SQLSTATE attribute"
grep -q "db.system.name: Str(postgresql)" <<<"$log" || fail "no db.system.name attribute"
grep -q "service.name: Str(demo-postgres)" <<<"$log" || fail "no service.name resource attribute"
grep -q "db.query.text: Str(SELECT 1 AS otel_marker_top)" <<<"$log" || fail "no statement text attribute"
[ "$(info 'exported > 0 AND dropped >= 0')" = "t" ] || fail "the exporter's counters did not move"
[ "$(sql -c "SELECT setting FROM pg_settings WHERE name = 'pg_profiler.otlp_headers'")" = "" ] || fail "the headers setting is visible"

# ---- the collector goes away: backends carry on, failures are counted, then it recovers
dc stop otel-collector >/dev/null 2>&1
e0=$(info errors); x0=$(info exported)
start=$(date +%s)
args=(); for i in $(seq 1 200); do args+=(-c "SELECT $i AS otel_marker_down"); done
run "${args[@]}"
took=$(( $(date +%s) - start ))
[ "$took" -lt 20 ] || fail "statements were slow while the collector was down ($took s)"
for i in $(seq 1 30); do [ "$(info "errors > $e0")" = "t" ] && break; sleep 1; done
[ "$(info "errors > $e0")" = "t" ] || fail "no export error was counted while the collector was down"
[ "$(info 'last_error_message IS NOT NULL')" = "t" ] || fail "no error message was kept"
# a batch is given up after three tries
for i in $(seq 1 30); do [ "$(info 'dropped > 0')" = "t" ] && break; sleep 1; done
[ "$(info 'dropped > 0')" = "t" ] || fail "nothing was counted as dropped while the collector was down"
dc start otel-collector >/dev/null 2>&1
sleep 3
run -c "SELECT 3 AS otel_marker_back"
for i in $(seq 1 40); do [ "$(info "exported > $x0")" = "t" ] && break; sleep 1; done
[ "$(info "exported > $x0")" = "t" ] || fail "the exporter did not recover when the collector came back"
echo "OTLP export end-to-end OK"
