//! Saving and recording the trace of a standby.
//!
//! A standby is read-only, so it can neither save its buffers nor run a recording itself (the
//! archiver does not run there). The UI does it instead: it reads the standby's buffers through
//! the reader connection and writes the rows into the primary's archive database through
//! `PROFILER_ARCHIVE_DB_URL`, as a client trace (`pg_profiler_trace_create` / `_append`). The
//! filters are the extension's own (`pg_profiler_trace_match`), run on the standby. A recording
//! runs in this process: if the UI stops, so does the recording (stop it by hand afterwards).

use crate::api::AppState;
use crate::control::action_error;
use crate::error::ApiError;
use deadpool_postgres::Pool;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

/// Recordings this process runs, by trace id; sending `true` stops one.
#[derive(Default)]
pub struct Recorders {
    running: Mutex<HashMap<i64, watch::Sender<bool>>>,
}

impl Recorders {
    fn add(&self, id: i64, tx: watch::Sender<bool>) {
        self.running.lock().unwrap_or_else(|p| p.into_inner()).insert(id, tx);
    }
    fn remove(&self, id: i64) {
        self.running.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
    }
    /// Ask a recording of this process to stop. False if it is not one of ours.
    pub fn stop(&self, id: i64) -> bool {
        match self.running.lock().unwrap_or_else(|p| p.into_inner()).get(&id) {
            Some(tx) => tx.send(true).is_ok(),
            None => false,
        }
    }
    pub fn is_running(&self, id: i64) -> bool {
        self.running.lock().unwrap_or_else(|p| p.into_inner()).contains_key(&id)
    }
}

/// New statements of the standby after a sequence number that pass the filter, with the range
/// of sequence numbers read (to count rows the buffer overwrote before they were read).
const READ_STATEMENTS: &str = "
WITH s AS MATERIALIZED (SELECT * FROM pg_profiler_since($1::bigint, $4::int)),
     f AS (SELECT pg_profiler_trace_filter($2::jsonb) AS f),
     k AS (SELECT s.*, r.rolname::text AS username, d.datname::text AS datname
             FROM s CROSS JOIN f
             LEFT JOIN pg_roles r ON r.oid = s.userid
             LEFT JOIN pg_database d ON d.oid = s.dbid
            WHERE s.application_name IS DISTINCT FROM 'pg_profiler_ui'
              AND ($3::timestamptz IS NULL OR s.start_time <= $3::timestamptz)
              AND pg_profiler_trace_match(f.f, s.query, s.params, s.application_name, r.rolname::text,
                                          d.datname::text, s.cmd_type, s.exec_time_ms, s.sqlstate, s.nesting))
SELECT (SELECT min(seq) FROM s), (SELECT max(seq) FROM s),
       (SELECT coalesce(jsonb_agg(to_jsonb(k) ORDER BY k.seq), '[]'::jsonb) FROM k)";

const READ_EVENTS: &str = "
WITH e AS MATERIALIZED (SELECT * FROM pg_profiler_events_since($1::bigint, $4::int)),
     f AS (SELECT pg_profiler_trace_filter($2::jsonb) AS f),
     k AS (SELECT e.*, r.rolname::text AS username, d.datname::text AS datname
             FROM e CROSS JOIN f
             LEFT JOIN pg_roles r ON r.oid = e.userid
             LEFT JOIN pg_database d ON d.oid = e.dbid
            WHERE e.application_name IS DISTINCT FROM 'pg_profiler_ui'
              AND ($3::timestamptz IS NULL OR e.ts <= $3::timestamptz)
              AND pg_profiler_trace_event_match(f.f, e.application_name, r.rolname::text, d.datname::text))
SELECT (SELECT max(seq) FROM e), (SELECT coalesce(jsonb_agg(to_jsonb(k) ORDER BY k.seq), '[]'::jsonb) FROM k)";

/// A name for the standby in the trace's `server` column.
const SERVER_NAME: &str = "SELECT coalesce(nullif(current_setting('cluster_name'), ''), host(inet_server_addr()), 'standby') \
                            || ' (standby)'";

struct Batch {
    first_seq: Option<i64>,
    last_seq: Option<i64>,
    statements: Vec<Value>,
    last_event_seq: Option<i64>,
    events: Vec<Value>,
}

