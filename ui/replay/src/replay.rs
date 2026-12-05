//! Running the sessions of a trace against a target server and comparing the result with the
//! trace.

use crate::trace::{Session, Skip};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use tokio_postgres::NoTls;

#[derive(Clone)]
pub struct Options {
    pub target: tokio_postgres::Config,
    /// 1 = the pace of the trace, 2 = twice as fast, 0 = as fast as possible.
    pub speed: f64,
    /// Connect each session to its own database (by name) instead of the target's.
    pub databases: bool,
    /// `SET ROLE` to each session's user.
    pub set_role: bool,
    pub read_only: bool,
    pub application_name: String,
}

/// What happened to one statement.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub session: usize,
    pub seq: i64,
    pub queryid: String,
    pub query: String,
    pub original_ms: f64,
    pub original_sqlstate: Option<String>,
    pub result: Ran,
    /// How far behind its time in the trace the statement started.
    pub lag_ms: f64,
}

#[derive(Clone, Debug)]
pub enum Ran {
    Ok(f64),
    Failed { ms: f64, sqlstate: String, message: String },
    Skipped(Skip),
    /// The session could not be set up (connection, SET ROLE).
    NoSession(String),
}

fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn db_error(e: &tokio_postgres::Error) -> (String, String) {
    match e.as_db_error() {
        Some(d) => (d.code().code().to_string(), d.message().to_string()),
        None => ("08000".to_string(), e.to_string()),
    }
}

/// When a statement is due: its offset in the trace, scaled by the speed.
fn due(start: Instant, t0_us: i64, at_us: i64, speed: f64) -> Instant {
    if speed <= 0.0 {
        return start;
    }
    let offset_us = ((at_us - t0_us).max(0) as f64 / speed) as u64;
    start + Duration::from_micros(offset_us)
}

async fn run_session(idx: usize, s: Session, o: Options, start: Instant, t0_us: i64) -> Vec<Outcome> {
    let mut out = Vec::with_capacity(s.items.len());
    let outcome = |item: &crate::trace::Item, result: Ran, lag_ms: f64| Outcome {
        session: idx,
        seq: item.stmt.seq,
        queryid: item.stmt.queryid.clone(),
        query: item.stmt.query.clone().unwrap_or_default(),
        original_ms: item.stmt.exec_time_ms,
        original_sqlstate: item.stmt.sqlstate.clone(),
        result,
        lag_ms,
    };
    tokio::time::sleep_until(due(start, t0_us, s.first_us(), o.speed).into()).await;

    let mut cfg = o.target.clone();
    cfg.application_name(&o.application_name);
    if o.databases {
        if let Some(d) = &s.datname {
            cfg.dbname(d);
        }
    }
    if o.read_only {
        cfg.options("-c default_transaction_read_only=on");
    }
    let client = match cfg.connect(NoTls).await {
        Ok((client, conn)) => {
            tokio::spawn(async move {
                let _ = conn.await;
            });
            Ok(client)
        }
        Err(e) => Err(format!("could not connect: {}", db_error(&e).1)),
    };
    let client = match client {
        Ok(c) if o.set_role => match &s.username {
            Some(u) => match c.batch_execute(&format!("SET ROLE {}", quote_ident(u))).await {
                Ok(()) => Ok(c),
                Err(e) => Err(format!("SET ROLE {u} failed: {}", db_error(&e).1)),
            },
            None => Ok(c),
        },
        other => other,
    };
    let client = match client {
        Ok(c) => c,
        Err(why) => {
            for item in &s.items {
                let r = match item.sql {
                    Err(skip) => Ran::Skipped(skip),
                    Ok(_) => Ran::NoSession(why.clone()),
                };
                out.push(outcome(item, r, 0.0));
            }
            return out;
        }
    };

    for item in &s.items {
        let sql = match &item.sql {
            Ok(sql) => sql,
            Err(skip) => {
                out.push(outcome(item, Ran::Skipped(*skip), 0.0));
                continue;
            }
        };
        let at = due(start, t0_us, item.stmt.start_us, o.speed);
        tokio::time::sleep_until(at.into()).await;
        let began = Instant::now();
        let lag_ms = began.saturating_duration_since(at).as_secs_f64() * 1000.0;
        let r = client.batch_execute(sql).await;
        let ms = began.elapsed().as_secs_f64() * 1000.0;
        let result = match r {
            Ok(()) => Ran::Ok(ms),
            Err(e) => {
                let (sqlstate, message) = db_error(&e);
                Ran::Failed { ms, sqlstate, message }
            }
        };
        out.push(outcome(item, result, lag_ms));
    }
    out
}

