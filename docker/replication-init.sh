#!/bin/bash
# Demo only: let the standby stream from this server (password authentication).
set -e
echo "host replication all all scram-sha-256" >> "$PGDATA/pg_hba.conf"