async fn read(
    reader: &Pool,
    after: i64,
    after_event: i64,
    filter: &Value,
    until: Option<std::time::SystemTime>,
    max_rows: i32,
) -> Result<Batch, ApiError> {
    let client = reader.get().await.map_err(ApiError::db)?;
    let r = client.query_one(READ_STATEMENTS, &[&after, filter, &until, &max_rows]).await.map_err(action_error)?;
    let statements = match r.get::<_, Value>(2) {
        Value::Array(v) => v,
        _ => Vec::new(),
    };
    let e = client.query_one(READ_EVENTS, &[&after_event, filter, &until, &max_rows]).await.map_err(action_error)?;
    let events = match e.get::<_, Value>(1) {
        Value::Array(v) => v,
        _ => Vec::new(),
    };
    Ok(Batch { first_seq: r.get(0), last_seq: r.get(1), statements, last_event_seq: e.get(0), events })
}

async fn append(archive: &Pool, id: i64, statements: Vec<Value>, events: Vec<Value>) -> Result<i64, ApiError> {
    if statements.is_empty() && events.is_empty() {
        return Ok(0);
    }
    let client = archive.get().await.map_err(ApiError::db)?;
    Ok(client
        .query_one(
            "SELECT pg_profiler_trace_append($1::bigint, $2::jsonb, $3::jsonb)",
            &[&id, &Value::Array(statements), &Value::Array(events)],
        )
        .await
        .map_err(action_error)?
        .get(0))
}

/// Create the client trace in the archive database.
async fn create(
    s: &AppState,
    archive: &Pool,
    name: &str,
    filter: &Value,
    note: &str,
) -> Result<i64, ApiError> {
    let reader = s.reader.get().await.map_err(ApiError::db)?;
    let server: String = reader.query_one(SERVER_NAME, &[]).await.map_err(ApiError::db)?.get(0);
    let lens = reader
        .query_one(
            "SELECT (SELECT setting::int FROM pg_catalog.pg_settings WHERE name = 'pg_profiler.max_query_len'), (SELECT setting::int FROM pg_catalog.pg_settings WHERE name = 'pg_profiler.max_param_len')",
            &[],
        )
        .await
        .map_err(ApiError::db)?;
    let (qlen, plen): (i32, i32) = (lens.get(0), lens.get(1));
    let client = archive.get().await.map_err(|e| archive_error(&e.to_string()))?;
    Ok(client
        .query_one(
            "SELECT pg_profiler_trace_create($1::text, $2::text, $3::jsonb, $4::int, $5::int, $6::text)",
            &[&name, &server, filter, &qlen, &plen, &note],
        )
        .await
        .map_err(action_error)?
        .get(0))
}

fn archive_error(e: &str) -> ApiError {
    tracing::warn!("cannot reach the archive database: {e}");
    ApiError::new(axum::http::StatusCode::BAD_GATEWAY, "could not connect to the archive database (PROFILER_ARCHIVE_DB_URL)")
}

fn seq_of(row: &Value) -> i64 {
    row.get("seq").and_then(Value::as_i64).unwrap_or(i64::MAX)
}

/// Save what the standby's buffers hold now into a new trace on the primary.
pub async fn save(s: &AppState, archive: &Pool, name: &str, filter: &Value, note: &str) -> Result<i64, ApiError> {
    let id = create(s, archive, name, filter, note).await?;
    let result = async {
        // what the buffers hold now, not what arrives while they are copied
        let heads = s
            .reader
            .get()
            .await
            .map_err(ApiError::db)?
            .query_one("SELECT next_seq - 1, events_total_written - 1 FROM pg_profiler_info()", &[])
            .await
            .map_err(ApiError::db)?;
        let (head, event_head): (i64, i64) = (heads.get(0), heads.get(1));
        let mut after = -1i64;
        let mut after_event = -1i64;
        while after < head || after_event < event_head {
            let b = read(&s.reader, after, after_event, filter, None, 10_000).await?;
            let statements = b.statements.into_iter().filter(|r| seq_of(r) <= head).collect();
            let events = b.events.into_iter().filter(|r| seq_of(r) <= event_head).collect();
            append(archive, id, statements, events).await?;
            if b.last_seq.is_none() && b.last_event_seq.is_none() {
                break;
            }
            after = b.last_seq.unwrap_or(head);
            after_event = b.last_event_seq.unwrap_or(event_head);
        }
        let client = archive.get().await.map_err(ApiError::db)?;
        client.query_one("SELECT pg_profiler_trace_stop($1::bigint)", &[&id]).await.map_err(action_error)?;
        Ok::<_, ApiError>(())
    }
    .await;
    if let Err(e) = result {
        if let Ok(c) = archive.get().await {
            let _ = c.query_one("SELECT pg_profiler_trace_delete($1::bigint)", &[&id]).await;
        }
        return Err(e);
    }
    Ok(id)
}

