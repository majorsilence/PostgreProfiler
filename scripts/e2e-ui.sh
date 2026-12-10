#!/usr/bin/env bash
# Smoke test of the web UI against the running demo stack
#   docker compose -f docker-compose.yml -f docker-compose.demo.yml up --build -d
# Checks login, the read endpoints, permissions, the admin actions (including plan
# control) and the live stream. Needs only curl.
set -euo pipefail
base="${UI_URL:-http://localhost:8080}"
jar_viewer=$(mktemp); jar_admin=$(mktemp)
trap 'rm -f "$jar_viewer" "$jar_admin"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
H='X-Profiler-UI: 1'

# wait for the UI to answer
for i in $(seq 1 60); do [ "$(code "$base/healthz" || true)" = "200" ] && break; sleep 2; done
[ "$(code "$base/healthz")" = "200" ] || fail "the UI does not answer on $base"

# the app itself and the security headers
curl -s "$base/" | grep -q '<div id="app">' || fail "the single-page app is not served"
curl -sI "$base/" | tr -d '\r' | grep -qi '^content-security-policy:' || fail "no Content-Security-Policy header"
[ "$(code "$base/some/client/route")" = "200" ] || fail "client routes do not fall back to the app"
[ "$(code "$base/api/nonexistent")" = "404" ] || fail "unknown API paths should be a 404, not the app"

# login is required, wrong passwords are refused
[ "$(code "$base/api/me")" = "401" ] || fail "/api/me should need a login"
[ "$(code -X POST -H "$H" -H 'Content-Type: application/json' -d '{"user":"viewer","password":"nope"}' "$base/api/login")" = "401" ] || fail "a wrong password was accepted"
[ "$(code -X POST -H 'Content-Type: application/json' -d '{"user":"viewer","password":"viewer"}' "$base/api/login")" = "403" ] || fail "a POST without X-Profiler-UI was accepted"

