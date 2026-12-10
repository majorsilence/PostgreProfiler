# pg_profiler roadmap: Profiler parity, a Query Store, and a GUI

Status: **plan only, nothing here is implemented.** v1 (per-execution ring buffer,
see [DESIGN.md](DESIGN.md)) is done. DESIGN.md also holds the OTLP export plan,
which this roadmap schedules as phase F.

## 1. Goal

Give Postgres the two things SQL Server users reach for:

1. **SQL Server Profiler**: a live, filterable stream of individual events
   (statements starting and completing, errors, deadlocks, lock waits, logins,
   plans), with saved traces and replay.
2. **Query Store**: durable per-query, per-plan, per-time-interval statistics
   that survive restarts, show plan changes and regressions, and (eventually)
   let you pin a good plan.

…and a **GUI** over both.

## 2. Research summary

Sources read for this plan: Microsoft's Query Store and automatic tuning docs,
the PostgreSQL 18 `pg_stat_statements` docs and the pg_stat_plans / PoWA material,
and the PostgreSQL lock-logging docs. Items marked *(from memory)* are not
re-verified and need a check before they are relied on.

**What Query Store actually is** (Microsoft docs): three stores (queries/plans,
runtime stats, wait stats) aggregated per *runtime-stats interval*, flushed
asynchronously to the user database, with capture modes (`ALL`/`AUTO`/`NONE`/`CUSTOM`),
`MAX_PLANS_PER_QUERY`, size-based and stale-query cleanup, wait-stats capture
grouped into wait *categories*, manual **plan forcing**, and **automatic plan
correction** (detect a regression after a plan change, force the last known good
plan, verify, un-force if it didn't help). Its built-in reports are: Regressed
Queries, Overall Resource Consumption, Top Resource Consuming Queries, Queries
With Forced Plans, Queries With High Variation, Query Wait Statistics, Tracked
Queries.

**What Postgres already gives us**
- `pg_stat_statements` (PG18 docs): per-query aggregates incl. plan time;
  a newer change adds generic/custom plan call counters (check which release).
  No history, no per-plan stats, no per-execution detail.
- `pg_stat_plans` (new, pganalyze) tracks plan shapes over time using plan IDs;
  it deliberately does not track per-plan execution stats. `pg_store_plans`
  and the older `pg_stat_plans` exist but are less maintained.
- `auto_explain` logs plans for slow statements, to the server log only.
- Lock waits: `log_lock_waits` logs after `deadlock_timeout`; deadlocks are
  reported as `40P01` errors whose detail text lists the cycle; live blocking
  is `pg_stat_activity` + `pg_locks`.
- `pg_wait_sampling` *(from memory)* samples wait events in a background worker.
- **PoWA** is the closest prior art for history + UI: `powa-archivist` (extension
  + collector), `powa-web` (UI), optional `powa-collector` for remote hosts,
  PostgreSQL licence. It builds on `pg_stat_statements`, so it has no
  per-execution events and no plan store.
- PG18 and PG19 `PlannedStmt` have a `planId` field, but PG17 does not, and core
  does not fill it (checked on 19 too), so we compute our own plan fingerprint everywhere.

**Hooks and APIs checked in the pgrx 0.20 bindings (PG17 and PG18):**
`emit_log_hook`, `ExplainOneQuery_hook`, `set_rel_pathlist_hook`,
`set_join_pathlist_hook`, `join_search_hook`, `NewExplainState` +
`ExplainPrintPlan`, `BuildParamLogString`, `ShmemInitHash`,
`before_shmem_exit`, `RecoveryInProgress`, `pgstat_get_wait_event`, `ProcGlobal`
(PGPROC wait info), `PgBackendStatus` (`st_query_id`, `st_appname`,
`st_clientaddr`), and pgrx `BackgroundWorker::{connect_worker_to_spi,
wait_latch, transaction}`. `ClientAuthentication_hook` was **not** found in the
generated bindings; it likely needs a hand-written `extern` declaration.

**Overall verdict:** everything in Profiler is achievable with hooks plus shared
memory. Query Store's storage and reports are achievable with a background
worker that writes ordinary tables. The only genuinely hard item is **plan
forcing**, because Postgres has no native mechanism. It is isolated in phase E
behind a go/no-go spike.

## 3. Feature map

### 3.1 SQL Server Profiler → pg_profiler

| Profiler feature | Plan | Phase |
|---|---|---|
| Duration, CPU, reads/writes, RowCounts | done in v1 | – |
| ApplicationName, HostName, LoginName, DatabaseName | store `application_name`, client address and resolved role/db names in the record | A |
| TransactionID / grouping by transaction | store `xid` (if assigned), `vxid`, transaction start time | A |
| Column filters (db, app, login, duration, text) | capture rules in shared memory evaluated in the hooks, plus client-side filters in the UI | A, D |
| `…Starting` events, "what is running now" | per-backend slot in shared memory, written lock-free at statement start/end | A |
| I/O time, lock/other waits per statement | `blk_read/write_time` fields; wait-category sample counters per statement | A, C |
| Exception / Attention (cancel) | errors already recorded; tag `57014` as cancel | A |
| Login / Logout / Audit | `ClientAuthentication_hook` (manual extern, to verify) + `before_shmem_exit` into an **events ring** | A |
| Deadlock graph | `emit_log_hook` on `40P01`: keep the raw detail text, parse the cycle best-effort, store in the events ring; UI draws the graph | A |
| Lock waits / timeouts | `emit_log_hook` on the `log_lock_waits` message and `55P03` | A |
| Showplan (XML / statistics) | plan capture with plan fingerprint, EXPLAIN text/JSON via `ExplainPrintPlan` | B |
| Sort/spill warnings, missing-stats warnings | per-node instrumentation on a sampled subset: spill flags, estimate-vs-actual ratio | B |
| Bind parameters (RPC events) | optional, off by default: `BuildParamLogString` | A (opt-in) |
| Live trace grid, column chooser, templates | GUI | D |
| Save / load trace | file export in the GUI; "save to table" via the archive | D, G |
| Replay | replay tool using captured text + parameters, preserving per-session ordering and timing | G |
| Tuning Advisor feed | out of scope (possible later: HypoPG-based index advice) | – |
| Perfmon correlation | out of scope for the extension; the GUI may overlay `pg_stat_*` series | – |

### 3.2 SQL Server Query Store → pg_profiler

| Query Store feature | Plan | Phase |
|---|---|---|
| Interval-aggregated runtime stats per query + plan | in-memory aggregate table keyed `(dbid, userid, queryid, plan_id, interval)` | C |
| Persisted across restart, flushed asynchronously | archiver background worker writes partitioned tables | C |
| Avg / min / max / stddev | counters incl. sum of squares; plus a log-scale latency histogram (gives p50/p95/p99, which Query Store lacks) | C |
| Plan store, `MAX_PLANS_PER_QUERY` | `plan` table, plan text/JSON, per-query cap | B, C |
| Wait stats by category | sampler background worker attributes wait samples to `(queryid, category)` | C |
| Capture modes `ALL/AUTO/NONE/CUSTOM` | `pg_profiler.capture_mode` with thresholds (min calls, min total time) | C |
| Size and stale-query cleanup | time-partitioned tables, `retention_days`, size cap, stale-query purge | C |
| Reports: Top consumers, Overall consumption, High variation, Tracked query | SQL functions/views + GUI screens | C, D |
| Regressed Queries | SQL function comparing a recent window with a baseline using sums/sumsq (Welch-style test) and plan-change detection | C |
| Plan comparison / plan change timeline | plan diff in the GUI | D |
| Query hints (Query Store hints) | per-queryid GUC overrides applied in `planner_hook` | E |
| Plan forcing + failure reasons | PG 19: native `pg_stash_advice`; PG 17/18: `pg_hint_plan` hint table; stored plan translated to either; our own `plan_id` check for failures (spike result: [PLAN-FORCING-SPIKE.md](PLAN-FORCING-SPIKE.md)) | E |
| Automatic plan correction | regression → force last good plan → verify → revert | E |
| Read-only mode when full | we purge old partitions instead; read-only mode as a safety fallback | C |
| Works on readable secondaries | memory-only on standbys; the UI collector can archive remotely | later |

## 4. Architecture

```
                 ┌────────────────────────── PostgreSQL ──────────────────────────┐
 backends ─hooks─▶ ring buffer   events ring   aggregate hash   plan ring  running│
                 │     ▲              ▲              ▲                ▲      slots │
                 │     │   wait sampler bgworker ─────┘                │           │
                 │     └── archiver bgworker ──SPI──▶ pg_profiler.* tables (history)│
                 └───────────────────────────┬────────────────────────────────────┘
                                  SQL API (versioned views/functions, read roles)
                                             │
                              ┌──────────────▼──────────────┐
                              │ pg_profiler UI server (Rust) │  axum + tokio-postgres
                              │  REST + SSE, auth, saved     │
                              │  traces, multi-instance      │
                              └──────────────┬──────────────┘
                                             │ static SPA embedded in the binary
                                        browser (and later a Tauri desktop shell)
```

### 4.1 Extension side

- **Generic ring.** Refactor `ring.rs` into a reusable ring so we can have several:
  the statement ring (v1), an **events ring** (login, logout, deadlock, lock wait,
  cancel, spill; fixed header + `detail` text) and a **plan ring** (new plans and
  slow-outlier plans, large payload, small capacity).
- **Running-now table.** One slot per backend (`MaxBackends`) holding the current
  top-level statement (start time, queryid, nesting depth, state, wait-category
  sample counters). Written only by its owner with a sequence counter, read
  without locks. This gives "Starting" events and a live activity view cheaply.
- **Plan fingerprint (`plan_id`).** Hash of the plan tree *shape* (node tags,
  relations, indexes, join/sort/agg strategies; no costs, row estimates or
  constants), computed from `PlannedStmt` and cached by plan pointer for
  prepared statements. Works the same on PG17 and PG18.
- **Plan text capture.** On first sight of a `(queryid, plan_id)` per interval,
  build the EXPLAIN text/JSON via `NewExplainState`/`ExplainPrintPlan` and push
  it to the plan ring. For slow or mis-estimated outliers, a sampled
  `plan_sample_rate` enables cheap per-node instrumentation (rows, no timing)
  so the stored plan includes actuals, as `auto_explain` does.
- **Wait sampler bgworker.** Every ~10 ms read each backend's wait event from
  `PGPROC` and `st_query_id`; increment the wait-category counter in the
  backend's running slot (copied into the record at statement end) and in the
  aggregate table. Statements shorter than the sample period show no waits;
  that resolution limit is documented.
- **Aggregate table.** A shared-memory hash (`ShmemInitHash`) of per-interval
  counters, updated at `ExecutorEnd` with a per-entry spinlock (the
  `pg_stat_statements` pattern). Fixed size (`stats_entries`); the oldest interval
  is evicted first and drops are counted.
- **Archiver bgworker.** Connects to an *archive database* (GUC, default the first
  database where the extension was created; central archive like PoWA rather than
  one store per database), closes finished intervals and writes them with SPI
  into time-partitioned tables. Retention drops old partitions. It is skipped
  on hot standbys.
- **Capture rules.** A small array in shared memory (database, role,
  `application_name` prefix, min duration, `LIKE`/prefix on text, error-only)
  checked in the hooks before a record is built; cheap fields first.
- **SQL API contract.** A versioned schema the GUI depends on, so other clients
  can use it too: `pg_profiler_since(after_seq, max_rows)` (oldest-first, reports
  when the cursor was lapped), `pg_profiler_running()`, `pg_profiler_events(...)`,
  `pg_profiler.runtime_stats` (persisted **and** the in-memory current interval),
  `pg_profiler.plans`, `pg_profiler.regressed_queries(...)`, `pg_profiler_version()`.
  Roles `profiler_reader` and `profiler_admin` are created by the extension.

### 4.2 GUI

**Recommendation: a standalone web application** (Rust server + single-page app),
shipped as a Docker image and added to `docker-compose.yml`.

- **Why not in the database:** an HTTP server inside a Postgres background worker
  is a stability and security risk and would fight the backend's single-threaded
  model. **Why not desktop-only:** Profiler is a desktop tool, but a web UI is
  reachable from containers and remote servers; the same SPA can be wrapped in
  Tauri later at small cost.
- **Server:** Rust, `axum` + `tokio-postgres`, REST for queries and Server-Sent
  Events for the live trace (fed by `pg_profiler_since`). Embeds the built SPA
  with `rust-embed`, so the deliverable is one binary. It lives in `ui/` as its
  own Cargo workspace so the pgrx crate's build flags do not leak into it.
- **Frontend (to confirm):** Vue 3 + TypeScript + Vite, charts with uPlot or
  ECharts. Vue is chosen mainly so the execution plan viewer can reuse
  [pev2](https://github.com/dalibo/pev2) *(from memory: Dalibo's Vue plan
  visualiser, PostgreSQL licence; verify licence and fit)* instead of writing a
  plan renderer from scratch.
- **Auth and safety:** the UI connects with a read-only role; admin actions
  (reset, change capture rules, cancel backend, force plan) need the admin role
  and are confirmed in the UI. The UI has its own login (local users first, OIDC
  later), TLS, and never logs query text or parameters. Parameter capture is off
  by default and flagged as sensitive.
- **Multi-instance:** a saved-connections page (credentials encrypted at rest).
  Single instance is enough for the first release.

**Screens**

| Area | Screen | Source |
|---|---|---|
| Profiler | **Live Trace**: streaming grid, column chooser, per-column filters, pause/resume, find, group-by (query / app / user / session), detail pane with full text, plan and waits, saved templates, export | `pg_profiler_since`, events |
| Profiler | **Running Now**: running statements with elapsed time and waits, blocking tree, cancel/terminate (admin) | `pg_profiler_running`, `pg_locks` |
| Profiler | **Events**: deadlock graph, lock-wait timeline, login/logout/auth failures, errors by SQLSTATE | events ring + archive |
| Query Store | **Overall Resource Consumption**, **Top Resource Consumers** (metric picker, drill-down to plans) | `runtime_stats` |
| Query Store | **Regressed Queries**, **High Variation**, **Queries With Forced Plans** | `regressed_queries`, plans |
| Query Store | **Tracked Query**: time series per plan, plan picker, plan compare/diff | `runtime_stats`, `plans` |
| Query Store | **Wait Statistics** by category over time and per query | wait stats |
| Shared | **Plan viewer** (graphical plan, estimates vs actual, spill and misestimate flags) | plan text/JSON |
| Shared | **Settings & health**: capture rules, retention, buffer fill, dropped counters, extension version | `pg_profiler_info`, GUCs |

## 5. Phases

Sizes are relative (S ≈ days, M ≈ 1–2 weeks, L ≈ several weeks, XL = spike plus
build). Every phase ends with tests green on PG17, PG18 and PG19 and an overhead check.

### Phase A: richer trace and live visibility  (M–L) — built

**Status: implemented** on PG17 and PG18 (see "Phase A as built" below for how it
differs from this plan).

1. Refactor to a generic ring; add the **events ring**.
2. Session context fields (`application_name`, client address, role and database
   names), `xid`/`vxid`/transaction start, I/O timing. Check the record size and
   update the memory estimate in the README.
3. **Running-now table** and `pg_profiler_running()`.
4. `emit_log_hook` events: deadlock (raw detail + best-effort parsed cycle),
   lock wait, cancel; a recursion guard, and never `ereport` from the hook.
5. Login/logout/auth-failure events (verify or hand-declare
   `ClientAuthentication_hook`).
6. **Capture rules** (shared-memory array, SQL functions to set them).
7. `pg_profiler_since()` cursor API, roles, versioned API views.
8. Opt-in bind-parameter capture.
- *Tests:* pg_test + regress for every new event; a two-session deadlock test
  (needs a second connection, so use a TAP-style script or `pgrx` multi-client
  test); overhead benchmark with `pgbench` (budget: under 3 % TPS loss at defaults).

#### Phase A as built

Everything in items 1–8 above exists, with these differences:

- **No `ClientAuthentication_hook`.** `Port` is opaque in the pgrx bindings, so
  the hook could not read the user or database. Auth failures come from
  `emit_log_hook` (SQLSTATE class 28). A `login` event is written when a backend
  runs its first statement (the earliest point where the user and database are
  known), and `logout` from a `before_shmem_exit` callback.
- **Capture rules** are evaluated when a record is pushed, not at statement
  start, so they reduce ring noise but not instrumentation overhead.
- **`pg_profiler()` lost `toplevel`, `local_blks_hit` and `local_blks_read`.**
  pgrx table functions support at most 32 columns and the new fields needed the
  room. `toplevel` is `nesting = 0` (added back in the views); the local-block
  counters are still stored in the record and are exposed again when the API
  moves to a wider return type. This is API version 1.
- **Role names** are `profiler_reader` and `profiler_admin`: Postgres reserves
  the `pg_` prefix. Members of `profiler_reader` see all query text.
- **Running table** keeps only the top-level statement per backend (with a seqlock
  so readers never block); `pg_profiler_activity` joins it with `pg_stat_activity`
  for waits and `pg_blocking_pids`.
- **Lock waits** need `log_lock_waits = on`; the events are matched on the English
  message text. Verified by hand against real sessions: deadlock (full cycle with
  both statements), lock wait/acquired with durations, cancel, terminate and auth
  failure. Deadlocks and lock waits need two connections, so they are not in the
  automated suite; cancel, login, rules, roles, running, `since`, parameters and
  session context are.
- **Overhead:** on a Docker Desktop box `pgbench -S` showed no difference beyond
  run-to-run noise (about ±15 %), so the "under 3 %" budget is not yet verified;
  that needs a quiet Linux host.

### Phase B: plans and diagnostics  (L) — built

**Status: implemented** on PG17, PG18 and PG19 (user documentation is in the
README, "Plans"). What was built, and how it differs from the plan above:

1. **`plan_id`** (`src/plan.rs`). A 64-bit FNV-based hash over the plan tree: node
   tag, parallel-aware flag, scanned table OID (through the range table), index
   OID and direction, join type, aggregate strategy/split, set-operation
   command/strategy, ModifyTable operation and target, then the tree structure
   (left, right, Append/MergeAppend/BitmapAnd/BitmapOr/CustomScan children,
   SubqueryScan) and finally the statement's sub-plan list. Costs, row estimates,
   constants and parameters are not hashed. No per-version `cfg` shims were
   needed: the node structs read are identical on 17, 18 and 19. Golden tests
   (pg_regress `plans`): same shape with different constants gives one id; turning
   index and bitmap scans off gives a second id for the same `queryid`.
   Not cached by plan pointer (a recycled address could give a stale id); the
   walk is cheap for OLTP-sized plans, but caching generic plans is a possible
   optimisation.
2. **Plan ring** (`PlanRecord`, 88 bytes + `max_plan_len` + `max_query_len`, default
   500 slots) with text or JSON `EXPLAIN` output built by `ExplainPrintPlan`.
   A plan is stored the first time a `(database, queryid, plan_id)` is seen. "Seen"
   is a lock-free table of 16,384 hashes in shared memory (cache semantics: a full
   neighbourhood evicts an entry, so a plan can be stored again, never missed);
   `pg_profiler_reset()` clears it. JSON output needs the `Query` group opened
   around `ExplainPrintPlan`, as `EXPLAIN` does, or the document is invalid.
3. **Outliers with actuals.** `pg_profiler.plan_sample_rate` (default 0) runs a
   sample of statements with `INSTRUMENT_ROWS` (row counts, no timing). At
   `ExecutorEnd`, if the run was slower than `plan_outlier_ms`, wrote temp files
   (spill) or had an estimate off by more than `plan_misestimate_ratio`, the plan is
   stored again with actual rows and `max_misestimate`, once per combination of
   reasons. The estimate check walks the executor state tree, ignoring nodes under
   a `Limit`, parallel-aware nodes and nodes where both numbers are below 100 rows;
   merge and semi joins can still make an input look mis-estimated.
4. `plan_id` is in every statement record and in `pg_profiler()` /
   `pg_profiler_since()`.

**API version 2.** `pg_profiler()` and `pg_profiler_since()` were already at the 32
column limit of pgrx table functions, so `is_error` left them (it is
`sqlstate IS NOT NULL`; the views still have it) to make room for `plan_id`.
Added `pg_profiler_plans()`, `pg_profiler_plans_since()`, the views
`pg_profiler_plan_stats` (per query and plan) and `pg_profiler_plan_changes`
(queries with more than one plan, with slowdown factor), and four plan columns in
`pg_profiler_info()`.

**Test infrastructure.** The pgrx tests share one server and global state, so a
concurrent `pg_profiler_reset()` made a test flaky; `.cargo/config.toml` now sets
`RUST_TEST_THREADS=1`.

**Overhead.** A read-only `pgbench -S` (8 clients, very short statements, Docker
Desktop, interleaved runs) showed the whole profiler costing roughly 7 % against
`pg_profiler.enabled = off` with plan capture off; the extra cost of plan
fingerprinting and `plan_sample_rate = 1` could not be told apart from run-to-run
noise (about 10 %). That is on the shortest possible statements, but it means the
"under 3 %" budget is not established; measure on a quiet Linux host.

### Phase C: Query Store core  (XL)
1. Aggregate hash with counters, sum of squares, log histogram; capture modes.
2. Archiver bgworker, archive-database selection, schema and partitioning,
   retention and size cap, stale-query purge, `pg_profiler.runtime_stats` view
   that merges persisted and in-memory data.
3. Wait sampler bgworker and wait categories.
4. Report functions: top consumers, overall consumption, high variation,
   `regressed_queries` (statistical comparison + plan-change flag).
5. Extension upgrade scripts (`ALTER EXTENSION UPDATE`) from now on: this is the
   first phase with persistent user data, so schema migrations are mandatory.
- *Tests:* restart-survival test, retention test, a synthetic regression
  (change a plan by dropping an index) detected by `regressed_queries`.
- *Risk:* write amplification of the archiver. Mitigation: batch per interval,
  unlogged option, measured with `pgbench`.

**Phase C as built** (version 0.2.0, built in five steps):

- **Aggregates** (`src/stats.rs`): four rotating generations of `stats_entries`
  entries (488 bytes: calls, errors, sum/sumsq/min/max of execution time, planning
  time, rows, buffer/WAL/CPU/IO counters, a 60-bucket latency histogram with two
  buckets per octave, 12 wait counters), keyed by (database, role, query, plan) and
  tagged with the interval. Lookup and creation are lock-free (open addressing,
  state flag per entry), counters are updated under a per-entry spin flag, rotation
  takes one LWLock exclusively and readers (the archiver, SQL functions) shared.
  Unlike the plan, this is **not** a `ShmemInitHash`: a fixed table that is cleared
  as a whole needs no deletion and no dynahash partition locks. Query text lives in
  a separate cache of `stats_entries` slots (windows of 8, evict the least recently
  used, seqlock readers); the archiver resolves text from it when it stores an
  interval.
- **Archiver** (`src/archiver.rs`): one static background worker (started after
  recovery, so not on standbys) that connects to `pg_profiler.archive_database`,
  copies each closed interval (after a 2 s grace period) with a single
  `jsonb_to_recordset` insert, upserts query texts, touches plan rows, copies the
  plan ring into `pg_profiler_hist_plans` / `_plan_samples`, flushes the interval in
  progress at clean shutdown, and runs `pg_profiler_purge()` hourly. Deviation from
  the plan: the archive is **one central database** chosen by a setting (decision 3
  in section 7), not "the first database where the extension was created". A
  database without the extension makes the worker log a reminder every ten minutes.
- **History schema:** `pg_profiler_hist_stats` partitioned by day (UTC) with
  partitions created by `pg_profiler_ensure_partition()`; retention by days, then
  by size (oldest day first, never the last), stale query/plan/sample deletion and
  a per-query plan cap. `pg_profiler_runtime_stats` merges history with the
  intervals newer than the newest archived one, so a row is never counted twice.
- **Wait sampler** (`src/sampler.rs`): static worker, no database connection;
  every `wait_sample_ms` it increments one of 12 counters in the running slot of
  each backend that is executing a statement; the backend takes them at the end of
  its top-level statement. Waits are attributed to top-level statements only.
- **Reports** in SQL over `pg_profiler_runtime_stats`: top consumers (metric
  picker), overall consumption, high variation, query history (the tracked-query
  report), regressed queries (Welch's t from sums and sums of squares, ratio
  threshold, plan-change flag) and wait statistics. Percentiles come from the
  histogram (about 20 % resolution), which Query Store lacks.
- **Upgrades:** `sql/pg_profiler--0.1.0--0.2.0.sql` (generated from the difference of
  the two install scripts, additions only) and `scripts/test-upgrade.sh`, which
  upgrades a 0.1.0 database and compares every function, view, table and privilege
  with a fresh 0.2.0 install. Run in CI against the runtime image.
- **Tests:** pg_regress `stats`, `history` and `reports` (synthetic history with a
  known regression, noise filter, plan change and permissions), unit tests for the
  histogram and the wait classes, `scripts/e2e-archive.sh` (load, wait for the
  archiver, read history, reports and waits back; 10 s intervals).
- **Not done:** capture mode `custom` and automatic read-only mode when the
  archive is full (the size cap purges instead); persisted statistics on standbys;
  query text normalisation; rows lost between a crash and the last archived
  interval; a statistics reset that also clears the archive.
- **Measured:** an end-to-end run (4 pgbench clients, 10 s intervals, PG18) archived
  every interval with no lost or dropped entries, and the wait report showed 97 %
  lock waits on the `pgbench_branches` update. The overhead of aggregation (one
  hash lookup and a spin flag per statement, plus the sampler) was not measured
  separately; see the overhead note under phase B.

### Phase D: GUI  (XL, can start after phase A's API contract exists)
1. **D1 (after A):** server skeleton, auth, Live Trace, Running Now, Events,
   Settings, Docker image and compose service, a demo stack with a workload
   generator. **Built**, see "Phase D1 as built" below.
2. **D2 (after C):** Query Store screens, plan viewer and plan diff. **Built**, see
   "Phase D2 as built" below.
3. Saved templates and trace export (file); Playwright end-to-end tests against
   the compose stack; accessibility and keyboard basics.

**Phase D1 as built** (`ui/`, its own Cargo workspace, version 0.1.0):

- **Server** (`ui/server`): `axum` 0.8 + `tokio-postgres` through `deadpool-postgres`.
  There is almost no Rust that knows a column: every endpoint runs a SQL query
  wrapped in `jsonb_agg(to_jsonb(t))` and forwards the JSON, so the extension's SQL
  API stays the single contract. Integers beyond 2^53 (query and plan ids) are sent
  as strings, because JavaScript would round them; OIDs arrive as strings from
  `to_jsonb`. Two pools: a reader (`profiler_reader` + `pg_read_all_stats`) and an
  optional admin pool (rules, reset, cancel/terminate). The UI's own connections are
  named `pg_profiler_ui` and filtered out so its polling does not fill the trace.
- **Live feed:** one background poller reads `pg_profiler_since` and
  `pg_profiler_events_since` every 500 ms, only while somebody listens, and
  broadcasts batches over a `tokio::broadcast` channel to every SSE client, so the
  database load does not grow with the number of viewers. A client that falls behind
  gets a `lagged` event; a ring that wrapped sets `lapped` (the UI shows a notice).
- **Auth:** local users with Argon2id hashes (`hash-password` subcommand), random
  256-bit session tokens in memory, `HttpOnly; SameSite=Strict` cookie, a required
  `X-Profiler-UI` header on every mutating request, CSP and friends on every
  response, failed logins delayed. Deliberately not done: OIDC, TLS termination,
  login rate limiting per address, persistent sessions.
- **SPA** (`ui/web`): Vue 3 + TypeScript + Vite, no component library. Filtering,
  grouping, CSV export (formula-safe), merge-by-sequence and the blocking tree are
  pure functions with unit tests (vitest). Not virtualised: the grid renders 300 rows
  at a time and keeps at most 5000 in memory.
- **Not in D1:** the plan viewer (the detail pane shows the plan as text; pev2 is
  decision 7 and belongs to D2), saved templates, a lock-wait timeline, a deadlock
  graph (the cycle is shown as the server logged it), column filters per column,
  Query Store screens, saved connections, Playwright tests. Waits per statement
  and a time-series view need phase C's data and are D2.
- **Packaging:** `ui/Dockerfile` (node build with tests, cargo build with tests,
  slim runtime as an unprivileged user), `docker-compose.demo.yml` (database with the
  extension, UI, and `docker/workload.sh`: steady transactions, reports, errors, a
  long statement, lock contention behind an idle transaction, a periodic deadlock).
  CI builds the demo stack and runs `scripts/e2e-ui.sh`.
- **Dependencies and licences:** all permissive and compatible with the four project
  licences: Rust: axum, tokio, tokio-postgres, deadpool-postgres, serde, rand,
  argon2, rust-embed, mime_guess, tracing (MIT and/or Apache-2.0); web: vue,
  vue-router, vite, vitest, typescript (MIT / Apache-2.0). pev2 still needs its
  licence checked before D2.
- **Found while building it:** a reader that is not in `pg_read_all_stats` sees no
  state or wait events of other users' sessions in `pg_profiler_activity`; the docs
  and the demo grant it. Starting the stream while many statements run delivers
  hundreds of rows per second to the browser; the UI caps its buffer, and per-viewer
  server-side filters would be the next step if that becomes a problem.

**Phase D2 as built**:

- **Server** (`ui/server/src/qs.rs`): `/api/qs/*` endpoints over the report functions
  (`status`, `overall`, `top`, `variation`, `regressed`, `waits`, `wait-series`,
  `query`, `query/plans`, `plan`). Time ranges arrive as ISO timestamps, are
  validated against a character whitelist and cast to `timestamptz` in the database;
  metrics are checked against the extension's list; ids are parsed as numbers;
  limits and bucket sizes are clamped. Plans come from the history table first and
  fall back to the plan ring; runs with actual rows come from the samples table plus
  the ring.
- **SPA:** one shared time range (presets or custom, remembered, preset ranges move
  forward every 30 s), small SVG charts written for the app (line and stacked bars,
  hover values, toggleable legend; no chart library), and the screens listed in the
  README. The statistics logic is plain functions with tests: ranges and bucket
  sizes, axis ticks, the plan parser, the plan diff.
- **Plan viewer decision (decision 7):** **not pev2.** Its licence is the PostgreSQL
  licence, but it pulls in about 1.4 MB, Bootstrap's global CSS (which would restyle
  the whole app), a WTFPL-licensed layout package and CC-BY icons. The viewer here
  parses EXPLAIN text and JSON itself: a tree with the node's share of the estimated
  cost, estimate versus actual rows per loop, timings, and flags for misestimates (same
  rule as the server: ten times off with at least 100 rows), spills (`Disk:` or more
  than one hash batch), sequential scans of 10,000 or more rows and nodes that never
  ran. It is deliberately smaller than pev2 (no flame graph or per-node I/O charts);
  the plan text can be copied for an external viewer. Plans are stored as text unless
  `pg_profiler.plan_format = json`; both work.
