//! Automatic plan correction: find a query whose plan changed for the worse, force the
//! plan that served it best before, check after a while that this helped, and take the
//! forced plan away again if it did not.
//!
//! The decision logic is here and has no database access, so that it can be tested
//! with plain numbers. [`pass`] runs one round against the history tables; the
//! archiver calls it every minute (when `pg_profiler.auto_correction` is not off) and
//! `pg_profiler_auto_correct()` runs it on request. Forcing and un-forcing run in a short
//! lived background worker connected to the database of the query ([`crate::corrector`]),
//! because the directions are built from that database's catalogs.

use crate::{corrector, force, gucs};
use pgrx::prelude::*;

/// Mean and spread of a set of run times, from the sums the statistics keep.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Moments {
    pub calls: f64,
    pub total_ms: f64,
    pub sumsq_ms2: f64,
}

impl Moments {
    pub fn mean(&self) -> f64 {
        if self.calls > 0.0 {
            self.total_ms / self.calls
        } else {
            0.0
        }
    }

    /// Sample variance.
    pub fn variance(&self) -> f64 {
        if self.calls < 2.0 {
            return 0.0;
        }
        ((self.sumsq_ms2 - self.calls * self.mean().powi(2)) / (self.calls - 1.0)).max(0.0)
    }
}

/// What the checks of a forced plan are based on.
#[derive(Copy, Clone, Debug)]
pub struct Params {
    /// Executions of the forced plan needed before a decision.
    pub verify_calls: i64,
    /// Seconds after which a forced plan that has not been run often enough is taken away.
    pub verify_timeout_s: i64,
    /// How much faster than before the forced plan has to be (the regressed mean divided
    /// by the new mean).
    pub min_gain: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Not enough executions yet.
    Wait,
    /// The forced plan helps; the reason says by how much.
    Keep(String),
    /// It did not help or could not be shown to; the reason says why.
    Revert(String),
}

/// Smallest z score (Welch) of the difference that counts as a real improvement.
const MIN_Z: f64 = 2.0;

fn ms(v: f64) -> String {
    if v >= 100.0 {
        format!("{v:.0} ms")
    } else if v >= 1.0 {
        format!("{v:.1} ms")
    } else {
        format!("{v:.3} ms")
    }
}

/// Compare the run times with the forced plan (`after`) with those of the regressed
/// plans it replaced (`bad`).
pub fn verdict(bad: &Moments, after: &Moments, elapsed_s: i64, p: &Params) -> Verdict {
    if after.calls < p.verify_calls as f64 {
        if elapsed_s >= p.verify_timeout_s {
            return Verdict::Revert(format!(
                "only {} runs of the forced plan in {} s, too few to show that it helps",
                after.calls as i64, elapsed_s
            ));
        }
        return Verdict::Wait;
    }
    let (m_bad, m_after) = (bad.mean(), after.mean());
    let gain = if m_after > 0.0 { m_bad / m_after } else { f64::INFINITY };
    let se2 = bad.variance() / bad.calls.max(1.0) + after.variance() / after.calls.max(1.0);
    let z = if se2 > 0.0 {
        (m_bad - m_after) / se2.sqrt()
    } else if m_bad > m_after {
        f64::INFINITY
    } else {
        0.0
    };
    let summary = format!(
        "{} runs of the forced plan took {} on average against {} before ({:.1} times as fast)",
        after.calls as i64,
        ms(m_after),
        ms(m_bad),
        gain
    );
    if gain >= p.min_gain && z >= MIN_Z {
        Verdict::Keep(summary)
    } else if gain >= p.min_gain {
        Verdict::Revert(format!("{summary}; the difference is within the noise"))
    } else {
        Verdict::Revert(format!("{summary}; at least {:.1} times was needed", p.min_gain))
    }
}

pub fn params() -> Params {
    Params {
        verify_calls: i64::from(gucs::CORRECTION_VERIFY_CALLS.get()),
        verify_timeout_s: i64::from(gucs::CORRECTION_VERIFY_TIMEOUT.get()),
        min_gain: gucs::CORRECTION_MIN_GAIN.get(),
    }
}

/// One thing a pass did or decided.
#[derive(Debug)]
pub struct Action {
    pub dbid: u32,
    pub queryid: i64,
    pub action: &'static str,
    pub detail: String,
}

fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Seconds as a SQL interval literal argument.
fn secs(n: i32) -> f64 {
    f64::from(n.max(0))
}

struct Open {
    id: i64,
    dbid: u32,
    queryid: i64,
    good_plan_id: i64,
    age_s: i64,
    bad: Moments,
}

struct Candidate {
    dbid: u32,
    queryid: i64,
    good_plan_id: i64,
    bad_plan_ids: Vec<i64>,
    good: Moments,
    bad: Moments,
    plan: String,
}