/// Replay every session, each on its own connection, at the given speed.
pub async fn run(sessions: Vec<Session>, o: &Options) -> (Vec<Outcome>, Duration) {
    let t0_us = sessions.iter().map(Session::first_us).min().unwrap_or(0);
    // a moment to start the sessions before the first statement is due
    let start = Instant::now() + Duration::from_millis(200);
    let mut handles = Vec::new();
    for (i, s) in sessions.into_iter().enumerate() {
        handles.push(tokio::spawn(run_session(i, s, o.clone(), start, t0_us)));
    }
    let mut all = Vec::new();
    for h in handles {
        if let Ok(v) = h.await {
            all.extend(v);
        }
    }
    let took = Instant::now().saturating_duration_since(start);
    all.sort_by_key(|o| o.seq);
    (all, took)
}

/// Statistics of the replay, written as text.
pub fn summary(outcomes: &[Outcome], took: Duration, trace_span_ms: f64, speed: f64) -> String {
    let mut s = String::new();
    let ran: Vec<&Outcome> = outcomes.iter().filter(|o| matches!(o.result, Ran::Ok(_) | Ran::Failed { .. })).collect();
    let ok = ran.iter().filter(|o| matches!(o.result, Ran::Ok(_))).count();
    let failed_as_before = ran
        .iter()
        .filter(|o| matches!(&o.result, Ran::Failed { sqlstate, .. } if o.original_sqlstate.as_deref() == Some(sqlstate.as_str())))
        .count();
    let failed_new = ran.len() - ok - failed_as_before;
    let ok_now_failed_before = ran
        .iter()
        .filter(|o| matches!(o.result, Ran::Ok(_)) && o.original_sqlstate.is_some())
        .count();
    s.push_str(&format!(
        "ran {} statements: {ok} succeeded, {failed_as_before} failed as in the trace, {failed_new} failed only in the replay",
        ran.len()
    ));
    if ok_now_failed_before > 0 {
        s.push_str(&format!(" ({ok_now_failed_before} that failed in the trace succeeded)"));
    }
    s.push('\n');

    let mut skipped: BTreeMap<Skip, usize> = BTreeMap::new();
    let mut no_session: BTreeMap<String, usize> = BTreeMap::new();
    for o in outcomes {
        match &o.result {
            Ran::Skipped(k) => *skipped.entry(*k).or_default() += 1,
            Ran::NoSession(why) => *no_session.entry(why.clone()).or_default() += 1,
            _ => {}
        }
    }
    for (k, n) in &skipped {
        s.push_str(&format!("skipped {n}: {}\n", k.describe()));
    }
    for (why, n) in &no_session {
        s.push_str(&format!("not run {n}: {why}\n"));
    }

    let expected_ms = if speed > 0.0 { trace_span_ms / speed } else { 0.0 };
    let max_lag = ran.iter().map(|o| o.lag_ms).fold(0.0, f64::max);
    s.push_str(&format!(
        "took {:.1} s; the trace spans {:.1} s{}; at most {:.0} ms behind schedule\n",
        took.as_secs_f64(),
        trace_span_ms / 1000.0,
        if speed > 0.0 { format!(", {:.1} s at speed {speed}", expected_ms / 1000.0) } else { String::new() },
        max_lag
    ));

    let (orig_total, replay_total) = ran.iter().fold((0.0, 0.0), |(a, b), o| match o.result {
        Ran::Ok(ms) | Ran::Failed { ms, .. } => (a + o.original_ms, b + ms),
        _ => (a, b),
    });
    s.push_str(&format!(
        "statement time: {:.1} s in the trace, {:.1} s in the replay (as measured by the client)\n",
        orig_total / 1000.0,
        replay_total / 1000.0
    ));

    // statements that both runs completed, by query
    let mut by_query: BTreeMap<&str, (usize, f64, f64, &str)> = BTreeMap::new();
    for o in &ran {
        if let Ran::Ok(ms) = o.result {
            if o.original_sqlstate.is_none() {
                let e = by_query.entry(o.queryid.as_str()).or_insert((0, 0.0, 0.0, o.query.as_str()));
                e.0 += 1;
                e.1 += o.original_ms;
                e.2 += ms;
            }
        }
    }
    let mut slower: Vec<_> = by_query.iter().filter(|(_, v)| v.0 >= 3 && v.2 > v.1 * 1.5 && v.2 - v.1 > 10.0).collect();
    slower.sort_by(|a, b| (b.1 .2 - b.1 .1).total_cmp(&(a.1 .2 - a.1 .1)));
    if !slower.is_empty() {
        s.push_str("slower than in the trace (at least 3 runs, 1.5 times the time):\n");
        for (qid, (n, orig, rep, q)) in slower.iter().take(10) {
            let text: String = q.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(70).collect();
            s.push_str(&format!(
                "  {:>8.2} ms -> {:>8.2} ms avg, {n} runs, query {qid}: {text}\n",
                orig / *n as f64,
                rep / *n as f64
            ));
        }
    }

    let mut errors: BTreeMap<(String, String), usize> = BTreeMap::new();
    for o in &ran {
        if let Ran::Failed { sqlstate, message, .. } = &o.result {
            if o.original_sqlstate.as_deref() != Some(sqlstate.as_str()) {
                *errors.entry((sqlstate.clone(), message.clone())).or_default() += 1;
            }
        }
    }
    if !errors.is_empty() {
        let mut v: Vec<_> = errors.into_iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.1));
        s.push_str("errors only in the replay:\n");
        for ((code, msg), n) in v.iter().take(10) {
            let msg: String = msg.chars().take(100).collect();
            s.push_str(&format!("  {n:>6} x {code} {msg}\n"));
        }
    }
    s
}