login() { # jar user password
  [ "$(code -c "$1" -X POST -H "$H" -H 'Content-Type: application/json' -d "{\"user\":\"$2\",\"password\":\"$3\"}" "$base/api/login")" = "200" ] || fail "login as $2 failed"
  grep -q 'HttpOnly' "$1" || fail "the session cookie is not HttpOnly"
}
login "$jar_viewer" viewer viewer
login "$jar_admin" admin admin
get() { curl -s -b "$1" "$base$2"; }

grep -q '"role":"viewer"' <<<"$(get "$jar_viewer" /api/me)" || fail "viewer role not reported"
grep -q '"role":"admin"' <<<"$(get "$jar_admin" /api/me)" || fail "admin role not reported"

# read endpoints return what the extension knows
grep -q '"api_version":2' <<<"$(get "$jar_viewer" /api/health)" || fail "health does not show the SQL API version"
grep -q '"capacity":' <<<"$(get "$jar_viewer" /api/health)" || fail "health does not show the buffers"
sleep 5   # let the workload produce a few statements
trace=$(get "$jar_viewer" "/api/trace?limit=50")
grep -q '"exec_time_ms"' <<<"$trace" || fail "the trace is empty"
grep -q '"queryid":"-\?[0-9]\{16,\}"' <<<"$trace" || fail "64-bit query ids should be sent as strings"
grep -q '^\[' <<<"$(get "$jar_viewer" /api/running)" || fail "/api/running did not return a list"
grep -q '^\[' <<<"$(get "$jar_viewer" "/api/events?limit=10")" || fail "/api/events did not return a list"
grep -q '"databases"' <<<"$(get "$jar_viewer" /api/names)" || fail "names missing"
grep -q 'pg_profiler.buffer_size' <<<"$(get "$jar_viewer" /api/settings)" || fail "settings missing"

# the live stream delivers batches
stream=$(curl -s -N --max-time 6 -b "$jar_viewer" "$base/api/trace/stream" || true)   # curl ends by timeout
grep -q '^event: batch' <<<"$stream" || fail "no batch arrived on the live stream"

# permissions: a viewer cannot change anything, an admin can
for req in "POST /api/reset" "POST /api/rules" "DELETE /api/rules/1" "POST /api/backends/1/cancel"; do
  m=${req%% *}; p=${req#* }
  [ "$(code -b "$jar_viewer" -X "$m" -H "$H" -H 'Content-Type: application/json' -d '{}' "$base$p")" = "403" ] || fail "viewer was allowed to $req"
done
id=$(curl -s -b "$jar_admin" -X POST -H "$H" -H 'Content-Type: application/json' -d '{"application_name":"e2e-rule","min_duration_ms":1}' "$base/api/rules" | grep -o '"id":[0-9]*' | cut -d: -f2)
[ -n "$id" ] || fail "the admin could not add a capture rule"
grep -q 'e2e-rule' <<<"$(get "$jar_admin" /api/settings)" || fail "the new rule is not listed"
[ "$(code -b "$jar_admin" -X DELETE -H "$H" "$base/api/rules/$id")" = "200" ] || fail "the rule could not be removed"
[ "$(code -b "$jar_admin" -X POST -H "$H" -H 'Content-Type: application/json' -d '{}' "$base/api/reset")" = "200" ] || fail "the admin could not reset the buffers"

# ---- Query Store screens: wait for the archiver to store an interval (30 s intervals in the demo)
for i in $(seq 1 60); do
  grep -q '"has_history":true' <<<"$(get "$jar_viewer" /api/qs/status)" && break
  sleep 3
done
grep -q '"has_history":true' <<<"$(get "$jar_viewer" /api/qs/status)" || fail "no statistics interval was archived within three minutes"
now=$(date -u +%Y-%m-%dT%H:%M:%SZ); then=$(date -u -d '2 hours ago' +%Y-%m-%dT%H:%M:%SZ)
range="from=$then&to=$now"
overall=$(get "$jar_viewer" "/api/qs/overall?$range&bucket=60")
grep -q '"calls":' <<<"$overall" || fail "overall consumption is empty"
top=$(get "$jar_viewer" "/api/qs/top?$range&metric=exec_time&limit=5")
grep -q '"queryid":' <<<"$top" || fail "top consumers is empty"
[ "$(code -b "$jar_viewer" "$base/api/qs/top?$range&metric=bogus")" = "400" ] || fail "an unknown metric was accepted"
[ "$(code -b "$jar_viewer" "$base/api/qs/top?from=now();--&to=$now")" = "400" ] || fail "an invalid timestamp was accepted"
for ep in "variation?$range" "waits?$range" "wait-series?$range&bucket=60" \
          "regressed?recent_from=$then&recent_to=$now&baseline_from=$then&baseline_to=$now"; do
  grep -q '^\[' <<<"$(get "$jar_viewer" "/api/qs/$ep")" || fail "/api/qs/$ep did not return a list"
done
dbid=$(grep -o '"dbid":"[0-9]*"' <<<"$top" | head -1 | grep -o '[0-9]*')
qid=$(grep -o '"queryid":"\?-\?[0-9]*' <<<"$top" | head -1 | grep -o '\-\?[0-9]*$')
[ -n "$dbid" ] && [ -n "$qid" ] || fail "could not read a query id from the top list"
grep -q '"history":\[' <<<"$(get "$jar_viewer" "/api/qs/query?dbid=$dbid&queryid=$qid&$range")" || fail "no query history"
grep -q '"plans":\[' <<<"$(get "$jar_viewer" "/api/qs/query/plans?dbid=$dbid&queryid=$qid")" || fail "no plan list"

# ---- Plan control: forced plans, hints and the correction log
ctl=$(get "$jar_viewer" /api/control)
for k in '"forced":' '"hints":' '"corrections":' '"backend":' '"settings":'; do
  grep -q "$k" <<<"$ctl" || fail "/api/control has no $k"
done
grep -q '"features":' <<<"$(get "$jar_viewer" "/api/qs/query/control?dbid=$dbid&queryid=$qid")" || fail "no plan control for a query"
[ "$(code -b "$jar_viewer" "$base/api/qs/query/control?dbid=x&queryid=1")" = "400" ] || fail "a bad database OID was accepted"
for p in force unforce hint unhint correct; do
  [ "$(code -b "$jar_viewer" -X POST -H "$H" -H 'Content-Type: application/json' -d "{\"dbid\":$dbid,\"queryid\":\"$qid\",\"plan_id\":1,\"hints\":\"enable_seqscan = off\"}" "$base/api/control/$p")" = "403" ] \
    || fail "viewer was allowed to POST /api/control/$p"
done
post() { curl -s -b "$jar_admin" -X POST -H "$H" -H 'Content-Type: application/json' -d "$2" -w '\n%{http_code}' "$base$1"; }
r=$(post /api/control/hint "{\"dbid\":$dbid,\"queryid\":\"$qid\",\"hints\":\"enable_nestloop = off\"}")
grep -q '"hints":"enable_nestloop = off"' <<<"$r" || fail "the admin could not set a hint: $r"
grep -q 'enable_nestloop = off' <<<"$(get "$jar_viewer" /api/control)" || fail "the hint is not listed"
r=$(post /api/control/hint "{\"dbid\":$dbid,\"queryid\":\"$qid\",\"hints\":\"shared_buffers = 1\"}")
[ "$(tail -1 <<<"$r")" = "400" ] && grep -q 'shared_buffers' <<<"$r" || fail "a setting that is not a planner setting was accepted: $r"
grep -q '"removed":true' <<<"$(post /api/control/unhint "{\"dbid\":$dbid,\"queryid\":\"$qid\"}")" || fail "the hint could not be removed"

# forcing: works when the back end is loaded (plan advice on 19, pg_hint_plan on 17 and 18),
# and says what is missing when it is not
if grep -q '"pg19":true' <<<"$ctl"; then lib=plan_advice; else lib=pg_hint_plan; fi
ready=no; grep -q "\"$lib\":true" <<<"$ctl" && ready=yes
forced=""
dbids=($(grep -o '"dbid":"\?[0-9]*' <<<"$top" | grep -o '[0-9]*$'))
qids=($(grep -o '"queryid":"\?-\?[0-9]*' <<<"$top" | grep -o '\-\?[0-9]*$'))
for i in "${!qids[@]}"; do
  plans=$(get "$jar_viewer" "/api/qs/query/plans?dbid=${dbids[$i]}&queryid=${qids[$i]}")
  pid=$(grep -o '"plan_id":"\?-\?[0-9]*' <<<"$plans" | head -1 | grep -o '\-\?[0-9]*$' || true)
  [ -n "$pid" ] || continue
  r=$(post /api/control/force "{\"dbid\":${dbids[$i]},\"queryid\":\"${qids[$i]}\",\"plan_id\":\"$pid\"}")
  if [ "$ready" = no ]; then
    # plans captured before the demo switched plan_format to json are refused for that first
    grep -q 'stored as text' <<<"$r" && continue
    grep -q 'is not loaded' <<<"$r" || fail "forcing without $lib should say that it is not loaded: $r"
    forced=skipped; break
  fi
  if [ "$(tail -1 <<<"$r")" = "200" ]; then
    grep -q '"directions":' <<<"$r" || fail "forcing returned no directions: $r"
    forced="${dbids[$i]}:${qids[$i]}"; break
  fi
done
[ -n "$forced" ] || fail "no plan of the top queries could be forced"
if [ "$forced" != skipped ]; then
  grep -q "\"queryid\":\"\?${forced#*:}\"\?," <<<"$(get "$jar_viewer" /api/control)" || fail "the forced plan is not listed"
  grep -q '"removed":true' <<<"$(post /api/control/unforce "{\"dbid\":${forced%%:*},\"queryid\":\"${forced#*:}\"}")" || fail "the plan could not be un-forced"
fi
r=$(post /api/control/correct '{"dry_run":true}')
[ "$(tail -1 <<<"$r")" = "200" ] && grep -q '"actions":' <<<"$r" || fail "a correction check could not be run: $r"

# ---- Saved traces: save the buffer, read it back, export and import, record, delete
grep -q '"available":true' <<<"$(get "$jar_viewer" /api/traces)" || fail "saved traces are not available"
for req in "POST /api/traces/save" "POST /api/traces/start" "POST /api/traces/import" "POST /api/traces/1/stop" "DELETE /api/traces/1"; do
  m=${req%% *}; p=${req#* }
  [ "$(code -b "$jar_viewer" -X "$m" -H "$H" -H 'Content-Type: application/json' -d '{"name":"x"}' "$base$p")" = "403" ] || fail "viewer was allowed to $req"
done
id_of() { head -1 <<<"$1" | grep -o '"id":[0-9]*' | head -1 | cut -d: -f2; }
r=$(post /api/traces/save '{"name":"e2e buffer","filter":{"top_level_only":true}}')
[ "$(tail -1 <<<"$r")" = "200" ] || fail "the buffer could not be saved: $r"
tid=$(id_of "$r")
r=$(get "$jar_viewer" "/api/traces/$tid/statements?limit=5")
grep -q '"total":[1-9]' <<<"$r" || fail "the saved trace has no statements: $r"
grep -q '"queryid":"-\?[0-9]\{16,\}"' <<<"$r" || fail "64-bit query ids of a saved trace should be strings"
[ "$(code -b "$jar_viewer" "$base/api/traces/$tid/statements?cmd=drop")" = "400" ] || fail "an unknown statement type was accepted"
grep -q '"count":' <<<"$(get "$jar_viewer" "/api/traces/$tid/groups?by=queryid&application=checkout")" || fail "a saved trace could not be grouped"
[ "$(code -b "$jar_viewer" "$base/api/traces/$tid/groups?by=bogus")" = "400" ] || fail "an unknown grouping was accepted"
[ "$(post /api/traces/save '{"name":"e2e buffer"}' | tail -1)" = "400" ] || fail "a second trace with the same name was accepted"
file=$(mktemp)
curl -s -b "$jar_viewer" "$base/api/traces/$tid/export" -o "$file"
head -1 "$file" | grep -q '"type": *"trace"' || fail "the export does not start with the trace"
grep -q '"type": *"statement"' "$file" || fail "the export has no statements"
r=$(curl -s -b "$jar_admin" -X POST -H "$H" -H 'Content-Type: application/x-ndjson' --data-binary @"$file" \
     -w '\n%{http_code}' "$base/api/traces/import?name=e2e%20copy")
rm -f "$file"
[ "$(tail -1 <<<"$r")" = "200" ] || fail "the export could not be imported: $r"
cid=$(id_of "$r")
n_orig=$(get "$jar_viewer" "/api/traces/$tid" | grep -o '"statements":[0-9]*')
n_copy=$(get "$jar_viewer" "/api/traces/$cid" | grep -o '"statements":[0-9]*')
[ "$n_orig" = "$n_copy" ] || fail "the imported copy differs: $n_orig vs $n_copy"
r=$(curl -s -b "$jar_admin" -X POST -H "$H" --data-binary 'not a trace' -w '\n%{http_code}' "$base/api/traces/import?name=e2e%20bad")
[ "$(tail -1 <<<"$r")" = "400" ] || fail "a file that is not a trace was accepted: $r"
grep -q 'e2e bad' <<<"$(get "$jar_viewer" /api/traces)" && fail "a refused import left a trace behind"
r=$(post /api/traces/start '{"name":"e2e recording","max_statements":100000,"duration_s":600}')
[ "$(tail -1 <<<"$r")" = "200" ] || fail "a recording could not be started: $r"
rid=$(id_of "$r")
for i in $(seq 1 20); do
  grep -q '"statements":[1-9]' <<<"$(get "$jar_viewer" "/api/traces/$rid")" && break
  sleep 1
done
grep -q '"statements":[1-9]' <<<"$(get "$jar_viewer" "/api/traces/$rid")" || fail "the archiver did not collect the recording"
grep -q '"stopped":true' <<<"$(post /api/traces/$rid/stop '{}')" || fail "the recording could not be stopped"
grep -q '"state":"done"' <<<"$(get "$jar_viewer" "/api/traces/$rid")" || fail "a stopped recording is not done"
for t in "$tid" "$cid" "$rid"; do
  [ "$(code -b "$jar_admin" -X DELETE -H "$H" "$base/api/traces/$t")" = "200" ] || fail "trace $t could not be deleted"
done
[ "$(code -b "$jar_viewer" "$base/api/traces/$tid")" = "404" ] || fail "a deleted trace is still there"

# logging out ends the session
[ "$(code -b "$jar_viewer" -X POST -H "$H" "$base/api/logout")" = "200" ] || fail "logout failed"
echo "UI end-to-end OK"