fn get_f(row: &pgrx::spi::SpiHeapTupleData, i: usize) -> f64 {
    row.get::<f64>(i).ok().flatten().unwrap_or(0.0)
}

fn open_attempts(schema: &str) -> Result<Vec<Open>, String> {
    let sql = format!(
        "SELECT id, dbid::oid::int8, queryid, good_plan_id, \
                extract(epoch FROM now() - forced_at)::int8, \
                bad_calls::float8, bad_total_ms, bad_sumsq_ms2 \
           FROM {s}.pg_profiler_hist_corrections WHERE state = 'forced' ORDER BY id",
        s = quote_ident(schema)
    );
    Spi::connect(|c| {
        let t = c.select(&sql, None, &[])?;
        let mut out = Vec::new();
        for r in t {
            out.push(Open {
                id: r.get::<i64>(1)?.unwrap_or(0),
                dbid: r.get::<i64>(2)?.unwrap_or(0) as u32,
                queryid: r.get::<i64>(3)?.unwrap_or(0),
                good_plan_id: r.get::<i64>(4)?.unwrap_or(0),
                age_s: r.get::<i64>(5)?.unwrap_or(0),
                bad: Moments { calls: get_f(&r, 6), total_ms: get_f(&r, 7), sumsq_ms2: get_f(&r, 8) },
            });
        }
        Ok::<_, pgrx::spi::Error>(out)
    })
    .map_err(|e| e.to_string())
}

/// Executions with the forced plan since the plan was forced. Only intervals that started
/// after that count, so runs before the change cannot be mistaken for runs after it.
fn after_moments(schema: &str, o: &Open) -> Result<Moments, String> {
    let sql = format!(
        "SELECT coalesce(sum(calls), 0)::float8, coalesce(sum(exec_total_ms), 0)::float8, \
                coalesce(sum(exec_sumsq_ms2), 0)::float8 \
           FROM {s}.pg_profiler_runtime_stats \
          WHERE dbid = $1 AND queryid = $2 AND plan_id = $3 \
            AND interval_start > (SELECT forced_at FROM {s}.pg_profiler_hist_corrections WHERE id = $4)",
        s = quote_ident(schema)
    );
    Spi::connect(|c| {
        let t = c.select(
            &sql,
            Some(1),
            &[
                pg_sys::Oid::from(o.dbid).into(),
                o.queryid.into(),
                o.good_plan_id.into(),
                o.id.into(),
            ],
        )?;
        let mut m = Moments::default();
        for r in t {
            m = Moments { calls: get_f(&r, 1), total_ms: get_f(&r, 2), sumsq_ms2: get_f(&r, 3) };
        }
        Ok::<_, pgrx::spi::Error>(m)
    })
    .map_err(|e| e.to_string())
}

fn candidates(schema: &str, limit: i32) -> Result<Vec<Candidate>, String> {
    let sql = format!(
        "SELECT dbid::oid::int8, queryid, good_plan_id, bad_plan_ids, \
                good_calls::float8, good_total_ms, good_sumsq_ms2, \
                bad_calls::float8, bad_total_ms, bad_sumsq_ms2, plan \
           FROM {s}.pg_profiler_correction_candidates(\
                  recent_from => now() - make_interval(secs => $1), \
                  baseline_from => now() - make_interval(secs => $1 + $2), \
                  baseline_to => now() - make_interval(secs => $1), \
                  min_calls => $3, min_ratio => $4, \
                  cooldown => make_interval(secs => $5), lim => $6)",
        s = quote_ident(schema)
    );
    Spi::connect(|c| {
        let t = c.select(
            &sql,
            None,
            &[
                secs(gucs::CORRECTION_WINDOW.get()).into(),
                secs(gucs::CORRECTION_BASELINE.get()).into(),
                i64::from(gucs::CORRECTION_MIN_CALLS.get()).into(),
                gucs::CORRECTION_MIN_RATIO.get().into(),
                secs(gucs::CORRECTION_COOLDOWN.get()).into(),
                limit.into(),
            ],
        )?;
        let mut out = Vec::new();
        for r in t {
            out.push(Candidate {
                dbid: r.get::<i64>(1)?.unwrap_or(0) as u32,
                queryid: r.get::<i64>(2)?.unwrap_or(0),
                good_plan_id: r.get::<i64>(3)?.unwrap_or(0),
                bad_plan_ids: r.get::<Vec<i64>>(4)?.unwrap_or_default(),
                good: Moments { calls: get_f(&r, 5), total_ms: get_f(&r, 6), sumsq_ms2: get_f(&r, 7) },
                bad: Moments { calls: get_f(&r, 8), total_ms: get_f(&r, 9), sumsq_ms2: get_f(&r, 10) },
                plan: r.get::<String>(11)?.unwrap_or_default(),
            });
        }
        Ok::<_, pgrx::spi::Error>(out)
    })
    .map_err(|e| e.to_string())
}

