-- plan forcing: keep a query on a stored plan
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
CREATE TABLE regress_force_t AS SELECT g AS id, g % 100 AS k FROM generate_series(1, 20000) g;
CREATE INDEX regress_force_k ON regress_force_t (k);
ANALYZE regress_force_t;

-- forced plans of this database only (a server that was used before may have others)
CREATE VIEW regress_forced AS SELECT * FROM pg_profiler_forced() WHERE database = current_database();

-- a helper that shows an error message without the numbers in it
CREATE FUNCTION regress_force_try(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN EXECUTE q; RETURN 'ok';
EXCEPTION WHEN others THEN RETURN regexp_replace(sqlerrm, '-?[0-9]+', 'N', 'g'); END $$;

-- the plan to keep is the sequential scan, which the planner does not choose by itself
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM regress_force_t WHERE k = 5;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT queryid AS qid, plan_id AS seqplan FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_force_t WHERE k = %' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM regress_force_t WHERE k = 6;
SELECT plan_id AS natural FROM pg_profiler()
 WHERE queryid = :qid ORDER BY seq DESC LIMIT 1 \gset
SELECT :natural <> :seqplan AS planner_prefers_something_else;
SELECT count(*) AS stored_json_plans FROM pg_profiler_plans() WHERE queryid = :qid AND plan_id = :seqplan AND format = 'json';

-- nothing is forced yet
SELECT count(*) AS forced FROM regress_forced;

-- force it: the same query, with other constants, now gets that plan
SELECT pg_profiler_force(:qid, :seqplan) IS NOT NULL AS forced;
SELECT status, backend IN ('plan advice', 'pg_hint_plan') AS backend, directions <> '' AS has_directions
  FROM regress_forced;
SELECT count(*) FROM regress_force_t WHERE k = 7;
SELECT count(*) FROM regress_force_t WHERE k = 8;
SELECT count(DISTINCT plan_id) AS plans, min(plan_id) = :seqplan AS the_forced_one
  FROM (SELECT plan_id FROM pg_profiler() WHERE queryid = :qid ORDER BY seq DESC LIMIT 2) s;
SELECT status, plan_id = :seqplan AS expected, applied >= 2 AS applied, matched >= 2 AS matched, missed,
       observed_plan_id = :seqplan AS observed, checked IS NOT NULL AS checked, reason
  FROM regress_forced;
SELECT count(*) AS listed_here, count(*) FILTER (WHERE database = current_database()) AS this_db FROM regress_forced;

-- no leaks into the session
SHOW enable_material;
SHOW enable_hashagg;

-- the kill switch
SET pg_profiler.apply_hints = off;
SELECT count(*) FROM regress_force_t WHERE k = 9;
SELECT plan_id = :natural AS natural_plan FROM pg_profiler() WHERE queryid = :qid ORDER BY seq DESC LIMIT 1;
RESET pg_profiler.apply_hints;

-- a prepared statement with a generic plan gets the forced plan once it is forced, and loses it again
SELECT pg_profiler_unforce(:qid);
SET plan_cache_mode = force_generic_plan;
PREPARE regress_force_p AS SELECT count(*) FROM regress_force_t WHERE k = 10;
EXECUTE regress_force_p;
SELECT plan_id = :natural AS natural_plan FROM pg_profiler() WHERE queryid = :qid ORDER BY seq DESC LIMIT 1;
SELECT pg_profiler_force(:qid, :seqplan) IS NOT NULL AS forced;
EXECUTE regress_force_p;
SELECT plan_id = :seqplan AS forced_plan FROM pg_profiler() WHERE queryid = :qid ORDER BY seq DESC LIMIT 1;
SELECT pg_profiler_unforce(:qid);
EXECUTE regress_force_p;
SELECT plan_id = :natural AS natural_plan FROM pg_profiler() WHERE queryid = :qid ORDER BY seq DESC LIMIT 1;
DEALLOCATE regress_force_p;
RESET plan_cache_mode;

-- directions that do not produce the plan: the forced plan is given up after pg_profiler.force_max_misses runs
SET pg_profiler.force_max_misses = 2;
SELECT pg_profiler_force_plan(:qid, 12345,
  '[{"Plan": {"Node Type": "Seq Scan", "Relation Name": "regress_force_t", "Alias": "regress_force_t"}}]') IS NOT NULL AS forced;
SELECT count(*) FROM regress_force_t WHERE k = 11;
SELECT status, missed, observed_plan_id = :seqplan AS saw_the_seq_plan, reason LIKE '%instead of 12345' AS has_reason FROM regress_forced;
SELECT count(*) FROM regress_force_t WHERE k = 12;
SELECT status, missed, applied, observed_plan_id = :seqplan AS saw_the_seq_plan, reason LIKE '%so the directions are no longer applied' AS has_reason FROM regress_forced;
SELECT count(*) FROM regress_force_t WHERE k = 13;
SELECT status, missed, applied FROM regress_forced;
RESET pg_profiler.force_max_misses;

-- forcing again starts afresh
SELECT pg_profiler_force(:qid, :seqplan) IS NOT NULL AS forced;
SELECT count(*) AS forced, min(status) AS status, min(matched) AS matched FROM regress_forced;

-- a join and an aggregate: join method and order, scans, and the aggregation switches
SELECT pg_profiler_unforce(:qid);
CREATE TABLE regress_force_a AS SELECT g AS id, g % 50 AS grp FROM generate_series(1, 5000) g;
CREATE TABLE regress_force_b AS SELECT g AS id, g % 5000 + 1 AS a_id FROM generate_series(1, 20000) g;
ALTER TABLE regress_force_a ADD PRIMARY KEY (id);
CREATE INDEX regress_force_b_a ON regress_force_b (a_id);
ANALYZE regress_force_a, regress_force_b;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT count(*) FROM regress_force_a a JOIN regress_force_b b ON b.a_id = a.id WHERE a.grp < 40;
RESET enable_hashjoin;
RESET enable_mergejoin;
SELECT queryid AS jqid, plan_id AS jplan FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_force_a a JOIN%' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM regress_force_a a JOIN regress_force_b b ON b.a_id = a.id WHERE a.grp < 41;
SELECT plan_id <> :jplan AS planner_prefers_something_else FROM pg_profiler() WHERE queryid = :jqid ORDER BY seq DESC LIMIT 1;
SELECT pg_profiler_force(:jqid, :jplan) IS NOT NULL AS forced;
SELECT count(*) FROM regress_force_a a JOIN regress_force_b b ON b.a_id = a.id WHERE a.grp < 42;
SELECT plan_id = :jplan AS forced_plan FROM pg_profiler() WHERE queryid = :jqid ORDER BY seq DESC LIMIT 1;
SELECT status FROM regress_forced;
SELECT pg_profiler_unforce(:jqid);

SET enable_hashagg = off;
SELECT count(*) FROM (SELECT a_id, count(*) AS n FROM regress_force_b GROUP BY a_id) s WHERE n > 3;
RESET enable_hashagg;
SELECT queryid AS gqid, plan_id AS gplan FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM (SELECT a_id, count(*) AS n FROM regress_force_b%' ORDER BY seq DESC LIMIT 1 \gset
SELECT count(*) FROM (SELECT a_id, count(*) AS n FROM regress_force_b GROUP BY a_id) s WHERE n > 4;
SELECT plan_id <> :gplan AS planner_prefers_something_else FROM pg_profiler() WHERE queryid = :gqid ORDER BY seq DESC LIMIT 1;
SELECT pg_profiler_force(:gqid, :gplan) IS NOT NULL AS forced;
SELECT count(*) FROM (SELECT a_id, count(*) AS n FROM regress_force_b GROUP BY a_id) s WHERE n > 5;
SELECT plan_id = :gplan AS forced_plan FROM pg_profiler() WHERE queryid = :gqid ORDER BY seq DESC LIMIT 1;
SELECT status FROM regress_forced;
SELECT pg_profiler_unforce(:gqid);
DROP TABLE regress_force_a, regress_force_b;

-- bad input
SELECT regress_force_try('SELECT pg_profiler_force(1, 2)');
SELECT regress_force_try('SELECT pg_profiler_force_plan(1, 2, ''Seq Scan on t'')');
SELECT regress_force_try('SELECT pg_profiler_force_plan(1, 2, ''[{"Other": 1}]'')');
SELECT regress_force_try('SELECT pg_profiler_force_plan(1, 2, ''[{"Plan": {"Node Type": "Result"}}]'')');

-- plans stored as text cannot be forced
SET pg_profiler.plan_format = 'text';
SELECT count(*) FROM regress_force_t WHERE id > 0 AND k = 14;
SELECT queryid AS tqid, plan_id AS tplan FROM pg_profiler()
 WHERE query LIKE 'SELECT count(*) FROM regress_force_t WHERE id > 0 AND k = %' ORDER BY seq DESC LIMIT 1 \gset
SELECT regress_force_try('SELECT pg_profiler_force(' || :tqid || ', ' || :tplan || ')');
RESET pg_profiler.plan_format;

-- only administrators force plans
CREATE ROLE regress_force_peon;
SET ROLE regress_force_peon;
SELECT pg_profiler_force(1, 2);
SELECT pg_profiler_force_plan(1, 2, '[]');
SELECT pg_profiler_unforce(1);
RESET ROLE;
DROP ROLE regress_force_peon;

-- removing
SELECT pg_profiler_unforce(:qid);
SELECT pg_profiler_unforce(:qid);
SELECT count(*) AS forced FROM regress_forced;
SELECT count(*) FROM regress_force_t WHERE k = 15;
SELECT plan_id = :natural AS natural_plan FROM pg_profiler() WHERE queryid = :qid ORDER BY seq DESC LIMIT 1;
DROP VIEW regress_forced;
DROP FUNCTION regress_force_try(text);
DROP TABLE regress_force_t;
DO $$ BEGIN
  IF current_setting('server_version_num')::int < 190000 THEN
    DROP EXTENSION pg_hint_plan;
  END IF;
END $$;
