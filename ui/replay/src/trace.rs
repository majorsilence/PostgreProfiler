//! Loading a trace: from a file the web UI exported (JSON lines) or from the trace tables of a
//! database, and turning it into sessions of statements to replay.

use crate::sql;
use serde_json::Value;
use std::collections::BTreeMap;

/// A statement of the trace, as far as a replay needs it.
#[derive(Clone, Debug)]
pub struct Statement {
    pub seq: i64,
    pub pid: i32,
    /// Microseconds since the Unix epoch.
    pub start_us: i64,
    pub query: Option<String>,
    pub params: Option<String>,
    pub nesting: i32,
    pub exec_time_ms: f64,
    pub sqlstate: Option<String>,
    pub username: Option<String>,
    pub datname: Option<String>,
    pub queryid: String,
}

/// A login or logout, which tells sessions with the same process id apart.
#[derive(Clone, Debug)]
pub struct Event {
    pub pid: i32,
    pub ts_us: i64,
    pub kind: String,
}

#[derive(Clone, Debug, Default)]
pub struct Trace {
    pub name: String,
    pub max_query_len: Option<i64>,
    pub max_param_len: Option<i64>,
    pub statements: Vec<Statement>,
    pub events: Vec<Event>,
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parse a timestamp as PostgreSQL writes it in JSON (`2026-01-01T10:00:00.123456+02:00`, also
/// with a space instead of `T`, `Z`, or an offset of only hours) into microseconds since the epoch.
pub fn parse_timestamp(s: &str) -> Result<i64, String> {
    let err = || format!("not a timestamp: {s}");
    let b = s.as_bytes();
    if b.len() < 19 {
        return Err(err());
    }
    let num = |a: usize, z: usize| s.get(a..z).and_then(|x| x.parse::<i64>().ok()).ok_or_else(err);
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') || b[13] != b':' || b[16] != b':' {
        return Err(err());
    }
    let mut i = 19;
    let mut micros = 0i64;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let frac = &s[start..i];
        let digits: String = frac.chars().chain(std::iter::repeat('0')).take(6).collect();
        micros = digits.parse().map_err(|_| err())?;
    }
    let offset_s = match b.get(i) {
        None | Some(b'Z') => 0,
        Some(b'+') | Some(b'-') => {
            let sign = if b[i] == b'-' { -1 } else { 1 };
            let rest = &s[i + 1..];
            let (oh, om) = match rest.len() {
                2 => (rest.parse::<i64>().map_err(|_| err())?, 0),
                5 => (num(i + 1, i + 3)?, num(i + 4, i + 6)?),
                4 => (num(i + 1, i + 3)?, num(i + 3, i + 5)?),
                _ => return Err(err()),
            };
            sign * (oh * 3600 + om * 60)
        }
        _ => return Err(err()),
    };
    let secs = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + sec - offset_s;
    Ok(secs * 1_000_000 + micros)
}

