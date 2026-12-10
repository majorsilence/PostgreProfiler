# PostgreProfiler
[![CI](https://github.com/majorsilence/PostgreProfiler/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/majorsilence/PostgreProfiler/actions/workflows/ci.yml)

`pg_profiler` is a Postgres extension, written in Rust with
[pgrx](https://github.com/pgcentralfoundation/pgrx), that records **one row per
statement execution**: duration, planning time, rows, buffer and WAL usage, CPU
time, errors and the query text. Rows are kept in a shared-memory ring buffer
and read back with plain SQL.

`pg_stat_statements` only aggregates per query. `pg_profiler` shows the
individual executions, which is what you need to investigate one slow run or one
error.

Supports PostgreSQL 17, 18 and 19.

## Installation

The extension needs shared memory and hooks, so it must be preloaded:

```
# postgresql.conf (restart required)
shared_preload_libraries = 'pg_profiler'
```

then, in each database you want to query it from:

```sql
CREATE EXTENSION pg_profiler;
```

The functions raise `pg_profiler must be loaded via shared_preload_libraries`
if the library was not preloaded.

Try it without installing anything locally:

```sh
docker compose up --build -d db
psql postgres://postgres:postgres@localhost:5432/postgres -c 'CREATE EXTENSION pg_profiler'
```

## Web UI

A web application in [`ui/`](ui) shows the live trace, what is running now (with
the blocking tree), the events, and the settings and health of the extension. It
is a small Rust server (`axum`) that reads the extension's SQL API and serves a
Vue + TypeScript single-page app embedded in the one binary.

```sh
# database + UI + a workload that produces traffic, locks, errors and a deadlock now and then
docker compose -f docker-compose.yml -f docker-compose.demo.yml up --build
# open http://localhost:8080 : admin / admin (may change settings), viewer / viewer (read only)
```

- **Live Trace:** executions stream in as they finish (Server-Sent Events). Pause and
  resume, find in statements and parameters, filter by application, user, database,
  type, minimum duration, errors and top level, choose columns, group by statement,
  application, user or session, open an execution to see the full statement, its
  buffers and its stored plan, and export the filtered rows as CSV or as a trace file.
  Admins can **save the buffer** as a trace or start a **recording** that the server
  keeps collecting (see [Saved traces and replay](#saved-traces-and-replay)).
- **Saved Traces:** the traces kept in tables. Open one to filter and group it (in the
  database, so large traces work), read its events, export it as a file or as CSV, and
  stop or delete it. A trace file can be opened in the browser without saving it, or
  (admins) imported as a new trace.
- **Running Now:** the statements running right now with their wait events and a
  tree of who blocks whom. A session that is idle in a transaction and holds locks
  others wait for appears as its own root. Admins can cancel a statement or
  terminate a session.
- **Events:** deadlocks (with the whole cycle), lock waits, cancels, terminated
  sessions and failed logins; logins and logouts are hidden until you ask for them.
- **Settings & health:** version, buffer fill and overwrites, statistics state, all
  `pg_profiler.*` settings, and (admin) capture rules and clearing the buffers.

**Query Store screens** (they read the statistics history, so point the UI at the
archive database, or the screens show only what is still in memory):

- **Overview:** the overall consumption over time (executions, execution time,
  errors, rows, reads, WAL, CPU, ...) and the top resource consumers with a metric
  picker (total or average time, executions, rows, reads, temp, WAL, CPU, I/O,
  planning). Click a statement to open it.
- **Regressed:** queries that got slower than in the period before, with the
  statistical test and a "plan changed" flag.
- **Variation:** queries with unpredictable run times, with percentiles.
- **Waits:** what statements wait for, over time and per statement.
- **A query:** its text, a trend with one line per plan, the stored plans (shown as a
  tree with estimate-versus-actual bars and flags for misestimates, spills and large
  sequential scans, or as text), a **comparison of two plans**, and the runs that
  were stored with actual rows. Every screen shares one time range. Its **plan control**
  card shows whether a plan is forced (and whether the planner follows it), the
  query's hint and what the automatic correction did with it; an admin can **force**
  one of the stored plans, un-force it, and set or remove the hint there.
- **Plan Control:** every forced plan with its status, every hint, the attempts of the
  automatic plan correction (before, regressed and after averages and the reason
  for keeping or reverting), the correction settings, and whether the back end for
  forcing is loaded. An admin can un-force a plan, remove a hint, check for
  regressions without changing anything, or run a correction round now.

The plan viewer is built into the app; it reads EXPLAIN text and JSON. A plan can
be copied to paste into an external viewer such as explain.dalibo.com, but the UI
never sends plans anywhere.

**Configuration** is by environment variables: `PROFILER_DB_URL` (required, a member
of `profiler_reader`; also `pg_read_all_stats` for the state, wait events and
blockers of other users' sessions), `PROFILER_ADMIN_DB_URL` (optional, a member of
`profiler_admin` and `pg_signal_backend`; without it the admin actions are off),
`UI_LISTEN` (default `0.0.0.0:8080`), users in `UI_USERS` / `UI_USERS_FILE` as lines
`name:admin|viewer:argon2-hash` (make hashes with `pg_profiler_ui hash-password`;
`UI_ADMIN_PASSWORD` and `UI_VIEWER_PASSWORD` are for demos), `UI_SESSION_HOURS` and
`UI_COOKIE_SECURE=1` behind TLS.

Forcing a plan and setting a hint happen in the query's own database (a hint and a
forced plan belong to the database they are set in), so the UI connects there with
the admin connection string and that database's name: the admin role must be allowed
to connect to it, and pg_profiler must be installed in it. The plan to force is
taken from the archive or the plan buffer and must be stored as JSON
(`pg_profiler.plan_format = 'json'`); forcing needs plan advice on 19 or
`pg_hint_plan` on 17 and 18 (see [Plan forcing](#plan-forcing)). In the demo,
`PG_MAJOR=19 PG_PRELOAD=pg_profiler,pg_plan_advice` switches forcing on.

**Security:** the UI has its own login (Argon2 password hashes, random session
tokens in an `HttpOnly`, `SameSite=Strict` cookie, kept in memory), refuses
state-changing requests that lack its own header, sets a strict
Content-Security-Policy, and never logs query text (database errors are logged
without being sent to the browser). It speaks plain HTTP and plain PostgreSQL
connections: put it behind a TLS proxy and keep it on a private network.
Statements run by the UI itself (`application_name = pg_profiler_ui`) are not shown.
Query text and parameters are as sensitive in the UI as in the database; anyone who
can sign in sees everything `profiler_reader` sees.

**Replay:** the UI image also holds `pg_profiler_replay`, which runs a saved trace or
a trace file again on another server (see [Saved traces and replay](#saved-traces-and-replay)).

**Standbys:** the UI can watch a hot standby (point `PROFILER_DB_URL` at it; the demo
does this with `docker-compose.standby.yml`, which adds a standby and a second UI on port 8081). The
standby's statistics are kept in memory only; the history, the plan control lists
and the saved traces you see are the primary's (replicated). A standby is read-only,
so to save or record its trace set `PROFILER_ARCHIVE_DB_URL` to the primary's archive
database (a member of `profiler_admin`): the UI then reads the standby's buffers and
writes the trace there. Such a recording runs in the UI process.

**Building and testing** happen in Docker: `docker build ui/` runs the web app's
unit tests (vitest) and the server's tests, and `scripts/e2e-ui.sh` checks login,
permissions, the endpoints, the live stream and the admin actions against the demo
stack, and its `ui` job also waits for the first archived interval and reads the
Query Store endpoints back, sets and removes a hint, forces and un-forces a plan
(or, without the back end, checks that the UI says what is missing), runs a
correction check, and saves, reads, groups, exports, imports, records and deletes
traces. `scripts/e2e-replay.sh` replays a small trace into a scratch database and the
demo workload read-only (also in CI). `scripts/e2e-standby.sh` runs against the demo
with `docker-compose.standby.yml` (a streaming standby and a second UI on port 8081;
the primary must be created with that file, which allows replication) and checks the
standby's statistics and that its UI saves and records into the primary.

## Upgrading

After installing a new version of the library, run `ALTER EXTENSION pg_profiler UPDATE;`
in each database that has the extension (and restart the server if the release
notes say a setting changed). Upgrade scripts live in [`sql/`](sql) and are part of
the package; `scripts/test-upgrade.sh` checks that an upgraded database matches a
fresh install. **0.2.0** adds the statistics, history and reports (it needs the new
library; the 0.1.0 SQL objects are unchanged). **0.3.0** adds query hints (also
only additions, and it needs the new library). **0.4.0** adds plan forcing (the same). **0.5.0** adds automatic plan correction (the same, and a
new history table; it changes `pg_profiler_purge`). **0.6.0** adds saved traces (three
tables and the `pg_profiler_trace_*` functions; it needs the new library, whose archiver
collects recordings) and changes `pg_profiler_runtime_stats` so that a standby shows only
its own statistics. **0.7.0** adds OpenTelemetry export (`pg_profiler_spans()`,
`pg_profiler_export_info()`; additions only, and it needs the new library). To cut a release: bump `version` in
`Cargo.toml`, add `sql/pg_profiler--<old>--<new>.sql`, keep the old install script
under `tests/upgrade/`, and extend the upgrade test.

## Usage

```sql
-- the 100 most recent executions, newest first
SELECT start_time, application_name, exec_time_ms, rows, query FROM pg_profiler_recent;

-- the 100 slowest executions still in the buffer
SELECT exec_time_ms, plan_time_ms, shared_blks_read, query FROM pg_profiler_slowest;

-- failed statements, with their SQLSTATE
SELECT start_time, sqlstate, query FROM pg_profiler_errors;

-- what is running right now, with waits and blockers
SELECT pid, usename, state, wait_event, elapsed, blocked_by, query FROM pg_profiler_activity;

-- deadlocks, lock waits, cancels, logins, ... (newest first)
SELECT ts, kind, pid, duration_ms, detail FROM pg_profiler_events();

-- everything, newest first (the argument limits the row count, default 1000)
SELECT * FROM pg_profiler(5000) WHERE queryid = 1234567890;

-- incremental read for live viewers: rows after a sequence number, oldest first
SELECT * FROM pg_profiler_since(12345, 500);

-- how full are the buffers?
SELECT * FROM pg_profiler_info();
```

### Statement columns (`pg_profiler()`, `pg_profiler_since()`)

| Column | Meaning |
|---|---|
| `seq` | Monotonic sequence number |
| `start_time`, `xact_start` | When the statement and its transaction started |
| `userid`, `dbid`, `pid` | Role, database and backend that ran it |
| `application_name`, `client_addr` | Session context (`client_addr` is `[local]` for unix sockets) |
| `xid` | Transaction id, null if none had been assigned yet |
| `queryid` | Core query id (same as `pg_stat_statements`) |
| `plan_id` | Fingerprint of the plan shape (see [Plans](#plans)); 0 for utility statements |
| `cmd_type` | `select`, `insert`, `update`, `delete`, `merge` or `utility` |
| `nesting` | 0 for top-level statements, greater for statements run inside functions |
| `exec_time_ms`, `plan_time_ms` | Execution and planning time. Plan time is 0 for cached plans (prepared statements) |
| `cpu_user_ms`, `cpu_sys_ms` | CPU time of the backend process during the statement |
| `rows` | Rows returned or affected |
| `shared_blks_*`, `temp_blks_*` | Buffer usage |
| `blk_read_time_ms`, `blk_write_time_ms` | I/O time (needs `track_io_timing = on`) |
| `wal_records`, `wal_fpi`, `wal_bytes` | WAL usage |
| `sqlstate` | SQLSTATE if the statement failed, otherwise null |
| `query` | Statement text (only that statement of a multi-statement string) |
| `params` | Bind parameters, e.g. `$1 = '42'` (null unless parameter capture is on) |

The views add `toplevel` (`nesting = 0`) and `is_error` (`sqlstate IS NOT NULL`) columns.

### Plans

Every recorded statement carries a `plan_id`: a fingerprint of the *shape* of its
plan (node types, tables, indexes, join types, aggregate strategies, tree
structure). Costs, row estimates, constants and parameters are left out, so a
query keeps one `plan_id` until the planner picks something else, for example
after an index is dropped or statistics change. The value is only meaningful on
the server version that produced it.

```sql
-- queries that ran with more than one plan shape (candidates for a regression)
SELECT queryid, plans, calls, fastest_avg_ms, slowest_avg_ms, slowdown, query
  FROM pg_profiler_plan_changes ORDER BY slowdown DESC;

-- one row per (query, plan) with its timings
SELECT queryid, plan_id, calls, avg_exec_ms, max_exec_ms, last_seen FROM pg_profiler_plan_stats;

-- stored plans: EXPLAIN text (or JSON), newest first
SELECT ts, reason, exec_time_ms, max_misestimate, plan FROM pg_profiler_plans(20);
SELECT * FROM pg_profiler_plans_since(41, 100);     -- incremental, oldest first
```

A plan is stored in the plan ring when

- its shape is seen for the first time for that database and query
  (`reason = new`; estimates only, no actual rows), or
- the statement was one of the `pg_profiler.plan_sample_rate` sample, which runs
  with per-node row counting, **and** the run was slower than
  `pg_profiler.plan_outlier_ms` (`slow`), wrote temporary files (`spill`), or had
  a row estimate off by more than `pg_profiler.plan_misestimate_ratio`
  (`misestimate`). Such a plan has actual row counts (`has_actuals`) and
  `max_misestimate` is the largest factor found. Estimates of nodes below a
  `LIMIT` and of parallel-aware nodes are ignored, and tiny row counts (under 100)
  too.

Each plan is stored once per combination of reasons, until `pg_profiler_reset()`
or until it is pushed out of the small table of plans already seen, so a
recurring outlier does not flood the ring. With `plan_sample_rate = 0` (the
default) nothing runs with row counting. `pg_profiler.plan_format` chooses text
or JSON (`EXPLAIN (FORMAT JSON)` layout, suitable for plan viewers). Plan text
follows the same visibility rule as query text, and can contain constants from
the query.

### Statistics and history (Query Store)

Besides the individual executions, every tracked statement is added to
**per-interval statistics** (default: 5 minutes) per database, role, query and
plan: calls, errors, total/min/max execution time, the sum of squares (for the
standard deviation), planning time, rows, buffer, WAL, CPU and I/O counters, a
latency histogram (percentiles) and wait samples. They are kept in memory for the
last four intervals and copied by a background worker into tables of the
**archive database**, so they survive restarts and give you history.

```sql
-- statistics per interval: the archive plus intervals not yet archived
SELECT * FROM pg_profiler_runtime_stats WHERE queryid = 1234567890;

-- the report functions (all take a time range; see the argument defaults)
SELECT queryid, calls, total_exec_ms, avg_exec_ms, p95_exec_ms, query
  FROM pg_profiler_top_consumers('exec_time', now() - interval '1 day', now(), 10);
SELECT * FROM pg_profiler_overall_consumption(now() - interval '1 day', now(), interval '1 hour');
SELECT * FROM pg_profiler_high_variation();                  -- highest coefficient of variation
SELECT * FROM pg_profiler_query_history(1234567890);         -- one query, per interval and plan
SELECT * FROM pg_profiler_wait_stats();                      -- samples per wait category
-- queries that got slower than before, with a statistical test and plan-change flag
SELECT queryid, baseline_avg_ms, recent_avg_ms, ratio, z_score, plan_changed, query
  FROM pg_profiler_regressed_queries();                      -- last hour against the 24 hours before
```

`pg_profiler_top_consumers` takes a metric: `exec_time`, `avg_time`, `calls`,
`rows`, `reads`, `temp`, `wal`, `cpu`, `io_time` or `plan_time`.
`pg_profiler_regressed_queries` lists a query when its mean run time grew by at
least `min_ratio` (default 1.5) and Welch's t statistic, computed from the sums
and sums of squares, is at least `min_z` (default 3) with at least `min_calls`
calls in both windows.

**Setup.** The archiver stores everything in one database,
`pg_profiler.archive_database` (default `postgres`), which needs
`CREATE EXTENSION pg_profiler`; until it has the extension the worker only logs
a reminder. The tables are `pg_profiler_hist_stats` (partitioned by day, created
on demand), `pg_profiler_hist_queries`, `pg_profiler_hist_plans` (one row per plan
shape, at most `max_plans_per_query` per query) and `pg_profiler_hist_plan_samples`
(outlier plans with actual rows). Read access, including the views and report
functions, is granted to `profiler_reader`; the query text and plans are as
sensitive as in the trace. Retention runs hourly: daily partitions older than
`retention_days` are dropped, then the oldest day while the history exceeds
`max_archive_size_mb`, and stale queries, plans and samples are deleted
(`pg_profiler_purge()` does the same on demand). Other databases see the statistics
still in memory through the same views, which is enough for a quick look.

Things to know:

- The statistics count every tracked statement, whatever `min_duration_ms` and the
  capture rules say, so totals are complete. `sample_rate` still applies, and with
  `stats_capture = auto` a query only gets an entry once a run took at least
  `stats_auto_min_ms` (or failed).
- Errors are counted in `errors`, not in `calls`, and add nothing to the timings.
- The interval in progress is saved when the server shuts down cleanly, but not
  after a crash or on a standby, which keeps its statistics in memory only.
- If the archiver cannot keep up (or `archive = off`), an interval that falls out
  of memory unarchived is counted in `lost_intervals` (`pg_profiler_stats_info()`).
  When an interval has more distinct entries than `stats_entries`, the rest are
  counted in `dropped_entries`.
- **Wait sampling:** a worker looks every `wait_sample_ms` (default 10) at what each
  running statement is waiting for and counts it by category (`pg_profiler_wait_categories()`:
  cpu, lwlock, lock, io, ...). It is statistical, so statements shorter than the
  period show nothing, samples are attributed to the top-level statement, and it
  needs `track_running`.
- Percentiles come from a histogram with two buckets per octave, so they are
  accurate to about 20 %.
- Plan fingerprints (`plan_id`) are not comparable across server versions.

### Events (`pg_profiler_events()`, `pg_profiler_events_since()`)

| `kind` | Recorded when | Notes |
|---|---|---|
| `login`, `logout` | A backend runs its first statement / exits | `logout` carries the session length in `duration_ms` |
| `auth_failure` | A connection is rejected (SQLSTATE class 28) | |
| `deadlock` | A deadlock is detected | `detail` holds the whole cycle with the statements involved |
| `lock_wait`, `lock_acquired` | A lock wait passes `deadlock_timeout` and when it ends | needs `log_lock_waits = on`; `duration_ms` is the wait so far / in total |
| `lock_timeout` | `lock_timeout` or `NOWAIT` fails | |
| `cancel` | A statement is cancelled (`statement_timeout`, user cancel) | |
| `terminated` | A backend is terminated by an administrator | |

Events come from the server log stream, so lock-wait messages are matched on
their English text.

### Capture rules

By default every statement that passes the settings below is recorded. Rules let
you keep only what you care about; a statement is kept if it matches **any**
rule, and a rule matches when **all** of its conditions hold:

```sql
-- keep statements of apps starting with 'billing' slower than 50 ms, and any error
SELECT pg_profiler_rule_add(application_name => 'billing', min_duration_ms => 50);
SELECT pg_profiler_rule_add(errors_only => true);
SELECT * FROM pg_profiler_rules();
SELECT pg_profiler_rule_remove(1);
```

Conditions: `database`, `role`, `application_name` (prefix), `min_duration_ms`,
`query_contains` (substring) and `errors_only`. Errors ignore `min_duration_ms`.
At most 16 rules. Rules decide what enters the ring, so they reduce noise and
buffer churn but not instrumentation overhead.

### Query hints

A hint makes the planner use a few settings for **one query id**, whatever the
application sends. It is the closest thing PostgreSQL has to SQL Server's Query Store
hints, and the part of plan forcing that needs no other extension (phase E1; see
[docs/PLAN-FORCING-SPIKE.md](docs/PLAN-FORCING-SPIKE.md) for how forcing builds on it).

```sql
-- find the query id in pg_profiler() or in the Query Store screens, then:
SELECT pg_profiler_hint_set(-4821394710227325418, 'enable_hashagg = off, enable_material = off');
SELECT * FROM pg_profiler_hints();            -- what is set, and how often it was applied
SELECT pg_profiler_hint_remove(-4821394710227325418);
```

- Accepted: the planner's `enable_*` switches and the planning cost settings
  (`seq_page_cost`, `random_page_cost`, `cpu_*_cost`, `parallel_*_cost`,
  `effective_cache_size`, `work_mem`, `hash_mem_multiplier`, `join_collapse_limit`,
  `from_collapse_limit`, `geqo`, `geqo_threshold`, `jit`,
  `max_parallel_workers_per_gather`, `constraint_exclusion`, `cursor_tuple_fraction`).
  PostgreSQL checks each value when the hint is set. Up to 8 settings per hint and 256
  hints.
- The settings apply while that query is being **planned** and the old values come
  back afterwards, so nothing leaks into the session. They override the session's
  own `SET`. `EXPLAIN` shows the hinted plan.
- Setting or removing a hint invalidates cached plans of the database when the
  transaction commits, so prepared statements and PL/pgSQL pick it up at their next
  run. `pg_profiler.apply_hints = off` (superuser) turns every hint off.
- Hints take effect at once and are **not transactional**: a hint set in a transaction that
  rolls back stays in force until it is removed.
- Hints belong to the database they were set in, live in shared memory, and are saved to
  `pg_profiler_hints.tsv` in the data directory after each change, so they survive a
  restart. They are not replicated to standbys. A query id changes when the query text's
  structure changes or the server major version changes; the hint then stops matching.
- Setting hints needs `profiler_admin`. The planner does not check the hint's effect:
  compare `plan_id` in the Query Store screens before and after.
- They help most where plan advice cannot reach: sorted versus hashed aggregation,
  Material, Memoize and (PostgreSQL 19) eager aggregation.

### Plan forcing

Forcing keeps a query on a plan that pg_profiler stored earlier, for example after a
statistics change made the planner choose a slower one (phase E2). It works on **query
ids**, like hints, so every set of constants the query is run with gets the plan.

```sql
-- the stored plans of a query are in pg_profiler_plans() and in the Query Store screens
SELECT pg_profiler_force(-4821394710227325418, 7133949302048821);   -- query id, plan_id
SELECT * FROM pg_profiler_forced();       -- status, what was given to the planner, what was seen
SELECT pg_profiler_unforce(-4821394710227325418);
-- a plan you kept yourself (for example in the GUI's history), as EXPLAIN (FORMAT JSON) output:
SELECT pg_profiler_force_plan(-4821394710227325418, 7133949302048821, '[{"Plan": ...}]');
```

- **What it needs.** The server's own mechanism, loaded at start:
  - PostgreSQL 19: plan advice, `shared_preload_libraries = 'pg_profiler,pg_plan_advice'`.
  - PostgreSQL 17 and 18: the `pg_hint_plan` extension (the PGDG packages
    `postgresql-17-pg-hint-plan` / `postgresql-18-pg-hint-plan`), listed **before**
    pg_profiler (`shared_preload_libraries = 'pg_hint_plan,pg_profiler'`) and created in
    each database that uses it (`CREATE EXTENSION pg_hint_plan`). pg_profiler writes the
    hints to its hint table, `hint_plan.hints`, so the person who forces needs `INSERT` on
    it; `pg_hint_plan.enable_hint_table` is switched on by pg_profiler only while that
    one query is analysed, so other queries do not pay for the table lookup.
  - Without it the functions say what is missing. (pg_hint_plan 1.9 does not reproduce
    plans well on PostgreSQL 19, so 19 uses the native advice; see the spike notes.)
- **What is stored.** The plan must be stored as JSON: set `pg_profiler.plan_format = 'json'`
  (the default is text), then run the query so that the plan is captured, or pass a JSON
  plan to `pg_profiler_force_plan()`. pg_profiler turns the plan into scan methods and
  indexes, join methods, join order and semi-join strategy, plus planner switches for what
  those cannot say (Material, Memoize, hashed versus sorted aggregation, eager aggregation).
  The directions are written when the plan is forced and are not kept across an upgrade of the
  server; force again after one.
- **Is it working?** Neither mechanism reports when it could not follow its directions, so
  pg_profiler compares the `plan_id` of every tracked execution with the forced one.
  `pg_profiler_forced()` shows `status`: `pending` (not run yet), `ok`, `mismatch` (the last run
  had another plan) or `failed`, with the plan that was seen and a reason. After
  `pg_profiler.force_max_misses` (default 3) runs in a row with another plan the forced plan is
  given up: it stays listed as `failed` and is no longer applied. Force again to retry.
  Executions that are not tracked (`pg_profiler.track = 'top'` hides nested statements) are not
  checked.
- Changing a forced plan invalidates cached plans of the database when the transaction commits,
  like hints. A hint on the same query id is applied too; the forced plan's switches win where
  they overlap. `pg_profiler.apply_hints = off` turns forced plans off as well.
- Forced plans are stored like hints: shared memory plus `pg_profiler_forces.tsv` in the data
  directory (not replicated, not transactional, at most 64, at most 2 KB of directions each, the
  counters start again after a restart). On PostgreSQL 17 and 18 the hint rows in `hint_plan.hints`
  belong to the database and are replicated; the forced-plan record is what applies them.
  Forcing and unforcing need `profiler_admin`; `pg_profiler_forced()` shows the directions only to
  `profiler_reader`.
- **Limits.** A plan is forced for every set of constants of the query (as in SQL Server's Query
  Store), which is wrong for queries whose best plan depends on the constants. Parallel plans
  (`Gather`) are not named, and neither mechanism can say everything (the spike reproduced 16 of
  16 plans on 19 and 15 of 16 and 14 of 15 on 17 and 18).

### Automatic plan correction

Some regressions are a changed plan: new statistics, a dropped index, a different parameter
sniffed. When pg_profiler sees one in the history it can force the plan the query ran best with
before, watch whether that helps, and take the forced plan away again if it does not (phase E3).
It is **off by default**.

```sql
ALTER SYSTEM SET pg_profiler.auto_correction = 'report';   -- only record what it would do
SELECT pg_reload_conf();
SELECT * FROM pg_profiler_corrections ORDER BY created DESC;
ALTER SYSTEM SET pg_profiler.auto_correction = 'on';
-- or run one round by hand, in the archive database (dry_run => true only proposes):
SELECT * FROM pg_profiler_auto_correct();
```

- **When it acts.** Once a minute the archiver looks at the history (the intervals stored in the
  archive database and the ones still in memory). A query is corrected when, in the last
  `correction_window` (30 minutes), it ran at least `correction_min_ratio` (2) times slower than its
  best earlier plan did in the `correction_baseline` before that (24 hours), with Welch's t of at least
  3 (the recent runs with other plans against the earlier plan), at least `correction_min_calls` (20)
  runs on each side, the earlier plan making at most a tenth of the recent runs, and that plan stored as JSON (`pg_profiler.plan_format = 'json'`, see plan forcing).
  The earlier plan is the one with the lowest mean in the baseline among those run often enough;
  `pg_profiler_correction_candidates()` lists what qualifies right now.
- **What it does.** It forces that plan with the same machinery as `pg_profiler_force_plan()`, in a
  short-lived worker connected to the database of the query (so the archive database can be another
  one). Plan advice or `pg_hint_plan` has to be set up as described under plan forcing. Queries that
  are forced already, by hand or by an earlier attempt, are left alone, and no plan is forced
  automatically while `correction_max_forced` (20) plans are forced in the instance.
- **How it checks.** It counts only runs in intervals that started after the plan was forced. Once the
  forced plan has `correction_verify_calls` (20) runs, the mean run time is compared with the mean of
  the regressed runs: the plan is **kept** if it is at least `correction_min_gain` (1.2) times faster
  with Welch's t of at least 2, and **reverted** (un-forced) if not. It is also reverted when the
  planner stops producing it (the `failed` status of plan forcing: the directions did not work) and
  when it has not been run often enough within `correction_verify_timeout` (an hour), because a plan
  that cannot be shown to help does not stay. A forced plan that somebody else removed in the meantime
  is just closed as `cancelled`. Intervals are `stats_interval` long (300 s by default), so a decision
  comes after at least one interval.
- **Not again at once.** A query whose correction was reverted or failed, or that was only proposed, is
  not tried again for `correction_cooldown` (6 hours).
- **The log.** `pg_profiler_corrections` (table `pg_profiler_hist_corrections`, kept for
  `retention_days`) has one row per attempt: the state (`proposed`, `forced`, `kept`, `reverted`,
  `failed`, `cancelled`), the mean run time before the regression, during it and after the correction,
  the plans involved and the reason, in words. The archiver also writes each step to the server log.
- **Limits.** A kept plan stays forced until somebody removes it with `pg_profiler_unforce()`; it is
  not watched for a later regression. The comparison is of means, so a plan that is faster on average
  but worse for some constants is kept. Everything the plan forcing section says about what can be
  forced applies. The settings can be changed per session by a superuser for `pg_profiler_auto_correct()`
  and in `postgresql.conf` for the archiver.

### Saved traces and replay

A trace can be kept in tables, in the database you run the functions in (use the archive
database, where the archiver collects recordings and the web UI looks):

```sql
-- copy what the buffers hold now (here: only top-level statements of the "checkout" app)
SELECT pg_profiler_trace_save('before the release', '{"application": "checkout", "top_level_only": true}');

-- record from now on: the archiver copies new statements and events every second until the
-- recording is stopped, the duration is over or it holds max_statements statements
SELECT pg_profiler_trace_start('night batch', '{"min_ms": 5}', max_statements => 500000, duration => '2 hours');
SELECT pg_profiler_trace_stop(2);

SELECT id, name, source, state, statements, events, lost, note FROM pg_profiler_traces;
SELECT start_time, username, datname, exec_time_ms, query, params
  FROM pg_profiler_trace_statements WHERE trace_id = 2 ORDER BY seq;
SELECT pg_profiler_trace_delete(1);
```

The filter is a JSON object with the live trace's filters: `text` (in the statement,
parameters, application or SQLSTATE), `application`, `user`, `database` (parts of the
name, ignoring case), `cmd` (`select`, `insert`, ..., `utility`), `min_ms`, `errors_only`
and `top_level_only`; events only use the application, user and database filters.
`pg_profiler_trace_statements` has the columns of `pg_profiler()` plus `username` and
`datname`, the names at the time (OIDs mean nothing on another server). `lost` counts
statements the buffer overwrote before the recording read them (raise
`pg_profiler.buffer_size` or filter more). The web UI's own statements are never saved.
Saved traces are not purged; delete them when done. `pg_profiler_trace_create()`,
`pg_profiler_trace_append()` and `pg_profiler_trace_stop()` let a client add rows it read
elsewhere (the UI uses them to import files and to record standbys).

**Replay.** `pg_profiler_replay` (built with the web UI, in its image) runs a trace
again on another server:

```sh
# what would be replayed (nothing runs without --execute)
pg_profiler_replay --source postgres://me@prod-archive/postgres --trace 'night batch'
# run it on a test server, at twice the original pace, each session in its own database
pg_profiler_replay --file night_batch.ndjson --target postgres://me@test/postgres     --databases --speed 2 --execute --report outcome.ndjson
```

Each session of the trace (a process id, split at its logouts) gets its own connection,
and its top-level statements run in their order, each no earlier than its time in the
trace divided by `--speed` (`0` runs them as fast as possible, which keeps the order
within each session only). Sessions therefore overlap, and wait for each other's locks,
as they did. Captured bind parameters are put into the text as literals, so plans can
differ from those of prepared statements. Not replayed: nested statements (their function
runs them), text that was clipped (`pg_profiler.max_query_len`) or masked, statements
whose parameters were not captured (`pg_profiler.capture_params` with
`max_param_len` > 0) or were clipped, and `COPY` to or from the client. `--read-only`
runs only statements that read, in read-only sessions; `--set-role` switches each session
to its original user; `--databases` uses each session's own database. At the end it
reports how many statements succeeded, failed as in the trace or failed only now, the
queries that got slower, and how far it fell behind schedule; `--report` writes the
outcome of every statement. Connections are made without TLS.

### Standbys

On a hot standby the hooks, buffers, running table, events and statistics work as on a
primary (in memory). The archiver does not run there, so nothing is stored, and
`pg_profiler_runtime_stats` shows only the standby's own intervals in memory (the history
tables are the primary's copy). Query hints are kept in memory and work on a standby; plan
forcing on 17 and 18 writes `pg_hint_plan`'s table and therefore does not. Saving and
recording traces need a writable database; the web UI can record a standby into the
primary (see [Web UI](#web-ui)).

### OpenTelemetry export (OTLP)

Each recorded statement can be sent as an OpenTelemetry span to a collector, so it shows up
next to the application's own traces (Jaeger, Tempo, Honeycomb, ...):

```conf
# postgresql.conf
pg_profiler.otlp_enabled = on                              # restart
pg_profiler.otlp_endpoint = 'http://otel-collector:4318'   # spans go to <endpoint>/v1/traces
pg_profiler.otlp_service_name = 'orders-db'
#pg_profiler.otlp_headers = 'authorization=Bearer ...'     # only superusers can see it
#pg_profiler.otlp_include_query_text = off                 # leave the statement text out
```

A background worker reads the statement buffer every `otlp_export_interval_ms` (1 s) and
sends up to `otlp_batch_size` (512) statements per request as OTLP/HTTP protobuf. Backends
never wait for it: when the collector is slow or away, the buffer simply overwrites what was
not sent, and the worker counts it. A request that fails is tried three times and then given
up (counted as dropped), so the worker never falls behind for good; it starts again with new
statements when the collector is back.

- **Identity.** A top-level statement starts a trace; everything it runs (statements in
  functions, `DO` blocks, ...) joins that trace with the statement that ran it as parent.
  `pg_profiler_spans()` shows the ids, so a span can be found from a row of `pg_profiler()`.
  Nested statements are only recorded with `pg_profiler.track = all`.
- **Spans** are named `<operation> <database>` (`SELECT shop`, `CREATE shop`), of kind server,
  with status error and the SQLSTATE for failed statements. Attributes follow the database
  conventions (`db.system.name`, `db.namespace`, `db.operation.name`, `db.query.text`,
  `db.response.status_code`, `db.response.returned_rows`, `client.address`) plus `pg_profiler.*`
  (query id, plan id, planning and CPU time, block and WAL counters, user, application, pid,
  nesting level). Planning time becomes a child span `PLAN <database>`. The resource has
  `service.name` and `host.name`. Bind parameters are never exported; the statement text is
  (it is not normalised) unless `otlp_include_query_text` is off.
- **Status:** `SELECT * FROM pg_profiler_export_info()` (also on the web UI's Settings &
  health page) shows whether the worker runs, where it sends, how many statements were sent,
  dropped or are waiting, failed requests and the last error.
- **Limits:** plain `http://` only (no TLS library is built in): send to a collector on the
  same host or network and let that one use TLS. The worker connects to the archive database
  only to look up database and role names, and runs on standbys too. Incoming W3C
  `traceparent` comments are not read yet, so database spans start traces of their own.

`docker-compose.otel.yml` adds a collector that prints the spans it gets
(`docker compose ... logs -f otel-collector`), and `scripts/e2e-otel.sh` checks the export
against it.

### Roles and privileges

| Who | Can |
|---|---|
| anyone | read rows (query text, parameters and event detail of other users' statements show `<insufficient privilege>`) |
| superuser, `pg_read_all_stats`, **`profiler_reader`** | see all text (`profiler_reader`: also read the saved traces) |
| **`profiler_admin`** | also `pg_profiler_reset()`, manage capture rules, set or remove query hints, and force or unforce plans, run `pg_profiler_auto_correct()`, save, record, import and delete traces |

`profiler_reader` and `profiler_admin` are created by `CREATE EXTENSION`; grant
`profiler_reader` to the account a monitoring tool uses. The SQL surface
(`pg_profiler_api_version()` = 2) is what the web UI relies on.

### Configuration

| Setting | Default | Context | Meaning |
|---|---|---|---|
| `pg_profiler.enabled` | `on` | superuser | Master switch |
| `pg_profiler.track` | `top` | superuser | `none`, `top` (top-level statements) or `all` (also statements run inside functions) |
| `pg_profiler.track_utility` | `on` | superuser | Record DDL and other utility commands |
| `pg_profiler.track_events` | `on` | superuser | Record events (logins, deadlocks, ...) |
| `pg_profiler.track_running` | `on` | superuser | Publish each backend's running statement |
| `pg_profiler.apply_hints` | `on` | superuser | Apply the query hints and forced plans |
| `pg_profiler.force_max_misses` | `3` | superuser | Give up a forced plan after this many runs in a row with another plan (`0` = never) |
| `pg_profiler.auto_correction` | `off` | superuser | `off`, `report` (record proposals) or `on` (force the earlier plan, verify, revert); runs in the archiver |
| `pg_profiler.correction_window` | `1800` | superuser | Seconds of recent history checked for a regression |
| `pg_profiler.correction_baseline` | `86400` | superuser | Seconds before the window in which the good plan is looked for |
| `pg_profiler.correction_min_calls` | `20` | superuser | Runs needed in the window and with the good plan |
| `pg_profiler.correction_min_ratio` | `2` | superuser | How many times slower than the good plan a query must have become |
| `pg_profiler.correction_min_gain` | `1.2` | superuser | How many times faster than before a forced plan must be to be kept |
| `pg_profiler.correction_verify_calls` | `20` | superuser | Runs of a forced plan needed to decide |
| `pg_profiler.correction_verify_timeout` | `3600` | superuser | Seconds after which a forced plan that was not run often enough is taken away |
| `pg_profiler.correction_cooldown` | `21600` | superuser | Seconds before a reverted, failed or proposed query is tried again |
| `pg_profiler.correction_max_forced` | `20` | superuser | No automatic forcing while this many plans are forced in the instance |
| `pg_profiler.sample_rate` | `1.0` | superuser | Fraction (0–1) of top-level statements recorded. Nested statements follow their parent's decision |
| `pg_profiler.min_duration_ms` | `0` | superuser | Do not record successful statements faster than this. Errors are always recorded |
| `pg_profiler.capture_params` | `off` | superuser | Record bind parameter values. **Sensitive**: may contain personal data |
| `pg_profiler.buffer_size` | `10000` | restart | Number of executions kept |
| `pg_profiler.max_query_len` | `2048` | restart | Bytes of query text kept per execution (`0` = no text) |
| `pg_profiler.max_param_len` | `0` | restart | Bytes of parameter text kept per execution. `0` allocates no space, so parameters can never be captured |
| `pg_profiler.events_buffer_size` | `2000` | restart | Number of events kept |
| `pg_profiler.event_detail_len` | `2048` | restart | Bytes of detail text kept per event |
| `pg_profiler.running_query_len` | `1024` | restart | Bytes of text kept per backend for the running view |
| `pg_profiler.capture_plans` | `on` | superuser | Store the plan of each new plan shape |
| `pg_profiler.plan_format` | `text` | superuser | `text` or `json` |
| `pg_profiler.plan_buffer_size` | `500` | restart | Number of plans kept |
| `pg_profiler.max_plan_len` | `8192` | restart | Bytes of plan text kept per plan. `0` turns plan capture off and allocates no space |
| `pg_profiler.plan_sample_rate` | `0` | superuser | Fraction (0–1) of statements run with row counting so that outliers can be stored with actual rows |
| `pg_profiler.plan_outlier_ms` | `1000` | superuser | A sampled statement slower than this is stored with actual rows (`0` = off) |
| `pg_profiler.plan_misestimate_ratio` | `100` | superuser | A sampled statement with an estimate off by more than this factor is stored (`0` = off) |
| `pg_profiler.stats_capture` | `all` | superuser | `all`, `auto` or `none`: which statements go into the interval statistics |
| `pg_profiler.stats_auto_min_ms` | `1` | superuser | In `auto` mode, the run time that makes a query worth tracking |
| `pg_profiler.stats_interval` | `300` | restart | Length of a statistics interval in seconds (choose a divisor of a day) |
| `pg_profiler.stats_entries` | `5000` | restart | Distinct (database, role, query, plan) entries per interval |
| `pg_profiler.stats_text_len` | `1024` | restart | Bytes of query text kept per query for the statistics |
| `pg_profiler.wait_sample_ms` | `10` | restart | Wait sampling period in milliseconds (`0` = off) |
| `pg_profiler.archive` | `on` | reload | Store closed intervals in the archive database |
| `pg_profiler.archive_database` | `postgres` | restart | Database that holds the history; needs the extension |
| `pg_profiler.retention_days` | `30` | reload | Days of history to keep (`0` = forever) |
| `pg_profiler.max_archive_size_mb` | `1024` | reload | Size cap for the history; the oldest day is dropped first (`0` = no cap) |
| `pg_profiler.max_plans_per_query` | `20` | reload | Plans kept per query in the history (`0` = no cap) |
| `pg_profiler.otlp_enabled` | `off` | restart | Send recorded statements as OpenTelemetry spans |
| `pg_profiler.otlp_endpoint` | `http://localhost:4318` | reload | Collector base URL (`/v1/traces` is added); superusers only |
| `pg_profiler.otlp_headers` | | reload | Extra HTTP headers, `name=value,name=value`; superusers only |
| `pg_profiler.otlp_service_name` | `postgresql` | reload | `service.name` of the spans |
| `pg_profiler.otlp_include_query_text` | `on` | reload | Put the statement text in the spans |
| `pg_profiler.otlp_export_interval_ms` | `1000` | reload | How often the exporter looks for new statements |
| `pg_profiler.otlp_batch_size` | `512` | reload | Statements per request |
| `pg_profiler.otlp_timeout_ms` | `5000` | reload | How long to wait for the collector |

Memory: everything is allocated once at server start. A statement slot is 368
bytes + `max_query_len` + `max_param_len`; an event slot is 160 bytes +
`event_detail_len`; a plan slot is 88 bytes + `max_plan_len` + `max_query_len`;
the running view costs `max_connections` × (about 70 bytes + `running_query_len`);
the table of plans already seen is 128 KB; the hint table is about 150 KB and the forced plans about 150 KB; the statistics keep four intervals of
`stats_entries` entries of 488 bytes plus one `stats_text_len` text per entry
(and 48 bytes of wait counters per backend). With the defaults that is about
24 MB + 4.4 MB + 5 MB + 0.1 MB + 15 MB.
When a ring is full the oldest rows are overwritten (`pg_profiler_info()` counts
them).

### What is and is not recorded

- Statements run by parallel workers are not recorded separately; their work is
  part of the leader's totals.
- `EXECUTE` is recorded as the statement it runs (the `PREPARE`/`EXECUTE`/`DEALLOCATE`
  commands themselves are skipped), as in `pg_stat_statements`.
- Errors are captured when they happen during planning or execution (or in a
  utility command). Syntax errors never reach the statement hooks and are not
  recorded as statements, but cancels, deadlocks and authentication failures
  appear as events.
- A login event is written when the backend first runs a statement; a session
  that connects and does nothing only shows its logout.
- Query text is stored as written; it is not normalised, so literals are visible
  to anyone allowed to see the text.
- Overhead is a few microseconds per statement (instrumentation, two `getrusage`
  calls, and a short exclusive lock to append the row). On a Docker Desktop test
  box the difference to running without the extension was within run-to-run noise
  (about ±15 %), so a precise figure is not yet established.

## Development (Docker)

Both the Rust build and Postgres run in Docker; nothing needs to be installed
locally besides Docker.

```sh
# Lint and test inside the Rust + pgrx container
docker compose run --rm builder cargo clippy --features pg18 -- -D warnings
docker compose run --rm builder cargo pgrx test pg18
docker compose run --rm builder cargo pgrx test pg17
docker compose run --rm builder cargo pgrx test pg19

# Top-level behaviour tests (tests/pg_regress), with the library preloaded
docker compose run --rm builder bash scripts/regress.sh 18
# (the script preloads pg_hint_plan on 17 and 18, and pg_plan_advice on 19, for the forcing tests)

# Build the extension into a Postgres image and run it
docker compose up --build db
psql postgres://postgres:postgres@localhost:5432/postgres

# The same for another major version (17, 18 or 19)
PG_MAJOR=19 docker compose up --build db
```

The builder's pgrx configuration lives in a volume. If you created it before
PG19 was added, register the new server once with
`docker compose run --rm builder cargo pgrx init --pg19 /usr/lib/postgresql/19/bin/pg_config`.

See [docs/DESIGN.md](docs/DESIGN.md) for the design and the plan for OTLP export, and
[docs/ROADMAP.md](docs/ROADMAP.md) for the plan for Profiler parity, a Query Store and a GUI.

## License

Licensed under any of the following, at your option:

- MIT license ([LICENSE-MIT](LICENSE-MIT))
- BSD 3-Clause license ([LICENSE-BSD-3-Clause](LICENSE-BSD-3-Clause))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- PostgreSQL License ([LICENSE-PostgreSQL](LICENSE-PostgreSQL))

SPDX identifier: `MIT OR BSD-3-Clause OR Apache-2.0 OR PostgreSQL`

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project shall be licensed as above, without any
additional terms or conditions.