- **Plan comparison:** a line diff of two plans, by default with costs, row counts and
  timings removed so that only changes of shape show.
- **Demo:** 30-second statistics intervals, a sampled-plan setting, and a workload job
  that drops and recreates an index every three minutes, which produces a plan change
  and a regression to look at.
- **Not done:** "Queries with forced plans" (phase E), saved views, deadlock graph and
  lock timeline, exporting charts, Playwright tests (the browser check was done by
  hand against the demo stack), per-statement wait series over time.

### Phase E: hints and plan forcing  (XL)
- **E0 spike: done, go** (details in [PLAN-FORCING-SPIKE.md](PLAN-FORCING-SPIKE.md)). The
  roadmap offered three routes: (a) per-queryid **GUC overrides** in `planner_hook`;
  (b) **path hooks** (a mini pg_hint_plan); (c) the existing `pg_hint_plan` extension. PG 19
  turned out to ship plan advice in core (`pg_plan_advice`, `pg_stash_advice`), which changes
  the picture. On a 12-query corpus, after a statistics change: advice written from the stored
  plan reproduced 16/16 on PG 19; `pg_hint_plan` hints translated from the stored plan
  reproduced 15/16 on 17 and 14/15 on 18 but only 10/16 on 19; the `enable_*` switches alone
  5 to 8 of 15 or 16. Every miss was silent (the tools reported success), so failure tracking
  has to be our own `plan_id` check. Route (b) is a no-go.
