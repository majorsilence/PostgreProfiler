-- automatic plan correction: a regression is found in the history, the best earlier plan is
-- forced (by a short-lived worker), and after a while kept or taken away again.
-- (PostgreSQL 19 uses plan advice, 17 and 18 use pg_hint_plan; the output below does not depend on it)
DO $$ BEGIN
  IF current_setting('server_version_num')::int < 190000 THEN
    CREATE EXTENSION IF NOT EXISTS pg_hint_plan;
  END IF;
END $$;
SET pg_profiler.track = 'top';
SET pg_profiler.plan_format = 'json';
SET max_parallel_workers_per_gather = 0;
SELECT pg_profiler_reset();
CREATE TABLE regress_corr_t AS SELECT g AS id, g % 100 AS k FROM generate_series(1, 20000) g;
CREATE INDEX regress_corr_k ON regress_corr_t (k);
ANALYZE regress_corr_t;
CREATE VIEW regress_forced AS SELECT * FROM pg_profiler_forced() WHERE database = current_database();
-- attempts of this database only
CREATE VIEW regress_attempts AS SELECT * FROM pg_profiler_corrections WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database());

-- Synthetic history for a query: the good plan ran 100 times in each of four intervals (10 ms),
-- the bad one 100 times in each of the two latest (30 ms). Intervals are placed relative to now,
-- which the correction looks at (recent: the last 30 minutes, baseline: the 24 hours before).
CREATE FUNCTION regress_corr_stat(q bigint, p bigint, at timestamptz, calls bigint, mean float8, sd float8) RETURNS void
LANGUAGE sql AS $$
    SELECT pg_profiler_ensure_partition(at);
    INSERT INTO pg_profiler_hist_stats
    SELECT at, coalesce(nullif(current_setting('regress.dbid', true), '')::oid,
                        (SELECT oid FROM pg_database WHERE datname = current_database())), 10, q, p, calls, 0,
           calls * mean, calls * (mean * mean + sd * sd), mean - sd, mean + sd, 0,
           calls, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
           (SELECT array_agg(CASE WHEN g = least(60, floor(ln(mean * 1000) / ln(2) * 2)::int + 1)
                                  THEN calls::int ELSE 0 END ORDER BY g) FROM generate_series(1, 60) g),
           array_fill(0, ARRAY[12])
$$;
CREATE FUNCTION regress_corr_history(q bigint, good bigint, bad bigint) RETURNS void
LANGUAGE sql AS $$
    SELECT regress_corr_stat(q, good, now() - m * interval '1 minute', 100, 10, 1) FROM unnest(ARRAY[90, 80, 70, 60]) m;
    SELECT regress_corr_stat(q, bad, now() - m * interval '1 minute', 100, 30, 3) FROM unnest(ARRAY[20, 10]) m;
$$;
-- the stored JSON plan of the good one, as the archiver would keep it
CREATE FUNCTION regress_corr_plan(q bigint, p bigint) RETURNS void
LANGUAGE sql AS $$
    INSERT INTO pg_profiler_hist_plans
    SELECT dbid, queryid, plan_id, now(), now(), plan, format
      FROM pg_profiler_plans(1000) WHERE queryid = q AND plan_id = p AND format = 'json' AND plan IS NOT NULL LIMIT 1
