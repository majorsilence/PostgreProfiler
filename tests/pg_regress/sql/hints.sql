-- query hints: planner settings applied to one query id
SET pg_profiler.track = 'top';
SET max_parallel_workers_per_gather = 0;
SELECT pg_profiler_reset();
CREATE TABLE regress_hint_t AS SELECT g AS id, g % 10 AS k FROM generate_series(1, 1000) g;
ANALYZE regress_hint_t;

-- the plan without a hint
SELECT count(*) FROM (SELECT k, count(*) AS regress_hint_q FROM regress_hint_t GROUP BY k) s;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT k, count(*) AS regress_hint_q FROM regress_hint_t GROUP BY k) s;
SELECT queryid AS qid FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM (SELECT k, count(*) AS regress_hint_q%'
 ORDER BY seq DESC LIMIT 1 \gset

-- set a hint: names are lower-cased, the stored form is returned
SELECT pg_profiler_hint_set(:qid, 'Enable_HashAgg = off, work_mem = ''8MB''');
SELECT database = current_database() AS this_db, hints, applied FROM pg_profiler_hints();
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT k, count(*) AS regress_hint_q FROM regress_hint_t GROUP BY k) s;
SELECT count(*) FROM (SELECT k, count(*) AS regress_hint_q FROM regress_hint_t GROUP BY k) s;

-- nothing leaks into the session, and other queries are unaffected (a query id
-- ignores constants and aliases, so the other query differs in structure)
SHOW enable_hashagg;
SHOW work_mem;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT k, count(*) FROM regress_hint_t WHERE id > 0 GROUP BY k) s;

-- the profiler sees two plan shapes for the one query id
SELECT count(DISTINCT plan_id) AS plans
  FROM pg_profiler() WHERE queryid = :qid AND plan_id <> 0 AND sqlstate IS NULL;
SELECT applied > 0 AS applied FROM pg_profiler_hints();

-- the kill switch
SET pg_profiler.apply_hints = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT k, count(*) AS regress_hint_q FROM regress_hint_t GROUP BY k) s;
RESET pg_profiler.apply_hints;

-- a prepared statement with a cached (generic) plan picks the hint up when it is set
-- (the set invalidates cached plans at commit) and drops it again when it is removed
SELECT pg_profiler_hint_remove(:qid);
SET plan_cache_mode = force_generic_plan;
PREPARE regress_hint_p AS SELECT count(*) FROM (SELECT k, count(*) AS regress_hint_q FROM regress_hint_t GROUP BY k) s;
EXECUTE regress_hint_p;
EXPLAIN (COSTS OFF) EXECUTE regress_hint_p;
SELECT pg_profiler_hint_set(:qid, 'enable_hashagg = off');
EXPLAIN (COSTS OFF) EXECUTE regress_hint_p;
SELECT pg_profiler_hint_remove(:qid);
EXPLAIN (COSTS OFF) EXECUTE regress_hint_p;
DEALLOCATE regress_hint_p;
RESET plan_cache_mode;
SELECT pg_profiler_hint_set(:qid, 'enable_hashagg = off');

-- replacing keeps one hint per query id
SELECT pg_profiler_hint_set(:qid, 'enable_sort = off');
SELECT count(*) AS hints, min(hints) AS hint FROM pg_profiler_hints();

-- bad input
SELECT pg_profiler_hint_set(:qid, 'shared_buffers = 1GB');
SELECT pg_profiler_hint_set(:qid, 'enable_hashagg = maybe');
SELECT pg_profiler_hint_set(:qid, 'no_such_switch = on');
SELECT pg_profiler_hint_set(:qid, 'enable_hashagg');
SELECT pg_profiler_hint_set(:qid, '');

-- an error while planning a hinted query leaves no setting behind
SET pg_profiler.track = 'all';
DO $$ BEGIN PERFORM 1 / 0 AS regress_hint_err; EXCEPTION WHEN division_by_zero THEN NULL; END $$;
SELECT queryid AS errqid FROM pg_profiler()
 WHERE query LIKE 'SELECT 1 / 0 AS regress_hint_err%' AND sqlstate IS NOT NULL
 ORDER BY seq DESC LIMIT 1 \gset
SELECT pg_profiler_hint_set(:errqid, 'enable_hashagg = off, work_mem = ''8MB''');
DO $$ BEGIN PERFORM 1 / 0 AS regress_hint_err; EXCEPTION WHEN division_by_zero THEN RAISE NOTICE 'planning failed as expected'; END $$;
SELECT applied > 0 AS applied FROM pg_profiler_hints() WHERE queryid = :errqid;
SHOW enable_hashagg;
SHOW work_mem;
SELECT pg_profiler_hint_remove(:errqid);
SET pg_profiler.track = 'top';

-- only administrators change hints
CREATE ROLE regress_hint_peon;
SET ROLE regress_hint_peon;
SELECT pg_profiler_hint_set(1, 'enable_seqscan = off');
SELECT pg_profiler_hint_remove(1);
RESET ROLE;
DROP ROLE regress_hint_peon;

-- removing
SELECT pg_profiler_hint_remove(:qid);
SELECT pg_profiler_hint_remove(:qid);
SELECT count(*) AS hints FROM pg_profiler_hints();
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT k, count(*) AS regress_hint_q FROM regress_hint_t GROUP BY k) s;
DROP TABLE regress_hint_t;
