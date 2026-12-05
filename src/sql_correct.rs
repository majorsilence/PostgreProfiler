//! SQL surface of the automatic plan correction: the attempts table and its view, the query
//! that finds candidates, and `pg_profiler_auto_correct()` to run a round on request.

use crate::{correct, ring};
use pgrx::prelude::*;

/// Schema that holds the extension in this database.
pub fn extension_schema() -> Option<String> {
    Spi::get_one::<String>(
        "SELECT n.nspname::text FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace \
         WHERE e.extname = 'pg_profiler'",
    )
    .ok()
    .flatten()
}

/// Run one round of automatic plan correction now, in this session: settle the forced plans
/// that are being watched (keep the ones that help, take away the others), then look for
/// queries that have become slower since their plan changed and force the best plan they had
/// before. With `dry_run` the new regressions are only recorded as proposals. Works on the
/// history of the database it is run in, which is the archive database (see
/// `pg_profiler.archive_database`); `pg_profiler.auto_correction` is for the background version.
#[pg_extern(name = "pg_profiler_auto_correct")]
fn pg_profiler_auto_correct_rows(
    dry_run: default!(bool, false),
) -> TableIterator<
    'static,
    (name!(dbid, pg_sys::Oid), name!(queryid, i64), name!(action, String), name!(detail, String)),
> {
    ring::ensure_ready();
    let schema = extension_schema().unwrap_or_else(|| error!("pg_profiler is not installed in this database"));
    let actions = correct::pass(&schema, dry_run).unwrap_or_else(|e| error!("{e}"));
    TableIterator::new(
        actions
            .into_iter()
            .map(|a| (pg_sys::Oid::from(a.dbid), a.queryid, a.action.to_string(), a.detail)),
    )
}