- **E1 hints: done** (version 0.3.0). Per-queryid planner settings (the part advice cannot
  express: aggregation, eager aggregation, Material, Memoize), applied in `planner_hook`
  on 17, 18 and 19. As built:
  - `pg_profiler_hint_set(queryid, 'enable_hashagg = off, ...')`, `pg_profiler_hint_remove(queryid)`,
    `pg_profiler_hints()` (database, hints, created, times applied). Set and remove need
    `profiler_admin`; `pg_profiler.apply_hints` is a global kill switch.
  - Accepted settings: the `enable_*` switches and the planning cost settings (list in the
    README). Each value is validated by PostgreSQL itself when the hint is set.
  - The planner hook looks the query id up in a 256-entry table in shared memory (one
    unlocked read when the table is empty; otherwise a shared lock and a walk over a 4 KB
    array of keys), opens a GUC nest level, sets the values with `set_config_option` and
    restores them with `AtEOXact_GUC` afterwards, on errors too (a regress test plans a
    failing hinted statement and checks the settings are back). No SPI, so no extra
    queries show up in the profiler (the cost that the `pg_hint_plan` hint table had in the
    spike).
  - Stored in shared memory plus `pg_profiler_hints.tsv` in the data directory (written
    atomically after each change, read at start). Not replicated. Keyed by (database, query id).
  - Changing a hint invalidates cached plans of the database at commit
    (`CacheInvalidateRelcacheAll`); a regress test shows a prepared statement with a cached
    generic plan switching to the hinted plan and back. E2 should do the same after changing
    advice, since `pg_stash_advice` alone leaves cached plans alone (E0 finding).
  - The hint table is **not transactional**: a hint set in a transaction that rolls back stays
    until removed (like the capture rules). Query ids ignore constants and aliases, so a
    hint covers every constant a query is run with.
  - Overhead (`pgbench -S -M simple`, 1 client, 10 s runs, 3 rounds, Docker Desktop, PG 18):
    no hints 7017 tps on average, one hint 6974 (-0.6 %), a full table of 256 hints that
    match nothing 6554 (-6.6 %, runs between 6244 and 6799). Run-to-run noise here is about
    5 %, and the lookup itself should cost well under 1 % (a 4 KB scan and a shared lock per
    planned statement), so read the last figure as unresolved rather than as a cost. A
    quiet-machine measurement is still owed against the 3 % budget.
  - Tests: pgrx tests (plan_id changes with the hint and returns after removal, settings do
    not leak, bad names and values are rejected), the `hints` pg_regress file, and the upgrade
    test, which now goes 0.1.0 -> 0.2.0 -> 0.3.0 (`sql/pg_profiler--0.2.0--0.3.0.sql`). Green on
    17, 18 and 19.
  - Not done: hints from the GUI (E4), hints in the history archive, and a hint that
    names a plan (that is E2).
