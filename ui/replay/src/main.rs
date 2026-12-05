//! pg_profiler_replay: run the statements of a saved trace again, on another server, with the
//! sessions and their order kept, at the pace of the trace or faster.
//!
//! The trace comes from a file the web UI exported or from the trace tables of a database. Each
//! session of the trace gets its own connection; the statements of a session run one after the
//! other, each no earlier than its time in the trace (divided by the speed), so sessions overlap
//! and wait for each other's locks as they did. Captured bind parameters are put into the
//! statement text as literals. Without --execute it only shows what it would do.

mod replay;
mod sql;
mod trace;

use std::io::Write;
use std::str::FromStr;

const USAGE: &str = "\
pg_profiler_replay: replay a saved pg_profiler trace

  pg_profiler_replay --file TRACE.ndjson [options]
  pg_profiler_replay --source URL --trace NAME_OR_ID [options]

Where the trace comes from:
  --file PATH            a trace file exported by the web UI (JSON lines)
  --source URL           a database with saved traces (pg_profiler 0.6.0 or later)
  --trace NAME_OR_ID     which saved trace

How it is replayed:
  --target URL           the server to run the statements on (postgres://user:pass@host/db)
  --execute              run them; without it the replay only reports what it would do
  --speed F              1 = the pace of the trace (default), 2 = twice as fast, 0 = no waiting
  --databases            connect each session to its own database (by name) instead of the
                         target URL's database
  --set-role             SET ROLE to each session's user (the target user must be a member)
  --read-only            only statements that read, in read-only sessions
  --application-name N   application_name of the replay's sessions (default pg_profiler_replay)
  --max-sessions N       refuse to open more than N sessions at once (default 100)
  --report PATH          write the outcome of every statement as JSON lines

Statements that are not replayed: nested ones (their function runs them), text that was clipped
or not visible, statements with parameters that were not captured or were clipped (see
pg_profiler.capture_params and max_param_len), and COPY to or from the client.
Connections are made without TLS.
";

struct Args {
    file: Option<String>,
    source: Option<String>,
    trace: Option<String>,
    target: Option<String>,
    execute: bool,
    speed: f64,
    databases: bool,
    set_role: bool,
    read_only: bool,
    application_name: String,
    max_sessions: usize,
    report: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        file: None,
        source: None,
        trace: None,
        target: None,
        execute: false,
        speed: 1.0,
        databases: false,
        set_role: false,
        read_only: false,
        application_name: "pg_profiler_replay".to_string(),
        max_sessions: 100,
        report: None,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--file" => a.file = Some(value(arg)?),
            "--source" => a.source = Some(value(arg)?),
            "--trace" => a.trace = Some(value(arg)?),
            "--target" => a.target = Some(value(arg)?),
            "--execute" => a.execute = true,
            "--speed" => {
                a.speed = value(arg)?.parse().map_err(|_| "--speed needs a number".to_string())?;
                if !(a.speed >= 0.0 && a.speed.is_finite()) {
                    return Err("--speed must be 0 or more".into());
                }
            }
            "--databases" => a.databases = true,
            "--set-role" => a.set_role = true,
            "--read-only" => a.read_only = true,
            "--application-name" => a.application_name = value(arg)?,
            "--max-sessions" => {
                a.max_sessions = value(arg)?.parse().map_err(|_| "--max-sessions needs a number".to_string())?
            }
            "--report" => a.report = Some(value(arg)?),
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    match (&a.file, &a.source, &a.trace) {
        (Some(_), None, None) | (None, Some(_), Some(_)) => {}
        _ => return Err("give either --file, or --source and --trace".into()),
    }
    if a.execute && a.target.is_none() {
        return Err("--execute needs --target".into());
    }
    Ok(a)
}

async fn load(a: &Args) -> Result<trace::Trace, String> {
    if let Some(path) = &a.file {
        let content = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        return trace::from_lines(&content);
    }
    let url = a.source.as_deref().unwrap_or_default();
    let mut cfg = tokio_postgres::Config::from_str(url).map_err(|e| format!("--source: {e}"))?;
    cfg.application_name(&a.application_name);
    let (client, conn) = cfg.connect(tokio_postgres::NoTls).await.map_err(|e| format!("--source: {e}"))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    trace::from_database(&client, a.trace.as_deref().unwrap_or_default()).await
}

fn describe_target(cfg: &tokio_postgres::Config) -> String {
    let host = cfg
        .get_hosts()
        .first()
        .map(|h| match h {
            tokio_postgres::config::Host::Tcp(h) => h.clone(),
            #[cfg(unix)]
            tokio_postgres::config::Host::Unix(p) => p.display().to_string(),
        })
        .unwrap_or_else(|| "localhost".into());
    format!("{}@{host}/{}", cfg.get_user().unwrap_or("?"), cfg.get_dbname().unwrap_or("?"))
}

async fn main_inner(a: Args) -> Result<(), String> {
    let t = load(&a).await?;
    let sessions = trace::sessions(&t, a.read_only);
    let nested = t.statements.iter().filter(|s| s.nesting > 0).count();
    let items: Vec<&trace::Item> = sessions.iter().flat_map(|s| s.items.iter()).collect();
    let runnable = items.iter().filter(|i| i.sql.is_ok()).count();
    let first = sessions.iter().map(trace::Session::first_us).min().unwrap_or(0);
    let last = sessions.iter().map(trace::Session::last_end_us).max().unwrap_or(0);
    let span_ms = (last - first).max(0) as f64 / 1000.0;
    let peak = trace::peak_sessions(&sessions);

    println!(
        "trace \"{}\": {} statements ({} top level, {nested} nested), {} sessions (at most {peak} at once), {:.1} s",
        t.name,
        t.statements.len(),
        items.len(),
        sessions.len(),
        span_ms / 1000.0
    );
    let mut skipped: std::collections::BTreeMap<trace::Skip, usize> = Default::default();
    for i in &items {
        if let Err(k) = i.sql {
            *skipped.entry(k).or_default() += 1;
        }
    }
    println!("{runnable} statements can be replayed");
    for (k, n) in &skipped {
        println!("  {n} skipped: {}", k.describe());
    }
    let mut dbs: std::collections::BTreeSet<String> = Default::default();
    let mut users: std::collections::BTreeSet<String> = Default::default();
    for s in &sessions {
        dbs.insert(s.datname.clone().unwrap_or_else(|| "?".into()));
        users.insert(s.username.clone().unwrap_or_else(|| "?".into()));
    }
    println!(
        "databases: {}; users: {}",
        dbs.into_iter().collect::<Vec<_>>().join(", "),
        users.into_iter().collect::<Vec<_>>().join(", ")
    );
    if peak > a.max_sessions {
        return Err(format!(
            "the trace has {peak} sessions open at once, more than --max-sessions {}",
            a.max_sessions
        ));
    }
    if !a.execute {
        println!("nothing was run: add --target URL --execute to replay");
        return Ok(());
    }
    let target_url = a.target.as_deref().unwrap_or_default();
    let target = tokio_postgres::Config::from_str(target_url).map_err(|e| format!("--target: {e}"))?;
    println!(
        "replaying on {}{} at speed {}{}…",
        describe_target(&target),
        if a.databases { " (each session in its own database)" } else { "" },
        a.speed,
        if a.read_only { ", read only" } else { "" }
    );
    let opts = replay::Options {
        target,
        speed: a.speed,
        databases: a.databases,
        set_role: a.set_role,
        read_only: a.read_only,
        application_name: a.application_name.clone(),
    };
    let (outcomes, took) = replay::run(sessions, &opts).await;
    print!("{}", replay::summary(&outcomes, took, span_ms, a.speed));
    if let Some(path) = &a.report {
        let mut f = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?);
        for o in &outcomes {
            writeln!(f, "{}", replay::report_line(o)).map_err(|e| format!("{path}: {e}"))?;
        }
        f.flush().map_err(|e| format!("{path}: {e}"))?;
        println!("outcome of every statement: {path}");
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            print!("{USAGE}");
            return;
        }
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = main_inner(a).await {
        eprintln!("pg_profiler_replay: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Args, String> {
        parse_args(&s.split_whitespace().map(str::to_string).collect::<Vec<_>>())
    }

    #[test]
    fn arguments() {
        let a = args("--file t.ndjson --speed 2 --read-only").unwrap();
        assert_eq!(a.speed, 2.0);
        assert!(a.read_only && !a.execute);
        assert!(args("--source x --trace 3 --target y --execute").is_ok());
        assert!(args("--file t --execute").is_err(), "needs a target");
        assert!(args("--source x").is_err(), "needs a trace");
        assert!(args("--file t --source x --trace 1").is_err());
        assert!(args("--file t --speed -1").is_err());
        assert!(args("--file t --bogus").is_err());
        assert_eq!(args("--help").err().as_deref(), Some(""));
    }
}