fn run(sql: &str, args: &[pgrx::datum::DatumWithOid]) -> Result<(), String> {
    Spi::run_with_args(sql, args).map_err(|e| e.to_string())
}

/// End an open attempt with a final state.
fn finish(schema: &str, id: i64, state: &str, after: Option<&Moments>, reason: &str) -> Result<(), String> {
    let sql = format!(
        "UPDATE {s}.pg_profiler_hist_corrections \
            SET state = $2, decided_at = now(), reason = $3, \
                after_calls = $4, after_total_ms = $5, after_sumsq_ms2 = $6 \
          WHERE id = $1",
        s = quote_ident(schema)
    );
    let a = after.copied();
    run(
        &sql,
        &[
            id.into(),
            state.into(),
            reason.into(),
            a.map(|m| m.calls as i64).into(),
            a.map(|m| m.total_ms).into(),
            a.map(|m| m.sumsq_ms2).into(),
        ],
    )
}

fn record(schema: &str, c: &Candidate, state: &str, reason: Option<&str>) -> Result<i64, String> {
    let sql = format!(
        "INSERT INTO {s}.pg_profiler_hist_corrections \
            (dbid, queryid, state, forced_at, good_plan_id, bad_plan_ids, \
             good_calls, good_total_ms, good_sumsq_ms2, bad_calls, bad_total_ms, bad_sumsq_ms2, reason) \
         VALUES ($1, $2, $3, CASE WHEN $3 = 'forced' THEN now() END, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
         RETURNING id",
        s = quote_ident(schema)
    );
    Spi::get_one_with_args::<i64>(
        &sql,
        &[
            pg_sys::Oid::from(c.dbid).into(),
            c.queryid.into(),
            state.into(),
            c.good_plan_id.into(),
            c.bad_plan_ids.clone().into(),
            (c.good.calls as i64).into(),
            c.good.total_ms.into(),
            c.good.sumsq_ms2.into(),
            (c.bad.calls as i64).into(),
            c.bad.total_ms.into(),
            c.bad.sumsq_ms2.into(),
            reason.into(),
        ],
    )
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "no id returned".to_string())
}

/// Settle the attempts that are being watched: keep a forced plan that helps, take away
/// one that does not, and forget one that somebody else has already removed.
fn verify(schema: &str, out: &mut Vec<Action>) -> Result<(), String> {
    let p = params();
    for o in open_attempts(schema)? {
        let mut act = |action: &'static str, detail: String| {
            out.push(Action { dbid: o.dbid, queryid: o.queryid, action, detail });
        };
        let forced = force::list().into_iter().find(|f| f.dbid == o.dbid && f.queryid == o.queryid);
        let Some(f) = forced else {
            let why = "the forced plan was removed by someone else";
            finish(schema, o.id, "cancelled", None, why)?;
            act("cancelled", why.to_string());
            continue;
        };
        if f.plan_id != o.good_plan_id {
            let why = format!("the query is forced to plan {} now, not the one this attempt set", f.plan_id);
            finish(schema, o.id, "cancelled", None, &why)?;
            act("cancelled", why);
            continue;
        }
        let after = after_moments(schema, &o)?;
        let v = if f.failed {
            Verdict::Revert(format!(
                "the planner could not produce plan {} (the last run had plan {})",
                o.good_plan_id, f.observed
            ))
        } else {
            verdict(&o.bad, &after, o.age_s, &p)
        };
        match v {
            Verdict::Wait => {}
            Verdict::Keep(why) => {
                finish(schema, o.id, "kept", Some(&after), &why)?;
                act("kept", why);
            }
            Verdict::Revert(why) => match corrector::unforce(schema, o.dbid, o.queryid) {
                Ok(_) => {
                    finish(schema, o.id, "reverted", Some(&after), &why)?;
                    act("reverted", why);
                }
                Err(e) => act("error", format!("could not take the forced plan away: {e}")),
            },
        }
    }
    Ok(())
}