extension_sql!(
    r#"
-- Every attempt to correct a query: what was seen, what was done and how it ended.
-- state: proposed (report mode), forced (being watched), kept (it helped), reverted (it did not),
-- failed (the plan could not be forced), cancelled (somebody else removed or replaced the forced plan).
CREATE TABLE pg_profiler_hist_corrections (
    id              bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    dbid            oid         NOT NULL,
    queryid         bigint      NOT NULL,
    state           text        NOT NULL
                    CHECK (state IN ('proposed', 'forced', 'kept', 'reverted', 'failed', 'cancelled')),
    created         timestamptz NOT NULL DEFAULT now(),
    forced_at       timestamptz,
    decided_at      timestamptz,
    good_plan_id    bigint      NOT NULL,
    bad_plan_ids    bigint[]    NOT NULL,
    good_calls      bigint      NOT NULL,
    good_total_ms   float8      NOT NULL,
    good_sumsq_ms2  float8      NOT NULL,
    bad_calls       bigint      NOT NULL,
    bad_total_ms    float8      NOT NULL,
    bad_sumsq_ms2   float8      NOT NULL,
    after_calls     bigint,
    after_total_ms  float8,
    after_sumsq_ms2 float8,
    reason          text
);
CREATE INDEX pg_profiler_hist_corrections_query ON pg_profiler_hist_corrections (dbid, queryid, created DESC);

CREATE VIEW pg_profiler_corrections AS
    SELECT c.id, c.dbid, c.queryid, q.query, c.state, c.created, c.forced_at, c.decided_at,
           c.good_plan_id, c.bad_plan_ids,
           c.good_calls, c.good_total_ms / NULLIF(c.good_calls, 0) AS good_avg_ms,
           c.bad_calls, c.bad_total_ms / NULLIF(c.bad_calls, 0) AS bad_avg_ms,
           c.after_calls, c.after_total_ms / NULLIF(c.after_calls, 0) AS after_avg_ms,
           c.reason
      FROM pg_profiler_hist_corrections c
      LEFT JOIN pg_profiler_queries q ON q.dbid = c.dbid AND q.queryid = c.queryid;

-- Queries that regressed and for which a better plan is known: in the recent window the runs
-- with other plans were slower than the best plan of the baseline window (at least min_ratio
-- times, and Welch's t at least 3), that plan made at most a tenth of the recent runs, and it
-- is stored as JSON. Queries that are being corrected, were corrected, or had a correction taken away
-- or fail within the cooldown are left out. The plan text is only for profiler_admin.
CREATE FUNCTION pg_profiler_correction_candidates(
    recent_from timestamptz DEFAULT now() - interval '30 minutes',
    recent_to timestamptz DEFAULT now(),
    baseline_from timestamptz DEFAULT now() - interval '25 hours',
    baseline_to timestamptz DEFAULT now() - interval '30 minutes',
    min_calls bigint DEFAULT 20,
    min_ratio float8 DEFAULT 2.0,
    cooldown interval DEFAULT interval '6 hours',
    lim int DEFAULT 10)
RETURNS TABLE (
    dbid oid, queryid bigint, good_plan_id bigint, bad_plan_ids bigint[],
    good_calls bigint, good_total_ms float8, good_sumsq_ms2 float8,
    bad_calls bigint, bad_total_ms float8, bad_sumsq_ms2 float8, plan text)
LANGUAGE sql STABLE
SET search_path FROM CURRENT
AS $$
    WITH w AS (
        SELECT r.dbid, r.queryid, r.plan_id,
               (r.interval_start >= recent_from AND r.interval_start < recent_to) AS is_recent,
               sum(r.calls) AS calls, sum(r.exec_total_ms) AS t, sum(r.exec_sumsq_ms2) AS s
          FROM pg_profiler_runtime_stats r
         WHERE r.plan_id <> 0 AND r.calls > 0
           AND ((r.interval_start >= recent_from AND r.interval_start < recent_to)
             OR (r.interval_start >= baseline_from AND r.interval_start < baseline_to))
         GROUP BY r.dbid, r.queryid, r.plan_id,
                  (r.interval_start >= recent_from AND r.interval_start < recent_to)
    ), good AS (
        SELECT DISTINCT ON (w.dbid, w.queryid) w.dbid, w.queryid, w.plan_id,
               w.calls AS n, w.t, w.s, w.t / w.calls AS mean
          FROM w WHERE NOT w.is_recent AND w.calls >= min_calls
         ORDER BY w.dbid, w.queryid, w.t / w.calls, w.plan_id
    ), rec AS (
        -- the recent runs with other plans, and how often the good plan still ran
        SELECT g.dbid, g.queryid,
               sum(w.calls) FILTER (WHERE w.plan_id <> g.plan_id) AS n,
               sum(w.t) FILTER (WHERE w.plan_id <> g.plan_id) AS t,
               sum(w.s) FILTER (WHERE w.plan_id <> g.plan_id) AS s,
               coalesce(sum(w.calls) FILTER (WHERE w.plan_id = g.plan_id), 0) AS good_n,
               array_agg(w.plan_id ORDER BY w.plan_id) FILTER (WHERE w.plan_id <> g.plan_id) AS plans
          FROM good g JOIN w ON w.dbid = g.dbid AND w.queryid = g.queryid AND w.is_recent
         GROUP BY g.dbid, g.queryid
    ), cand AS (
        SELECT g.dbid, g.queryid, g.plan_id, g.n AS gn, g.t AS gt, g.s AS gs, g.mean AS gmean,
               rec.n AS rn, rec.t AS rt, rec.s AS rs, rec.t / rec.n AS rmean, rec.plans,
               greatest((g.s - g.n * g.mean ^ 2) / NULLIF(g.n - 1, 0), 0) AS gvar,
               greatest((rec.s - rec.n * (rec.t / rec.n) ^ 2) / NULLIF(rec.n - 1, 0), 0) AS rvar
          FROM good g JOIN rec ON rec.dbid = g.dbid AND rec.queryid = g.queryid
         WHERE rec.n >= min_calls AND rec.good_n * 9 <= rec.n
    ), scored AS (
        SELECT c.*, CASE WHEN c.gvar / c.gn + c.rvar / c.rn > 0
                         THEN (c.rmean - c.gmean) / sqrt(c.gvar / c.gn + c.rvar / c.rn)
                         WHEN c.rmean > c.gmean THEN 'Infinity'::float8
                         ELSE 0 END AS z
          FROM cand c
    )
    SELECT s.dbid, s.queryid, s.plan_id, s.plans, s.gn::bigint, s.gt, s.gs, s.rn::bigint, s.rt, s.rs, p.plan
      FROM scored s
      JOIN pg_profiler_hist_plans p
        ON p.dbid = s.dbid AND p.queryid = s.queryid AND p.plan_id = s.plan_id AND p.format = 'json'
     WHERE s.rmean >= min_ratio * s.gmean AND s.z >= 3
       AND NOT EXISTS (SELECT 1 FROM pg_profiler_hist_corrections h
                        WHERE h.dbid = s.dbid AND h.queryid = s.queryid
                          AND (h.state IN ('forced', 'kept') OR h.created > now() - cooldown))
     ORDER BY (s.rmean - s.gmean) * s.rn DESC, s.queryid
     LIMIT lim
$$;

GRANT SELECT ON pg_profiler_hist_corrections, pg_profiler_corrections TO profiler_reader;
-- pg_profiler_auto_correct() runs as its caller and records its attempts (also the proposals
-- of a dry run); the purge removes old ones.
GRANT INSERT, UPDATE, DELETE ON pg_profiler_hist_corrections TO profiler_admin;
REVOKE ALL ON FUNCTION pg_profiler_correction_candidates(
    timestamptz, timestamptz, timestamptz, timestamptz, bigint, float8, interval, int) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION pg_profiler_correction_candidates(
    timestamptz, timestamptz, timestamptz, timestamptz, bigint, float8, interval, int) TO profiler_admin;
REVOKE ALL ON FUNCTION pg_profiler_auto_correct(bool) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION pg_profiler_auto_correct(bool) TO profiler_admin;
"#,
    name = "corrections",
    requires = ["reports", pg_profiler_auto_correct_rows]
);
