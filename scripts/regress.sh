#!/usr/bin/env bash
# Run the pg_regress suite with pg_profiler preloaded.
#   scripts/regress.sh [17|18|19] [extra `cargo pgrx regress` args, e.g. --add name]
# `cargo pgrx regress` starts the pgrx-managed server, which only preloads the
# library if it is listed in that server's postgresql.conf, so add it first.
# The plan forcing tests need the back end of the version: pg_hint_plan on 17 and 18
# (loaded before pg_profiler, so that its planner hook runs inside ours) and
# pg_plan_advice on 19.
set -euo pipefail
v="${1:-18}"
shift || true
conf="$HOME/.pgrx/data-$v/postgresql.conf"
if [ "$v" -ge 19 ]; then libs="pg_profiler,pg_plan_advice"; else libs="pg_hint_plan,pg_profiler"; fi
sed -i '/^shared_preload_libraries/d' "$conf"
echo "shared_preload_libraries = '$libs'" >> "$conf"
exec cargo pgrx regress "pg$v" "$@"