/// Force the best earlier plan of the queries that regressed.
fn correct_new(schema: &str, dry_run: bool, out: &mut Vec<Action>) -> Result<(), String> {
    let max = gucs::CORRECTION_MAX_FORCED.get() as usize;
    let mut forced_now = force::list().len();
    for c in candidates(schema, 10)? {
        let mut act = |action: &'static str, detail: String| {
            out.push(Action { dbid: c.dbid, queryid: c.queryid, action, detail });
        };
        if force::list().iter().any(|f| f.dbid == c.dbid && f.queryid == c.queryid) {
            continue; // somebody has forced this query already
        }
        let summary = format!(
            "mean {} over {} runs with plan(s) {:?} against {} over {} runs with plan {}",
            ms(c.bad.mean()),
            c.bad.calls as i64,
            c.bad_plan_ids,
            ms(c.good.mean()),
            c.good.calls as i64,
            c.good_plan_id
        );
        if dry_run {
            record(schema, &c, "proposed", Some(&summary))?;
            act("proposed", summary);
            continue;
        }
        if forced_now >= max {
            act("skipped", format!("{max} plans are forced already (pg_profiler.correction_max_forced)"));
            break;
        }
        // The row goes first: a pass that dies half way leaves a record that the next pass
        // settles (as cancelled when no plan is forced), not a forced plan nobody watches.
        let id = record(schema, &c, "forced", Some(&summary))?;
        match corrector::force(schema, c.dbid, c.queryid, c.good_plan_id, &c.plan) {
            Ok(directions) => {
                forced_now += 1;
                act("forced", format!("{summary}; directions: {directions}"));
            }
            Err(e) => {
                finish(schema, id, "failed", None, &e)?;
                act("failed", e);
            }
        }
    }
    Ok(())
}

/// Settle the attempts under watch only (what is left to do when the correction is switched off).
pub fn settle(schema: &str) -> Result<Vec<Action>, String> {
    let mut out = Vec::new();
    verify(schema, &mut out)?;
    Ok(out)
}

/// One round: settle the attempts under watch, then look for new regressions.
/// With `dry_run` new regressions are only recorded as proposals.
pub fn pass(schema: &str, dry_run: bool) -> Result<Vec<Action>, String> {
    let mut out = Vec::new();
    verify(schema, &mut out)?;
    correct_new(schema, dry_run, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(calls: f64, mean: f64, sd: f64) -> Moments {
        Moments { calls, total_ms: calls * mean, sumsq_ms2: calls * (mean * mean) + (calls - 1.0) * sd * sd }
    }

    const P: Params = Params { verify_calls: 20, verify_timeout_s: 3600, min_gain: 1.2 };

    #[test]
    fn moments_give_mean_and_spread() {
        let x = m(50.0, 10.0, 2.0);
        assert!((x.mean() - 10.0).abs() < 1e-9);
        assert!((x.variance() - 4.0).abs() < 1e-6);
        assert_eq!(Moments::default().mean(), 0.0);
        assert_eq!(m(1.0, 5.0, 0.0).variance(), 0.0);
    }

    #[test]
    fn waits_for_enough_runs() {
        assert_eq!(verdict(&m(100.0, 30.0, 3.0), &m(5.0, 10.0, 1.0), 60, &P), Verdict::Wait);
    }

    #[test]
    fn gives_up_when_it_stays_quiet() {
        let v = verdict(&m(100.0, 30.0, 3.0), &m(5.0, 10.0, 1.0), 4000, &P);
        assert!(matches!(v, Verdict::Revert(ref r) if r.contains("too few")), "{v:?}");
    }

    #[test]
    fn keeps_a_plan_that_is_clearly_faster() {
        let v = verdict(&m(100.0, 30.0, 3.0), &m(40.0, 10.0, 1.0), 600, &P);
        assert!(matches!(v, Verdict::Keep(ref r) if r.contains("3.0 times as fast")), "{v:?}");
    }

    #[test]
    fn reverts_a_plan_that_did_not_help() {
        let v = verdict(&m(100.0, 30.0, 3.0), &m(40.0, 29.0, 3.0), 600, &P);
        assert!(matches!(v, Verdict::Revert(ref r) if r.contains("at least 1.2")), "{v:?}");
        // slower than before
        let v = verdict(&m(100.0, 30.0, 3.0), &m(40.0, 45.0, 3.0), 600, &P);
        assert!(matches!(v, Verdict::Revert(_)), "{v:?}");
    }

    #[test]
    fn reverts_a_gain_that_is_only_noise() {
        // 30 % faster on paper, but both means are very uncertain
        let v = verdict(&m(25.0, 30.0, 80.0), &m(25.0, 21.0, 80.0), 600, &P);
        assert!(matches!(v, Verdict::Revert(ref r) if r.contains("noise")), "{v:?}");
    }

    #[test]
    fn identical_run_times_still_decide() {
        let v = verdict(&m(100.0, 30.0, 0.0), &m(40.0, 10.0, 0.0), 600, &P);
        assert!(matches!(v, Verdict::Keep(_)), "{v:?}");
        let v = verdict(&m(100.0, 10.0, 0.0), &m(40.0, 10.0, 0.0), 600, &P);
        assert!(matches!(v, Verdict::Revert(_)), "{v:?}");
    }

    #[test]
    fn times_are_written_readably() {
        assert_eq!(ms(250.4), "250 ms");
        assert_eq!(ms(12.34), "12.3 ms");
        assert_eq!(ms(0.1234), "0.123 ms");
    }
}
