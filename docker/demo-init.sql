-- Demo setup, run once when the database volume is first created.
-- (Demo passwords only: do not use these outside a local demo.)
CREATE EXTENSION pg_profiler;

-- The UI reads with a member of profiler_reader and, for the admin actions,
-- uses a member of profiler_admin that may also signal other backends.
CREATE ROLE profiler_ui LOGIN PASSWORD 'profiler_ui' IN ROLE profiler_reader;
CREATE ROLE profiler_ui_admin LOGIN PASSWORD 'profiler_ui_admin' IN ROLE profiler_admin, pg_signal_backend;

-- State, wait events and the blocking tree of other users' sessions come from
-- pg_stat_activity, which only members of pg_read_all_stats see in full.
GRANT pg_read_all_stats TO profiler_ui, profiler_ui_admin;

-- Store plans with actual rows for a sample of statements that turn out slow,
-- so the plan viewer has some.
ALTER SYSTEM SET pg_profiler.plan_sample_rate = 0.1;
ALTER SYSTEM SET pg_profiler.plan_outlier_ms = 20;
-- Plans in JSON, so that they can be forced from the query pages.
ALTER SYSTEM SET pg_profiler.plan_format = 'json';

-- Bind parameters, so that saved traces can be replayed (pg_profiler_replay). They can hold
-- personal data: switch this on only where that is acceptable.
ALTER SYSTEM SET pg_profiler.max_param_len = 1024;
ALTER SYSTEM SET pg_profiler.capture_params = on;

-- Lock waits and deadlocks show up as events only with these.
ALTER SYSTEM SET log_lock_waits = on;
ALTER SYSTEM SET deadlock_timeout = '1s';