fn text(v: &Value, k: &str) -> Option<String> {
    match v.get(k) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn int(v: &Value, k: &str) -> Option<i64> {
    match v.get(k) {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

/// Read a trace file: a `trace` line, then `statement` and `event` lines.
pub fn from_lines(content: &str) -> Result<Trace, String> {
    let mut t = Trace::default();
    let mut header = false;
    for (n, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(line).map_err(|e| format!("line {}: not JSON: {e}", n + 1))?;
        match v.get("type").and_then(Value::as_str) {
            Some("trace") if !header => {
                header = true;
                t.name = text(&v, "name").unwrap_or_default();
                t.max_query_len = int(&v, "max_query_len");
                t.max_param_len = int(&v, "max_param_len");
            }
            Some(_) if !header => return Err("this is not a pg_profiler trace file (no trace line first)".into()),
            Some("statement") => {
                let start = text(&v, "start_time").ok_or_else(|| format!("line {}: no start_time", n + 1))?;
                t.statements.push(Statement {
                    seq: int(&v, "seq").ok_or_else(|| format!("line {}: no seq", n + 1))?,
                    pid: int(&v, "pid").unwrap_or(0) as i32,
                    start_us: parse_timestamp(&start).map_err(|e| format!("line {}: {e}", n + 1))?,
                    query: text(&v, "query"),
                    params: text(&v, "params"),
                    nesting: int(&v, "nesting").unwrap_or(0) as i32,
                    exec_time_ms: v.get("exec_time_ms").and_then(Value::as_f64).unwrap_or(0.0),
                    sqlstate: text(&v, "sqlstate"),
                    username: text(&v, "username"),
                    datname: text(&v, "datname"),
                    queryid: text(&v, "queryid").unwrap_or_default(),
                });
            }
            Some("event") => {
                if let (Some(pid), Some(ts), Some(kind)) = (int(&v, "pid"), text(&v, "ts"), text(&v, "kind")) {
                    if let Ok(ts_us) = parse_timestamp(&ts) {
                        t.events.push(Event { pid: pid as i32, ts_us, kind });
                    }
                }
            }
            Some("trace") => return Err("the file holds more than one trace".into()),
            _ => return Err(format!("line {}: unknown line type", n + 1)),
        }
    }
    if !header {
        return Err("the file is empty".into());
    }
    t.statements.sort_by_key(|s| s.seq);
    Ok(t)
}

/// Read a saved trace (by id or name) from the trace tables of a database.
pub async fn from_database(client: &tokio_postgres::Client, which: &str) -> Result<Trace, String> {
    let e = |e: tokio_postgres::Error| e.as_db_error().map_or_else(|| e.to_string(), |d| d.message().to_string());
    let row = client
        .query_opt(
            "SELECT id, name, max_query_len::int8, max_param_len::int8, state FROM pg_profiler_traces \
              WHERE id::text = $1 OR name = $1 ORDER BY (id::text = $1) DESC LIMIT 1",
            &[&which],
        )
        .await
        .map_err(e)?
        .ok_or_else(|| format!("there is no trace \"{which}\""))?;
    let id: i64 = row.get(0);
    let state: String = row.get(4);
    if state == "recording" {
        eprintln!("note: trace {id} is still being recorded; replaying what it holds now");
    }
    let mut t = Trace { name: row.get(1), max_query_len: row.get(2), max_param_len: row.get(3), ..Default::default() };
    for r in client
        .query(
            "SELECT seq, pid, (extract(epoch FROM start_time) * 1000000)::int8, query, params, nesting, exec_time_ms, \
                    sqlstate, username, datname, queryid::text \
               FROM pg_profiler_trace_statements WHERE trace_id = $1 AND start_time IS NOT NULL ORDER BY seq",
            &[&id],
        )
        .await
        .map_err(e)?
    {
        t.statements.push(Statement {
            seq: r.get(0),
            pid: r.get::<_, Option<i32>>(1).unwrap_or(0),
            start_us: r.get(2),
            query: r.get(3),
            params: r.get(4),
            nesting: r.get::<_, Option<i32>>(5).unwrap_or(0),
            exec_time_ms: r.get::<_, Option<f64>>(6).unwrap_or(0.0),
            sqlstate: r.get(7),
            username: r.get(8),
            datname: r.get(9),
            queryid: r.get::<_, Option<String>>(10).unwrap_or_default(),
        });
    }
    for r in client
        .query(
            "SELECT pid, (extract(epoch FROM ts) * 1000000)::int8, kind FROM pg_profiler_trace_events \
              WHERE trace_id = $1 AND kind IN ('login', 'logout') AND ts IS NOT NULL AND pid IS NOT NULL",
            &[&id],
        )
        .await
        .map_err(e)?
    {
        t.events.push(Event { pid: r.get(0), ts_us: r.get(1), kind: r.get(2) });
    }
    Ok(t)
}

/// Why a statement is not replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Skip {
    Masked,
    TextClipped,
    NoParams,
    ParamsClipped,
    BadParams,
    ClientCopy,
    NotReading,
}

impl Skip {
    pub fn describe(self) -> &'static str {
        match self {
            Skip::Masked => "the text was not visible to the role that captured it",
            Skip::TextClipped => "the text was clipped (raise pg_profiler.max_query_len)",
            Skip::NoParams => "the parameters were not captured (pg_profiler.capture_params)",
            Skip::ParamsClipped => "the parameters were clipped (raise pg_profiler.max_param_len)",
            Skip::BadParams => "the parameters could not be read",
            Skip::ClientCopy => "COPY to or from the client",
            Skip::NotReading => "it writes (--read-only)",
        }
    }
}

/// A statement ready to run: its text with the parameters put in.
#[derive(Clone, Debug)]
pub struct Item {
    pub stmt: Statement,
    pub sql: Result<String, Skip>,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub username: Option<String>,
    pub datname: Option<String>,
    pub items: Vec<Item>,
}

impl Session {
    pub fn first_us(&self) -> i64 {
        self.items.first().map_or(0, |i| i.stmt.start_us)
    }
    /// When the session's last statement ended in the trace.
    pub fn last_end_us(&self) -> i64 {
        self.items.iter().map(|i| i.stmt.start_us + (i.stmt.exec_time_ms * 1000.0) as i64).max().unwrap_or(0)
    }
}

const MASKED: &str = "<insufficient privilege>";

/// Room left for multi-byte characters when telling clipped text from text of exactly the limit.
const CLIP_SLACK: i64 = 4;

/// Prepare one top-level statement.
pub fn prepare(t: &Trace, s: &Statement, read_only: bool) -> Result<String, Skip> {
    let Some(q) = s.query.as_deref().filter(|q| *q != MASKED) else { return Err(Skip::Masked) };
    if t.max_query_len.is_some_and(|m| m > 0 && q.len() as i64 >= m - CLIP_SLACK) {
        return Err(Skip::TextClipped);
    }
    if sql::is_client_copy(q) {
        return Err(Skip::ClientCopy);
    }
    if read_only && !sql::is_reading(q) {
        return Err(Skip::NotReading);
    }
    let wanted = sql::max_placeholder(q);
    if wanted == 0 {
        return Ok(q.to_string());
    }
    let Some(p) = s.params.as_deref().filter(|p| !p.is_empty() && *p != MASKED) else { return Err(Skip::NoParams) };
    if t.max_param_len.is_some_and(|m| m > 0 && p.len() as i64 >= m - CLIP_SLACK) {
        return Err(Skip::ParamsClipped);
    }
    let params = sql::parse_params(p).map_err(|_| Skip::BadParams)?;
    sql::inline_params(q, &params).map_err(|_| Skip::BadParams)
}

/// Split the top-level statements into sessions: by process id, and a new session after each
/// logout of that process id (ids are reused). Nested statements are run by their parent.
pub fn sessions(t: &Trace, read_only: bool) -> Vec<Session> {
    let mut logouts: BTreeMap<i32, Vec<i64>> = BTreeMap::new();
    for e in t.events.iter().filter(|e| e.kind == "logout") {
        logouts.entry(e.pid).or_default().push(e.ts_us);
    }
    let mut by_key: BTreeMap<(i32, usize), Session> = BTreeMap::new();
    let mut top: Vec<&Statement> = t.statements.iter().filter(|s| s.nesting == 0).collect();
    top.sort_by_key(|s| (s.start_us, s.seq));
    for s in top {
        let generation = logouts.get(&s.pid).map_or(0, |v| v.iter().filter(|&&ts| ts < s.start_us).count());
        let session = by_key.entry((s.pid, generation)).or_insert_with(|| Session {
            username: s.username.clone(),
            datname: s.datname.clone(),
            items: Vec::new(),
        });
        session.items.push(Item { stmt: s.clone(), sql: prepare(t, s, read_only) });
    }
    let mut v: Vec<Session> = by_key.into_values().collect();
    v.sort_by_key(|s| s.first_us());
    v
}

/// The largest number of sessions that were open at the same time.
pub fn peak_sessions(sessions: &[Session]) -> usize {
    let mut points: Vec<(i64, i32)> = Vec::new();
    for s in sessions {
        points.push((s.first_us(), 1));
        points.push((s.last_end_us() + 1, -1));
    }
    points.sort();
    let (mut now, mut peak) = (0i32, 0i32);
    for (_, d) in points {
        now += d;
        peak = peak.max(now);
    }
    peak as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(parse_timestamp("1970-01-01T00:00:01.5+00:00").unwrap(), 1_500_000);
        assert_eq!(parse_timestamp("2000-01-01 00:00:00+01").unwrap(), 946_681_200_000_000);
        assert_eq!(
            parse_timestamp("2026-12-05T10:11:12.123456+02:00").unwrap(),
            parse_timestamp("2026-12-05T08:11:12.123456Z").unwrap()
        );
        assert_eq!(parse_timestamp("2024-02-29T00:00:00Z").unwrap() / 1_000_000, 1_709_164_800);
        assert!(parse_timestamp("yesterday").is_err());
    }

    fn stmt(seq: i64, pid: i32, start_s: i64, q: &str, params: Option<&str>) -> Statement {
        Statement {
            seq,
            pid,
            start_us: start_s * 1_000_000,
            query: Some(q.into()),
            params: params.map(str::to_string),
            nesting: 0,
            exec_time_ms: 10.0,
            sqlstate: None,
            username: Some("app".into()),
            datname: Some("shop".into()),
            queryid: "1".into(),
        }
    }

    #[test]
    fn reads_files() {
        let f = r#"{"type":"trace","name":"night","max_query_len":2048,"max_param_len":0}
{"type":"statement","seq":2,"pid":7,"start_time":"2026-01-01T00:00:01+00:00","query":"SELECT 2","queryid":"-5","nesting":0}
{"type":"statement","seq":1,"pid":7,"start_time":"2026-01-01T00:00:00+00:00","query":"SELECT 1","queryid":"5"}
{"type":"event","seq":1,"pid":7,"ts":"2026-01-01T00:00:02+00:00","kind":"logout"}
"#;
        let t = from_lines(f).unwrap();
        assert_eq!(t.name, "night");
        assert_eq!(t.statements.iter().map(|s| s.seq).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(t.statements[1].queryid, "-5");
        assert_eq!(t.events.len(), 1);
        assert!(from_lines(r#"{"type":"statement","seq":1}"#).is_err());
        assert!(from_lines("").is_err());
    }

    #[test]
    fn skips_what_cannot_run() {
        let t = Trace { max_query_len: Some(22), max_param_len: Some(30), ..Default::default() };
        let ok = |q: &str, p: Option<&str>| prepare(&t, &stmt(1, 1, 0, q, p), false);
        assert_eq!(ok("SELECT 1", None), Ok("SELECT 1".into()));
        assert_eq!(ok("SELECT $1", Some("$1 = 'a'")), Ok("SELECT 'a'".into()));
        assert_eq!(ok("SELECT $1", None), Err(Skip::NoParams));
        assert_eq!(ok("SELECT 1 FROM tabletable", None), Err(Skip::TextClipped));
        assert_eq!(ok("SELECT $1", Some("$1 = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaa")), Err(Skip::ParamsClipped));
        assert_eq!(ok("SELECT $2", Some("$1 = 'a'")), Err(Skip::BadParams));
        assert_eq!(ok("COPY t FROM STDIN", None), Err(Skip::ClientCopy));
        assert_eq!(ok(MASKED, None), Err(Skip::Masked));
        assert_eq!(prepare(&t, &stmt(1, 1, 0, "DELETE FROM t", None), true), Err(Skip::NotReading));
    }

    #[test]
    fn sessions_split_at_logouts() {
        let t = Trace {
            statements: vec![
                stmt(1, 7, 0, "SELECT 1", None),
                stmt(2, 8, 1, "SELECT 2", None),
                stmt(3, 7, 2, "SELECT 3", None),
                stmt(4, 7, 10, "SELECT 4", None),
                Statement { nesting: 1, ..stmt(5, 7, 10, "SELECT 5", None) },
            ],
            events: vec![Event { pid: 7, ts_us: 5_000_000, kind: "logout".into() }],
            ..Default::default()
        };
        let s = sessions(&t, false);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].items.iter().map(|i| i.stmt.seq).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(s[1].items[0].stmt.seq, 2);
        assert_eq!(s[2].items.iter().map(|i| i.stmt.seq).collect::<Vec<_>>(), vec![4]);
        assert_eq!(peak_sessions(&s), 2);
    }
}