- **E2 forcing: done** (version 0.4.0). A record per `(database, query id)`: the expected
  `plan_id`, the directions that produce it, and what was observed since. As built:
  - `pg_profiler_force(queryid, plan_id)` takes the stored plan from the plan buffer (it must
    be JSON: `pg_profiler.plan_format = 'json'`), `pg_profiler_force_plan(queryid, plan_id, plan)`
    takes a JSON plan from the caller (for the GUI's history archive, which outlives the buffer),
    `pg_profiler_unforce(queryid)`, and `pg_profiler_forced()` (status, directions, switches,
    counts, last observed plan, reason). `profiler_admin` forces; `profiler_reader` sees the
    directions. `pg_profiler.apply_hints = off` turns forcing off too.
  - The translator is `src/translate.rs`, the Rust port of the spike's `translate.py`
    (serde_json): PG 19 plan advice (join order, join and semi-join methods, scans) or
    `pg_hint_plan` hints (scans, join methods, `Leading`), plus planner switches for what
    neither names. Names are quoted when needed and partition scans use the parent's name; index
    names get their schema for advice. Unit tests cover the translation.
  - **PG 19:** the advice and the switches are set as settings (`pg_plan_advice.advice`) while the
    query is planned, through the same machinery as E1 hints; `pg_stash_advice` is not needed.
    `pg_plan_advice` itself checks the advice when the plan is forced.
  - **PG 17 and 18:** the hints go to `hint_plan.hints` (by query id) when forcing, and a new
    post-parse-analyze hook (`src/hooks/parse.rs`) switches `pg_hint_plan.enable_hint_table` on
    around the previous hook for a forced query id. That is needed because `pg_hint_plan` reads its
    hints while a statement is analysed, not when it is planned (a first version that only set it in
    the planner hook did not work). pg_profiler must be listed **after** `pg_hint_plan`. Every other
    query keeps `enable_hint_table` off, so there is no extra query per statement.
  - **Verification** (`force::observe`, called where `plan_id` is computed): every tracked execution is
    compared with the expected `plan_id`; `pg_profiler.force_max_misses` (default 3) misses in a row
    mark the forced plan `failed` and stop applying it. This replaces tool feedback, which the spike
    found to be wrong.
  - The table (64 records, 2 KB of directions each, about 150 KB) lives in shared memory and in
    `pg_profiler_forces.tsv`; not transactional, not replicated; cached plans are invalidated like for
    hints. A regress test shows a prepared statement with a generic plan switching to the forced plan and back.
  - A bug found on the way: a hook chained to another extension's hook (pg_hint_plan here, or
    pg_stat_statements) lost its error handling, because errors raised in C code by the chained function
    skipped the Rust `try` blocks (planner errors were not recorded and `backend::leave` did not run).
    The chained calls now go through `pg_guard_ffi_boundary` (`hooks::guard`) in the planner, executor
    and utility hooks. The regress suite now runs with `pg_hint_plan` preloaded on 17 and 18 and
    `pg_plan_advice` on 19, which exercises it.
  - Tests: translator unit tests; the `forcing` pg_regress file, with the same output on 17, 18 and 19
    (a scan, a join and an aggregation forced and reproduced, prepared statements, a forced plan that
    cannot be produced being given up, bad input, privileges, the kill switch); the upgrade test now goes
    0.1.0 -> 0.2.0 -> 0.3.0 -> 0.4.0 (`sql/pg_profiler--0.3.0--0.4.0.sql`). Green on 17, 18 and 19.
  - The toolchain image now installs `pg_hint_plan` for 17 and 18 (the runtime image does not).
  - Not done: the slowdown check ("un-force on a clear slowdown": E3 will compare timings of the forced
    plan with the old one), a GUI (E4), forced plans in the history archive, text plans (they must be
    JSON), parallel (`Gather`) plans, cleaning up records of dropped databases, and forcing on a standby.