/// One line of the `--report` file.
pub fn report_line(o: &Outcome) -> serde_json::Value {
    let (status, ms, sqlstate, error) = match &o.result {
        Ran::Ok(ms) => ("ok", Some(*ms), None, None),
        Ran::Failed { ms, sqlstate, message } => ("failed", Some(*ms), Some(sqlstate.clone()), Some(message.clone())),
        Ran::Skipped(k) => ("skipped", None, None, Some(k.describe().to_string())),
        Ran::NoSession(why) => ("not_run", None, None, Some(why.clone())),
    };
    serde_json::json!({
        "seq": o.seq, "session": o.session, "queryid": o.queryid, "status": status,
        "original_ms": o.original_ms, "original_sqlstate": o.original_sqlstate,
        "replay_ms": ms, "sqlstate": sqlstate, "error": error, "lag_ms": o.lag_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(seq: i64, qid: &str, orig: f64, orig_state: Option<&str>, result: Ran) -> Outcome {
        Outcome {
            session: 0,
            seq,
            queryid: qid.into(),
            query: "SELECT  1".into(),
            original_ms: orig,
            original_sqlstate: orig_state.map(str::to_string),
            result,
            lag_ms: 0.0,
        }
    }

    #[test]
    fn due_times_follow_the_speed() {
        let start = Instant::now();
        assert_eq!(due(start, 0, 2_000_000, 2.0), start + Duration::from_secs(1));
        assert_eq!(due(start, 0, 2_000_000, 0.0), start);
        assert_eq!(due(start, 5, 0, 1.0), start);
    }

    #[test]
    fn summary_counts_and_compares() {
        let fail = |code: &str| Ran::Failed { ms: 1.0, sqlstate: code.into(), message: "boom".into() };
        let v = vec![
            o(1, "a", 1.0, None, Ran::Ok(30.0)),
            o(2, "a", 1.0, None, Ran::Ok(30.0)),
            o(3, "a", 1.0, None, Ran::Ok(30.0)),
            o(4, "b", 1.0, Some("23505"), fail("23505")),
            o(5, "c", 1.0, None, fail("42P01")),
            o(6, "d", 1.0, None, Ran::Skipped(Skip::NoParams)),
            o(7, "e", 1.0, None, Ran::NoSession("could not connect: x".into())),
        ];
        let s = summary(&v, Duration::from_secs(2), 4000.0, 2.0);
        assert!(s.contains("ran 5 statements: 3 succeeded, 1 failed as in the trace, 1 failed only in the replay"), "{s}");
        assert!(s.contains("skipped 1: the parameters were not captured"), "{s}");
        assert!(s.contains("not run 1: could not connect: x"), "{s}");
        assert!(s.contains("2.0 s at speed 2"), "{s}");
        assert!(s.contains("query a: SELECT 1"), "{s}");
        assert!(s.contains("1 x 42P01 boom"), "{s}");
        assert_eq!(report_line(&v[5])["status"], "skipped");
    }
}
