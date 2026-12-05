#!/bin/bash
# Demo only: make a hot standby of the `db` service with pg_basebackup and run it.
set -euo pipefail
export PGDATA=/var/lib/postgresql/standby
if [ ! -s "$PGDATA/PG_VERSION" ]; then
  until pg_basebackup -h db -U postgres -D "$PGDATA" -R -X stream -c fast; do
    echo "standby: waiting for the primary"
    rm -rf "$PGDATA"
    sleep 2
  done
  echo "primary_conninfo = 'host=db user=postgres password=${PGPASSWORD} application_name=standby'" >> "$PGDATA/postgresql.auto.conf"
  chmod 700 "$PGDATA"
fi
exec postgres -D "$PGDATA" -c hot_standby=on -c shared_preload_libraries=pg_profiler -c pg_profiler.stats_interval=30