/// Start recording the standby into a new trace on the primary. Returns the trace's id.
pub async fn start(
    s: Arc<AppState>,
    archive: Pool,
    name: &str,
    filter: Value,
    max_statements: Option<i64>,
    duration: Option<Duration>,
    note: &str,
) -> Result<i64, ApiError> {
    let id = create(&s, &archive, name, &filter, note).await?;
    let reader = s.reader.get().await.map_err(ApiError::db)?;
    let cur = reader
        .query_one("SELECT next_seq - 1, events_total_written - 1 FROM pg_profiler_info()", &[])
        .await
        .map_err(ApiError::db)?;
    let (cursor, event_cursor): (i64, i64) = (cur.get(0), cur.get(1));
    drop(reader);
    let until = duration.map(|d| std::time::SystemTime::now() + d);
    if let Some(t) = until {
        let client = archive.get().await.map_err(ApiError::db)?;
        client
            .execute("UPDATE pg_profiler_traces SET stop_at = $2, max_statements = $3 WHERE id = $1", &[&id, &t, &max_statements])
            .await
            .map_err(action_error)?;
    } else if max_statements.is_some() {
        let client = archive.get().await.map_err(ApiError::db)?;
        client
            .execute("UPDATE pg_profiler_traces SET max_statements = $2 WHERE id = $1", &[&id, &max_statements])
            .await
            .map_err(action_error)?;
    }
    let (tx, rx) = watch::channel(false);
    s.recorders.add(id, tx);
    tokio::spawn(run(s, archive, id, filter, cursor, event_cursor, max_statements, until, rx));
    Ok(id)
}

/// Give up after this many failed rounds in a row (a minute).
const MAX_FAILURES: u32 = 60;

#[allow(clippy::too_many_arguments)]
async fn run(
    s: Arc<AppState>,
    archive: Pool,
    id: i64,
    filter: Value,
    mut cursor: i64,
    mut event_cursor: i64,
    max_statements: Option<i64>,
    until: Option<std::time::SystemTime>,
    mut stop: watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut statements = 0i64;
    let mut lost = 0i64;
    let mut failures = 0u32;
    let why = loop {
        let stopping = tokio::select! {
            _ = tick.tick() => *stop.borrow(),
            r = stop.changed() => r.is_err() || *stop.borrow(),
        };
        let round = async {
            let room = max_statements.map(|m| (m - statements).max(0));
            let b = read(&s.reader, cursor, event_cursor, &filter, until, 10_000).await?;
            if let (Some(first), true) = (b.first_seq, cursor >= 0) {
                lost += (first - cursor - 1).max(0);
            }
            let mut rows = b.statements;
            if let Some(r) = room {
                rows.truncate(r as usize);
            }
            let n = append(&archive, id, rows, b.events).await?;
            cursor = b.last_seq.unwrap_or(cursor);
            event_cursor = b.last_event_seq.unwrap_or(event_cursor);
            statements += n;
            let client = archive.get().await.map_err(ApiError::db)?;
            client
                .execute(
                    "UPDATE pg_profiler_traces SET lost = $2, next_seq = $3, next_event_seq = $4 WHERE id = $1",
                    &[&id, &lost, &cursor, &event_cursor],
                )
                .await
                .map_err(action_error)?;
            Ok::<_, ApiError>(())
        }
        .await;
        match round {
            Ok(()) => failures = 0,
            Err(e) => {
                failures += 1;
                tracing::warn!("recording trace {id}: {}", e.message);
                if failures >= MAX_FAILURES {
                    break format!("stopped: it failed for a minute ({})", e.message);
                }
            }
        }
        if stopping {
            break "stopped by hand".to_string();
        }
        if max_statements.is_some_and(|m| statements >= m) {
            break "stopped: it reached its statement limit".to_string();
        }
        if until.is_some_and(|t| std::time::SystemTime::now() >= t) {
            break "stopped: its time was up".to_string();
        }
    };
    s.recorders.remove(id);
    match archive.get().await {
        Ok(client) => {
            let _ = client
                .execute("UPDATE pg_profiler_traces SET note = concat_ws('; ', note, $2::text) WHERE id = $1", &[&id, &why])
                .await;
            if let Err(e) = client.query_one("SELECT pg_profiler_trace_stop($1::bigint)", &[&id]).await {
                tracing::warn!("recording trace {id}: could not mark it stopped: {e}");
            }
        }
        Err(e) => tracing::warn!("recording trace {id}: could not mark it stopped: {e}"),
    }
    tracing::info!("recording trace {id} ended ({why}), {statements} statements");
}