- **E3 automatic plan correction:** Regressed report + E2, verified and reverted if it did not help.
  **Phase E3 as built** (version 0.5.0):
  - `pg_profiler.auto_correction = off | report | on` (default off). The archiver runs a round every minute
    (`src/correct.rs`): first it settles the attempts under watch, then it looks for new regressions. `report`
    only records proposals. `pg_profiler_auto_correct(dry_run)` runs one round in the caller's session, for
    tests and for a "run now" button.
  - **Finding:** `pg_profiler_correction_candidates()` (SQL over `pg_profiler_runtime_stats` and the stored
    plans): per query the best baseline plan (lowest mean among plans with enough runs), which made at most a
    tenth of the recent runs, whose mean is at least `correction_min_ratio` times lower than the mean of the
    recent runs with other plans, with Welch's t of at least 3, with its plan stored as JSON, and no attempt that is open, kept, or younger
    than the cooldown. This is "the best earlier plan", not "the last good one".
  - **Applying:** forcing and un-forcing run in a short-lived **dynamic background worker** that connects to the
    database of the query (`src/corrector.rs`), because the directions are built from that database's catalogs
    (index schemas on 19, the `hint_plan.hints` table on 17/18) while the archiver sits in the archive database.
    The request (JSON with the stored plan) goes in a dynamic shared memory segment and the answer (or the error
    message) comes back in it after the worker has exited. Both ways use the same `pg_profiler_force_plan()` /
    `pg_profiler_unforce()` as people do.
  - **Verifying** (`correct::verdict`, a pure function with unit tests): only intervals that started after the
    plan was forced count; after `correction_verify_calls` runs the forced plan is kept when its mean is at least
    `correction_min_gain` times lower than the regressed mean (the sums kept in the attempt row) and Welch's
    t is at least 2. Otherwise, and when the forced plan is `failed` (E2's plan_id check), and when too few
    runs came within `correction_verify_timeout`, it is un-forced and the attempt is `reverted`. A forced plan that
    is gone or replaced by somebody else closes the attempt as `cancelled`.
  - **State** is the table `pg_profiler_hist_corrections` (view `pg_profiler_corrections`): state, windows'
    sums before, during and after, plan ids and the reason in words. The attempt row is written before the
    plan is forced, so a round that dies in between leaves a row that the next round settles. Rows are purged
    with the rest of the history.
  - A finding of the tests: requiring that *no* recent run used the good plan was too strict; a single run
    with that plan in the window (some constants still get it) hid the regression. Now it may make up to a tenth.
  - Tests: unit tests of the verdict; the `corrections` pg_regress file (a proposal, a kept plan, a plan that
    did not help, the limit, the timeout, a plan someone removed, a plan the planner does not follow, a
    nothing-to-force plan, a plan stored as text, a query of **another database**, privileges), the same output
    on 17, 18 and 19; the upgrade test now goes 0.1.0 -> 0.5.0 (`sql/pg_profiler--0.4.0--0.5.0.sql`).
  - Not done: watching a kept plan for a later regression, un-forcing when the data changed so much that the
    forced plan is wrong now, a GUI (E4), a per-query opt-out, correction on standbys (the archiver does
    not run there), and a time-weighted verification (it compares means over the whole verification period).
- **E4 GUI:** force and un-force on the plan list of a query, queries with forced plans, status.
  **Phase E4 as built** (web UI only; the extension stays at 0.5.0):
  - A **Plan Control** page: forced plans (status, what the planner did, applied / matched /
    missed), hints, the correction attempts with the before, regressed and after averages and the
    reason, the correction settings and whether the forcing back end is loaded. Admins can un-force,
    remove a hint, check for regressions (a dry run) or run a correction round.
  - The **query page** has a plan control card (forced plan, hint editor, the query's correction
    attempts) and a **Force** button next to each stored plan; the forced plan is marked in the list.
  - Changes run in the **query's own database**: the UI reuses the admin connection string with that
    database's name (a small pool per database, made when first needed) and calls the extension there.
    The plan to force comes from the archive or the plan buffer (JSON only) and is passed to
    `pg_profiler_force_plan()`, so forcing does not depend on the plan still being in that database's
    buffer. A database without the extension, a text plan or a missing back end gets a plain message.
  - Errors of these admin actions show what the database said (to admins only); the other endpoints
    still keep database messages out of the browser.
  - The demo can switch forcing on (`PG_PRELOAD`, plans stored as JSON), and `scripts/e2e-ui.sh` sets
    and removes a hint, rejects a non-planner setting, forces and un-forces a plan (or checks the
    "not loaded" message) and runs a correction check.
  - Not done: forcing a plan that was only seen with actual rows (outlier samples), editing the
    directions by hand, a per-query opt-out of the automatic correction, and choosing the correction
    settings in the UI (they are server settings).
- *Risk:* the spike removed the largest one. Left: cached plans are not affected by a changed
  stash until replanned, `pg_hint_plan` is version-sensitive, and the corpus was small.

### Phase F: OTLP export  (M) — built
Already specified in [DESIGN.md](DESIGN.md) "Phase 2". Independent of A–E apart
from using the span ids it adds to the record; schedule it whenever useful.

**Status: implemented** (version 0.7.0; user documentation in the README, "OpenTelemetry export"),
in two steps, with these differences from the design:

- **F1, span identity.** `TraceRecord` gained `trace_id`, `span_id` and `parent_span_id` (368
  bytes now). Instead of reusing the executor's start stack, a separate per-backend stack holds
  every running *tracked* statement, executor and utility alike, so a statement inside a `DO`
  block or a function finds its parent (the design's note about utility statements). Entries are
  dropped with the sub-transaction they started in, like the start stack. Ids come from
  `pg_prng`. `pg_profiler_spans()` exposes them, which is what the pg_regress test (`spans`) and
  the end-to-end test use to match spans.
- **F2, the exporter.** No `opentelemetry-proto`/`prost`: the few OTLP messages are encoded by
  hand (`src/otlp.rs`, unit-tested against a small decoder). HTTP is `ureq` 2 *without* TLS,
  which keeps TLS libraries (and their licences) out of the extension; `https://` endpoints are
  not supported, a local collector is. The cursor and counters live in a small shared-memory
  region of their own rather than in the ring header (no room there), so a restarted worker
  continues where it was; `pg_profiler_export_info()` reads them instead of new columns in
  `pg_profiler_info()`. The worker starts at a consistent state, so it runs on standbys too, and
  connects to the archive database only to look up database and role names (refreshed every
  minute). Collector answers 429 and 5xx, and connection errors, are retried (three tries,
  backing off); other refusals drop the batch at once. Planning is a child span `PLAN`.
  `otlp_endpoint` and `otlp_headers` are superuser-only settings, since they can carry credentials.
- **Tests:** unit tests for the encoding (fields, timestamps, parents, errors, planning spans,
  text on and off), pg_regress `spans` on 17, 18 and 19, and `scripts/e2e-otel.sh` against a real
  collector (`docker-compose.otel.yml`): ids, parent links, status and attributes as the
  extension recorded them; then the collector is stopped during a burst of statements (they run
  as fast as before, failures and drops are counted) and started again (the export recovers).
- **Dependencies and licences:** `ureq` 2 without TLS, with `base64`, `log`, `url`,
  `percent-encoding` and `once_cell` (MIT or Apache-2.0); `url`'s `idna` brings in the ICU4X
  crates (`icu_*`, `zerovec`, `yoke`, ...), under Unicode-3.0, a permissive licence that asks for
  its notice to be kept with binary distributions.
- **Found while testing it:** a statement that fails while it is planned (constant folding of
  `1 / 0`, an unknown column) is recorded by the planner hook, which first went without ids; the
  end-to-end test found its span arriving with a zero span id. It now gets a leaf span, and
  pg_regress `spans` covers it. The demo traces with `track = all`, which makes the collector
  print several megabytes a second; the end-to-end test pauses the workload while it runs.
- **Not done:** reading an incoming W3C `traceparent` (sqlcommenter) so that database spans join
  the application's trace, TLS, gzip, and exporting events (deadlocks, lock waits) as span events
  or logs. The overhead budget still needs a quiet Linux host to measure.

### Phase G: persistence extras and replay  (L) — built
Save traces to a table, load them back into the GUI, and a **replay** tool
(captured text plus parameters, per-session ordering, speed factor, target
server). Standby support (memory-only on standbys, UI-side archive).

**Status: implemented** in four steps (extension version 0.6.0; user documentation in the
README, "Saved traces and replay" and "Standbys"):

- **G1, saved traces in the extension** (`src/sql_traces.rs`, almost all SQL). Three tables:
  `pg_profiler_traces` (one row per trace: source, state, filter, limits, counters, the
  server's `max_query_len`/`max_param_len` at capture time so a replay can tell clipped text),
  `pg_profiler_trace_statements` (the columns of `pg_profiler()` plus the role and database
  *names*, because OIDs do not travel) and `pg_profiler_trace_events`. Three ways to fill one:
  `pg_profiler_trace_save()` copies the buffers now; `pg_profiler_trace_start()` starts a
  recording that the **archiver** collects every second (it wakes every second while one runs,
  every five otherwise; the statistics are still archived every five) until it is stopped, its
  time is up or it holds `max_statements`; and `pg_profiler_trace_create()` /
  `_append()` / `_stop()` for clients (file imports, standbys). The filter is a JSON object with
  exactly the live trace's filters, checked by `pg_profiler_trace_filter()` and applied by
  `pg_profiler_trace_match()`, so the UI, the server and the recorder filter alike. A recording
  keeps cursors into both rings, counts statements the ring overwrote before it read them
  (`lost`), never copies the UI's or its own statements, and stops when the server restarted
  (the rings start again at zero). Readers read traces; admins write them (table privileges,
  functions are `SECURITY INVOKER`).
- **G2, the web UI**: "Save buffer…" and "● Record…" on the Live Trace (with the current filters),
  a Saved Traces page (list, stop, delete, export, import a file, open a file locally) and a page
  per trace. Large traces are filtered, counted and grouped in the database and read in pages
  of 5,000; files are handled in the browser. The trace grid, filters and column choice became
  components shared with the Live Trace. **Trace files** are JSON lines (a `trace` line, then
  `statement` and `event` lines, 64-bit ids as strings), streamed by the server for export and
  read in batches of 1,000 for import (a failed import leaves nothing behind).
- **G3, `pg_profiler_replay`** (`ui/replay`, shipped in the UI image): reads a file or a saved
  trace, splits the top-level statements into sessions (process id, split at its logouts),
  gives each session its own connection and runs its statements in order, each no earlier
  than its offset in the trace divided by `--speed`, so cross-session timing and lock waits are
  reproduced. Parameters, as `BuildParamLogString` wrote them, are inlined as literals by a small
  lexer that skips strings, quoted names, comments and dollar quotes. Skipped, with the reason
  counted: masked or clipped text, missing or clipped parameters, client `COPY`, and writes
  under `--read-only` (which also makes the sessions read-only). Dry run by default; `--execute`
  needs `--target`. The summary compares outcomes with the trace (failed as before / only now),
  lists queries that got slower and the largest delay behind schedule; `--report` writes one
  JSON line per statement.
- **G4, standbys**: on a standby `pg_profiler_runtime_stats` now shows only the standby's own
  intervals (the history tables there are the primary's copy, which made the view mix the
  primary's history with the standby's last intervals). Saving and recording raise a clear
  error on a standby. The UI records a standby itself (the "UI-side archive"): with
  `PROFILER_ARCHIVE_DB_URL` pointing at the primary's archive database, saving and recording
  read the standby's rings through the reader connection (filtered by the extension's own
  functions on the standby) and append to a client trace on the primary. That recording lives
  in the UI process. `docker-compose.standby.yml` adds a streaming standby and a second UI.
- **Tests:** pg_regress `traces` (filters, saving, recordings with limits and stops, client
  traces, permissions) on 17, 18 and 19; the upgrade test from 0.1.0 to 0.6.0; vitest for the
  trace files and filters; Rust tests for the replay tool (parameter parsing and inlining,
  sessions, timestamps, the summary) and the server; `scripts/e2e-ui.sh` (saved traces through
  the API), `scripts/e2e-replay.sh` (a two-session trace with a transaction, parameters and an
  expected duplicate-key error replays with the same outcome and the same rows; the demo
  workload replays read-only and shows up in the trace) and `scripts/e2e-standby.sh`; a
  browser check of the Saved Traces pages.
- **Found while building it:** `current_setting()` returns the length settings with their unit
  (`2kB`), so they are read from `pg_settings`; and, from phase E3, `profiler_admin` could not
  write `pg_profiler_hist_corrections`, so a correction round run from the UI failed once there
  was something to record (fixed with a grant in 0.6.0).
- **Not done:** archiving a standby's *statistics* (that needs a server column in the history
  tables and in every report; the standby keeps them in memory), resuming a UI recording after
  the UI restarts, replaying prepared statements as prepared statements, TLS in the replay tool,
  and a replay started from the UI.

### Phase H: PostgreSQL 19 support  (M) — built

**Status: implemented.** `pg19` is a cargo feature, PG 19 is in the toolchain image,
the CI matrix and the runtime image (`PG_MAJOR=19 docker compose up --build db`).
Tests, clippy and pg_regress are green on 17, 18 and 19. What changed in core, and
what we did about it:

- **Planner hook** takes an extra `ExplainState *` argument (null outside EXPLAIN).
  Handled with a `cfg` pair around a shared implementation.
- **Query instrumentation was reworked.** `QueryDesc::totaltime` is gone. Core now
  allocates `QueryDesc::query_instr` in `ExecutorStart` from
  `query_instr_options` and starts/stops it around `ExecutorRun`/`ExecutorFinish`.
  We OR `INSTRUMENT_ALL` into `query_instr_options` *before* chaining, which means
  the sampling decision (`begin_top_level`) now happens before the chain on every
  version. `InstrAlloc` lost two arguments and `Instrumentation::total` is an
  `instr_time`, not seconds. `InstrEndLoop` is only for plan nodes now.
- **`instr_time` ticks are no longer nanoseconds on PG 19.** Timing may use the
  CPU's TSC, and `INSTR_TIME_GET_NANOSEC` converts through `pg_ticks_to_ns`. Taking
  the ticks as nanoseconds showed a 200 ms sleep as 720 ms. We convert with
  `pg_sys::pg_ticks_to_ns` (execution time and block I/O times), and a test now
  checks that `pg_sleep(0.2)` records about 200 ms. **Any later code that reads an
  `instr_time` must go through `ticks_us`.**
- `ExecutorRun` keeps the PG 18 signature (no `execute_once`).
- `emit_log_hook`, the xact callbacks, `BuildParamLogString`, the `ProcessUtility`
  hook, shared-memory requests and the `BufferUsage`/`WalUsage` fields we read are
  unchanged. `BufferUsage` now splits I/O time into shared/local/temp, which PG 18
  already did.
- Core still does **not** compute `planId` on 19, so phase B's own plan fingerprint
  stays.
- For local development: the pgrx config sits in the `pgrx-data` volume, so an
  existing volume needs `cargo pgrx init --pg19 ...` once (README).

### Suggested order
`A → H → D1 (parallel with B) → C → D2 → E0 → E1/E2/E3 → G`, with F slotted in
wherever OTLP is wanted. All phases (A to H) are done.

## 6. Cross-cutting concerns

- **Overhead budget:** every phase measures `pgbench` TPS and p99 latency with
  the feature on versus off; budget under 3 % at defaults. Features that cost
  more (parameters, plan instrumentation, wait sampling period) are opt-in or
  sampled.
- **Memory:** all shared memory is sized at start from GUCs and documented in
  the README (`buffer_size`, `events_size`, `stats_entries`, `plan_ring_size`).
- **Privacy:** query text and parameters can contain personal data. Keep the
  `pg_stat_statements` visibility rule, mask parameters unless explicitly
  enabled, and document that text is not normalised. A normalisation option
  (literal stripping) is worth adding before the archive stores text long term.
- **Compatibility:** PG17, PG18 and PG19 are all in the CI matrix (phase H is done).
- **Co-existence:** keep using the core `queryid` so rows join to
  `pg_stat_statements`; document running both.
- **Packaging:** Docker images for the extension and the UI; compose demo
  with a workload generator; later `.deb`/`.rpm` for the extension.
- **Testing:** pgrx tests and `pg_regress` per feature; two-session tests for
  locks and deadlocks; UI unit tests plus Playwright end-to-end; a benchmark
  harness in CI that fails on large regressions.

## 7. Decisions to confirm

Defaults used above are in brackets; say if any should change.

1. **GUI form** [standalone web app, Tauri wrapper later] vs desktop-first.
2. **Frontend stack** [Vue 3 + TypeScript + Vite, to reuse pev2].
3. **Archive location** [one central archive database] vs a store per database
   like Query Store.
4. **Plan forcing depth** [spike first; ship hints, then forcing only if the
   spike passes]. The spike passed: hints (E1), then forcing (E2) on top of PG 19 native
   advice and, on 17/18, the optional `pg_hint_plan`. Say if depending on `pg_hint_plan` is
   not acceptable; the alternative is forcing on 19 only.
5. **Bind-parameter capture** [opt-in, off by default] and whether to add literal
   normalisation before archiving query text.
6. **Multi-instance in the first GUI release** [no, single instance first].
7. **Licensing of UI dependencies** [must be compatible with the four project
   licences; check each dependency, starting with pev2].