$$;
-- runs of the forced plan after it was forced (in a future interval, so that they count as later)
CREATE FUNCTION regress_corr_after(q bigint, p bigint, mean float8) RETURNS void
LANGUAGE sql AS $$ SELECT regress_corr_stat(q, p, now() + interval '1 minute' + (p % 1000000) * interval '1 microsecond', 40, mean, 1) $$;
CREATE FUNCTION regress_corr_try(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN EXECUTE q; RETURN 'ok';
EXCEPTION WHEN others THEN RETURN regexp_replace(sqlerrm, '-?[0-9]+', 'N', 'g'); END $$;

-- The statistics view leaves out the intervals in memory that are older than the newest stored
-- one; a stored interval a day ahead keeps the real runs of this test out of the numbers.
SELECT regress_corr_stat(1, 1, now() + interval '1 day', 1, 1, 0);

-- nothing to do without history
SELECT count(*) AS actions FROM pg_profiler_auto_correct();

-- the query of the first case: the sequential scan was the good plan, the planner prefers another
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM regress_corr_t WHERE k = 1;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT queryid AS qa, plan_id AS pa FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_corr_t WHERE k = %' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM regress_corr_t WHERE k = 2;
SELECT plan_id AS na FROM pg_profiler() WHERE queryid = :qa ORDER BY seq DESC LIMIT 1 \gset
SELECT :na <> :pa AS planner_prefers_something_else;
SELECT regress_corr_history(:qa, :pa, :na);
SELECT regress_corr_plan(:qa, :pa);

-- the regressed report sees it; a trial run only records a proposal
SELECT queryid = :qa AS this_query, round(baseline_avg_ms::numeric) AS good_ms, round(recent_avg_ms::numeric) AS bad_ms, plan_changed
  FROM pg_profiler_regressed_queries(now() - interval '30 minutes', now(), now() - interval '25 hours', now() - interval '30 minutes')
 WHERE queryid = :qa;
SELECT action, queryid = :qa AS this_query, detail LIKE 'mean 30.0 ms over 200 runs with plan(s) % against 10.0 ms over 400 runs with plan %' AS detail
  FROM pg_profiler_auto_correct(dry_run => true);
SELECT state, good_plan_id = :pa AS good, bad_plan_ids = ARRAY[:na]::bigint[] AS bad, round(good_avg_ms::numeric) AS good_ms, round(bad_avg_ms::numeric) AS bad_ms, forced_at IS NULL AS not_forced
  FROM regress_attempts;
SELECT count(*) AS forced FROM regress_forced;
-- a proposal counts for the cooldown, so it is not made again
SELECT count(*) AS actions FROM pg_profiler_auto_correct(dry_run => true);
DELETE FROM pg_profiler_hist_corrections WHERE state = 'proposed';

-- the real run forces the good plan
SELECT action, queryid = :qa AS this_query FROM pg_profiler_auto_correct();
SELECT state, forced_at IS NOT NULL AS forced_at, decided_at IS NULL AS open FROM regress_attempts;
SELECT plan_id = :pa AS expected, status, backend IN ('plan advice', 'pg_hint_plan') AS backend FROM regress_forced;
SELECT count(*) FROM regress_corr_t WHERE k = 3;
SELECT count(*) FROM regress_corr_t WHERE k = 4;
SELECT plan_id = :pa AS forced_plan FROM pg_profiler() WHERE queryid = :qa ORDER BY seq DESC LIMIT 1;
SELECT status, matched >= 2 AS matched, missed FROM regress_forced;
-- too early to tell: nothing happens
SELECT count(*) AS actions FROM pg_profiler_auto_correct();
-- later runs with the forced plan are faster: it is kept
SELECT regress_corr_after(:qa, :pa, 10);
SELECT action, queryid = :qa AS this_query, detail LIKE '40 runs of the forced plan took 10.0 ms on average against 30.0 ms before (3.0 times as fast)' AS detail
  FROM pg_profiler_auto_correct();
SELECT state, decided_at IS NOT NULL AS decided, after_calls, round(after_avg_ms::numeric) AS after_ms FROM regress_attempts;
SELECT count(*) AS forced FROM regress_forced;
SELECT count(*) AS actions FROM pg_profiler_auto_correct();

-- a second query that regressed: no automatic plan is forced while the limit is reached
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM regress_corr_t WHERE k = 1 AND id > 0;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT queryid AS qb, plan_id AS pb FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_corr_t WHERE k = % AND id > 0' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM regress_corr_t WHERE k = 2 AND id > 0;
SELECT plan_id AS nb FROM pg_profiler() WHERE queryid = :qb ORDER BY seq DESC LIMIT 1 \gset
SELECT regress_corr_history(:qb, :pb, :nb);
SELECT regress_corr_plan(:qb, :pb);
SET pg_profiler.correction_max_forced = 1;
SELECT action, queryid = :qb AS this_query, detail FROM pg_profiler_auto_correct();
RESET pg_profiler.correction_max_forced;
-- under the limit it is forced; its later runs are no faster than before, so it is taken away
SELECT action, queryid = :qb AS this_query FROM pg_profiler_auto_correct();
SELECT regress_corr_after(:qb, :pb, 29);
SELECT action, queryid = :qb AS this_query,
       detail LIKE '40 runs of the forced plan took 29.0 ms on average against 30.0 ms before (1.0 times as fast); at least 1.2 times was needed' AS detail
  FROM pg_profiler_auto_correct();
SELECT state, decided_at IS NOT NULL AS decided FROM regress_attempts WHERE queryid = :qb ORDER BY id;
SELECT count(*) FILTER (WHERE queryid = :qb) AS b_forced, count(*) FILTER (WHERE queryid = :qa) AS a_forced FROM regress_forced;
SELECT count(*) FROM regress_corr_t WHERE k = 5 AND id > 0;
SELECT plan_id = :nb AS natural_plan FROM pg_profiler() WHERE queryid = :qb ORDER BY seq DESC LIMIT 1;
-- it is not tried again before the cooldown has passed
SELECT count(*) AS actions FROM pg_profiler_auto_correct();

-- a forced plan that is not run often enough is taken away after the timeout
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM regress_corr_t WHERE k = 1 AND id >= 0;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT queryid AS qc, plan_id AS pc FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_corr_t WHERE k = % AND id >= 0' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM regress_corr_t WHERE k = 2 AND id >= 0;
SELECT plan_id AS nc FROM pg_profiler() WHERE queryid = :qc ORDER BY seq DESC LIMIT 1 \gset
SELECT regress_corr_history(:qc, :pc, :nc);
SELECT regress_corr_plan(:qc, :pc);
SELECT action, queryid = :qc AS this_query FROM pg_profiler_auto_correct();
-- (as if it had been forced 50 minutes ago, with a timeout of 30 minutes)
UPDATE pg_profiler_hist_corrections SET forced_at = now() - interval '50 minutes' WHERE queryid = :qc;
SET pg_profiler.correction_verify_timeout = 1800;
SELECT action, queryid = :qc AS this_query, detail LIKE 'only 0 runs of the forced plan in % s, too few to show that it helps' AS detail
  FROM pg_profiler_auto_correct();
RESET pg_profiler.correction_verify_timeout;
SELECT count(*) AS forced FROM regress_forced WHERE queryid = :qc;

-- a forced plan that somebody else removes is dropped from the watch list
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM regress_corr_t WHERE k = 1 AND id < 100000;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT queryid AS qe, plan_id AS pe FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_corr_t WHERE k = % AND id < 100000' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM regress_corr_t WHERE k = 2 AND id < 100000;
SELECT plan_id AS ne FROM pg_profiler() WHERE queryid = :qe ORDER BY seq DESC LIMIT 1 \gset
SELECT regress_corr_history(:qe, :pe, :ne);
SELECT regress_corr_plan(:qe, :pe);
SELECT action, queryid = :qe AS this_query FROM pg_profiler_auto_correct();
SELECT pg_profiler_unforce(:qe);
SELECT action, queryid = :qe AS this_query, detail FROM pg_profiler_auto_correct();

-- directions that the planner does not follow: the forced plan is given up and then taken away
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM regress_corr_t WHERE k = 1 AND id <= 100000;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT queryid AS qf, plan_id AS sf FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_corr_t WHERE k = % AND id <= 100000' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM regress_corr_t WHERE k = 2 AND id <= 100000;
SELECT plan_id AS nf FROM pg_profiler() WHERE queryid = :qf ORDER BY seq DESC LIMIT 1 \gset
SELECT regress_corr_history(:qf, 12345, :nf);
INSERT INTO pg_profiler_hist_plans
SELECT dbid, queryid, 12345, now(), now(), plan, format
  FROM pg_profiler_plans(1000) WHERE queryid = :qf AND plan_id = :sf AND format = 'json' AND plan IS NOT NULL LIMIT 1;
SET pg_profiler.force_max_misses = 2;
SELECT action, queryid = :qf AS this_query FROM pg_profiler_auto_correct();
SELECT count(*) FROM regress_corr_t WHERE k = 3 AND id <= 100000;
SELECT count(*) FROM regress_corr_t WHERE k = 4 AND id <= 100000;
SELECT status FROM regress_forced WHERE queryid = :qf;
SELECT action, queryid = :qf AS this_query, detail LIKE 'the planner could not produce plan 12345 (the last run had plan %)' AS detail
  FROM pg_profiler_auto_correct();
SELECT count(*) AS forced FROM regress_forced WHERE queryid = :qf;
RESET pg_profiler.force_max_misses;

-- a query of another database: the worker connects there to force and to take away the plan
SELECT current_database() AS maindb \gset
CREATE DATABASE regress_corr_other;
\c regress_corr_other
CREATE EXTENSION pg_profiler;
DO $$ BEGIN
  IF current_setting('server_version_num')::int < 190000 THEN
    CREATE EXTENSION IF NOT EXISTS pg_hint_plan;
  END IF;
END $$;
SET pg_profiler.track = 'top';
SET pg_profiler.plan_format = 'json';
SET max_parallel_workers_per_gather = 0;
CREATE TABLE regress_corr_o AS SELECT g AS id, g % 100 AS k FROM generate_series(1, 20000) g;
CREATE INDEX regress_corr_o_k ON regress_corr_o (k);
ANALYZE regress_corr_o;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM regress_corr_o WHERE k = 1;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT queryid AS qo, plan_id AS po FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_corr_o WHERE k = %' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM regress_corr_o WHERE k = 2;
SELECT plan_id AS no FROM pg_profiler() WHERE queryid = :qo ORDER BY seq DESC LIMIT 1 \gset
SELECT oid AS odb FROM pg_database WHERE datname = current_database() \gset
\c :maindb
SET pg_profiler.plan_format = 'json';
SET regress.dbid = :'odb';
SELECT regress_corr_history(:qo, :po, :no);
SELECT regress_corr_plan(:qo, :po);
SELECT action, queryid = :qo AS this_query FROM pg_profiler_auto_correct();
SELECT database, plan_id = :po AS expected, status FROM pg_profiler_forced() WHERE queryid = :qo;
\c regress_corr_other
SELECT count(*) FROM regress_corr_o WHERE k = 3;
SELECT plan_id = :po AS forced_plan FROM pg_profiler() WHERE queryid = :qo ORDER BY seq DESC LIMIT 1;
\c :maindb
SET regress.dbid = :'odb';
SELECT regress_corr_after(:qo, :po, 30);
SELECT action, queryid = :qo AS this_query FROM pg_profiler_auto_correct();
SELECT count(*) AS forced FROM pg_profiler_forced() WHERE queryid = :qo;
RESET regress.dbid;
\c regress_corr_other
SELECT count(*) FROM regress_corr_o WHERE k = 4;
SELECT plan_id = :no AS natural_plan FROM pg_profiler() WHERE queryid = :qo ORDER BY seq DESC LIMIT 1;
\c :maindb
DROP DATABASE regress_corr_other;
SET pg_profiler.plan_format = 'json';

-- a stored plan with nothing to force: the attempt fails and says why
SELECT regress_corr_history(424242, 7, 8);
INSERT INTO pg_profiler_hist_plans
SELECT oid, 424242, 7, now(), now(), '[{"Plan": {"Node Type": "Result"}}]', 'json' FROM pg_database WHERE datname = current_database();
SELECT action, queryid = 424242 AS this_query, detail FROM pg_profiler_auto_correct();
-- a plan stored as text is not a candidate
SELECT regress_corr_history(424243, 7, 8);
INSERT INTO pg_profiler_hist_plans
SELECT oid, 424243, 7, now(), now(), 'Seq Scan on t', 'text' FROM pg_database WHERE datname = current_database();
SELECT count(*) AS actions FROM pg_profiler_auto_correct();

-- the whole log, oldest first
SELECT queryid = :qa AS a, queryid = :qb AS b, queryid = :qc AS c, queryid = :qe AS e, queryid = :qf AS f, queryid IN (424242, 424243) AS synthetic,
       state, left(reason, 40) AS reason
  FROM regress_attempts ORDER BY id;

-- privileges: administrators run it, readers read the log
CREATE ROLE regress_corr_peon;
CREATE ROLE regress_corr_reader;
GRANT profiler_reader TO regress_corr_reader;
SET ROLE regress_corr_peon;
SELECT count(*) FROM pg_profiler_auto_correct();
SELECT count(*) FROM pg_profiler_correction_candidates();
SELECT count(*) FROM pg_profiler_corrections;
RESET ROLE;
SET ROLE regress_corr_reader;
SELECT count(*) > 0 AS can_read_the_log FROM pg_profiler_corrections;
SELECT count(*) FROM pg_profiler_auto_correct();
RESET ROLE;
DROP ROLE regress_corr_peon;
DROP ROLE regress_corr_reader;

-- admins record attempts when they run a round (a dry run records proposals)
SELECT has_table_privilege('profiler_admin', 'pg_profiler_hist_corrections', 'INSERT, UPDATE, DELETE') AS admin_writes_attempts;

-- clean up
SELECT pg_profiler_unforce(:qa);
SELECT count(*) AS forced FROM regress_forced;
DELETE FROM pg_profiler_hist_corrections;
DELETE FROM pg_profiler_hist_plans;
DELETE FROM pg_profiler_hist_stats;
DROP VIEW regress_attempts;
DROP VIEW regress_forced;
DROP FUNCTION regress_corr_try(text);
DROP FUNCTION regress_corr_after(bigint, bigint, float8);
DROP FUNCTION regress_corr_plan(bigint, bigint);
DROP FUNCTION regress_corr_history(bigint, bigint, bigint);
DROP FUNCTION regress_corr_stat(bigint, bigint, timestamptz, bigint, float8, float8);
DROP TABLE regress_corr_t;
DO $$ BEGIN
  IF current_setting('server_version_num')::int < 190000 THEN
    DROP EXTENSION pg_hint_plan;
  END IF;
END $$;
