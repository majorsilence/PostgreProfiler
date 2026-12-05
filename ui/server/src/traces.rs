//! Saved traces: list and read them, save the buffers, start and stop recordings, export a
//! trace as a file (JSON lines) and import one.
//!
//! The traces live in the tables of the database the UI is connected to, which should be the
//! archive database: the archiver collects recordings only there. Reading uses the reader
//! connection; every change needs the admin role and the admin connection. When the UI watches
//! a standby, which is read-only, changes go to the primary's archive database
//! (`PROFILER_ARCHIVE_DB_URL`) and the UI saves and records the standby itself (`recorder`).

use crate::api::{admin_pool, require_admin, AppState};
use crate::auth::Session;
use crate::control::action_error;
use crate::db;
use crate::error::ApiError;
use crate::recorder;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures_util::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_stream::wrappers::ReceiverStream;

type Shared = Arc<AppState>;

/// The filters of the live trace; the extension checks them (`pg_profiler_trace_filter`).
#[derive(Deserialize, Serialize, Default, Clone)]
pub struct Filter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_level_only: Option<bool>,
}

impl Filter {
    fn json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

/// A filter the database refused (unknown statement type, ...) is the caller's mistake.
fn filter_error(e: tokio_postgres::Error) -> ApiError {
    match e.as_db_error() {
        Some(d) if d.message().contains("filter") || d.message().contains("statement type") || d.message().contains("min_ms") => {
            ApiError::new(StatusCode::BAD_REQUEST, d.message().to_string())
        }
        _ => ApiError::db(e),
    }
}

/// Where traces are kept and whether recordings will be collected there.
const STATUS: &str = "SELECT to_regclass('pg_profiler_traces') IS NOT NULL AS available, \
        current_database() AS database, \
        coalesce(nullif(current_setting('pg_profiler.archive_database', true), ''), 'postgres') AS archive_database, \
        pg_is_in_recovery() AS in_recovery, \
        EXISTS (SELECT 1 FROM pg_stat_activity WHERE backend_type = 'pg_profiler archiver') AS archiver_running, \
        (SELECT setting::int FROM pg_catalog.pg_settings WHERE name = 'pg_profiler.max_query_len') AS max_query_len, \
        (SELECT setting::int FROM pg_catalog.pg_settings WHERE name = 'pg_profiler.max_param_len') AS max_param_len, \
        current_setting('pg_profiler.capture_params')::bool AS capture_params";

fn flag(v: &Value, name: &str) -> bool {
    v.get(name).and_then(Value::as_bool).unwrap_or(false)
}

/// Where changes go: the admin connection, or on a standby the primary's archive database.
/// The flag says whether the UI is watching a standby.
fn writer(s: &AppState, status: &Value) -> Result<(deadpool_postgres::Pool, bool), ApiError> {
    if flag(status, "in_recovery") {
        return s.archive.clone().map(|p| (p, true)).ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "this server is a standby and read-only: set PROFILER_ARCHIVE_DB_URL to the primary's archive database \
                 to save and record its traces",
            )
        });
    }
    Ok((admin_pool(s)?.clone(), false))
}

async fn require_traces(s: &AppState) -> Result<Value, ApiError> {
    let status = db::one(&s.reader, STATUS, &[]).await?;
    if !flag(&status, "available") {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "saved traces need version 0.6.0 of the extension in this database (ALTER EXTENSION pg_profiler UPDATE)",
        ));
    }
    Ok(status)
}

/// GET /api/traces: the saved traces, newest first, and where they are kept.
pub async fn list(State(s): State<Shared>) -> Result<Json<Value>, ApiError> {
    let mut status = db::one(&s.reader, STATUS, &[]).await?;
    if let Some(o) = status.as_object_mut() {
        o.insert("archive_configured".into(), json!(s.archive.is_some()));
    }
    let traces = if flag(&status, "available") {
        db::rows(
            &s.reader,
            "SELECT id, name, source, state, created, created_by, stopped, stop_at, max_statements, filter, \
                    server, max_query_len, max_param_len, statements, events, lost, note \
               FROM pg_profiler_traces ORDER BY id DESC",
            &[],
        )
        .await?
    } else {
        Value::Array(vec![])
    };
    Ok(Json(json!({ "status": status, "traces": traces })))
}

async fn trace_row(s: &AppState, id: i64) -> Result<Value, ApiError> {
    let t = db::one(
        &s.reader,
        "SELECT id, name, source, state, created, created_by, stopped, stop_at, max_statements, filter, \
                server, max_query_len, max_param_len, statements, events, lost, note \
           FROM pg_profiler_traces WHERE id = $1",
        &[&id],
    )
    .await?;
    if t.is_null() {
        return Err(ApiError::new(StatusCode::NOT_FOUND, format!("there is no trace {id}")));
    }
    Ok(t)
}

/// GET /api/traces/{id}
pub async fn get_one(State(s): State<Shared>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require_traces(&s).await?;
    Ok(Json(trace_row(&s, id).await?))
}

/// Query parameters of the trace reads: paging or grouping, and the filters. (Not a flattened
/// `Filter`: the query string parser cannot fill numbers and booleans through `flatten`.)
#[derive(Deserialize, Default)]
pub struct Page {
    after: Option<i64>,
    limit: Option<i64>,
    by: Option<String>,
    text: Option<String>,
    application: Option<String>,
    user: Option<String>,
    database: Option<String>,
    cmd: Option<String>,
    min_ms: Option<f64>,
    errors_only: Option<bool>,
    top_level_only: Option<bool>,
}

impl Page {
    fn filter(&self) -> Filter {
        let text = |v: &Option<String>| v.clone().filter(|s| !s.trim().is_empty());
        Filter {
            text: text(&self.text),
            application: text(&self.application),
            user: text(&self.user),
            database: text(&self.database),
            cmd: text(&self.cmd),
            min_ms: self.min_ms.filter(|m| *m > 0.0),
            errors_only: self.errors_only.filter(|b| *b),
            top_level_only: self.top_level_only.filter(|b| *b),
        }
    }
}

const MATCH: &str = "pg_profiler_trace_match(f.f, s.query, s.params, s.application_name, s.username, s.datname, \
                                             s.cmd_type, s.exec_time_ms, s.sqlstate, s.nesting)";

/// GET /api/traces/{id}/statements?after&limit&filters: statements in recorded order, with
/// the number that match the filters.
pub async fn statements(
    State(s): State<Shared>,
    Path(id): Path<i64>,
    Query(q): Query<Page>,
) -> Result<Json<Value>, ApiError> {
    require_traces(&s).await?;
    let after = q.after.unwrap_or(-1);
    let limit = q.limit.unwrap_or(5000).clamp(1, 20000);
    let filter = q.filter().json();
    let client = s.reader.get().await.map_err(ApiError::db)?;
    let total: i64 = client
        .query_one(
            &format!(
                "SELECT count(*) FROM pg_profiler_trace_statements s, \
                        (SELECT pg_profiler_trace_filter($2::jsonb) AS f) f \
                  WHERE s.trace_id = $1 AND {MATCH}"
            ),
            &[&id, &filter],
        )
        .await
        .map_err(filter_error)?
        .get(0);
    drop(client);
    let rows = db::rows(
        &s.reader,
        &format!(
            "SELECT s.* FROM pg_profiler_trace_statements s, (SELECT pg_profiler_trace_filter($2::jsonb) AS f) f \
              WHERE s.trace_id = $1 AND s.seq > $3 AND {MATCH} ORDER BY s.seq LIMIT $4"
        ),
        &[&id, &filter, &after, &limit],
    )
    .await?;
    Ok(Json(json!({ "total": total, "rows": rows })))
}

/// GET /api/traces/{id}/groups?by=queryid|application_name|user|pid: the statements grouped
/// in the database, so that large traces can be summed up completely.
pub async fn groups(
    State(s): State<Shared>,
    Path(id): Path<i64>,
    Query(q): Query<Page>,
) -> Result<Json<Value>, ApiError> {
    require_traces(&s).await?;
    let (key, label) = match q.by.as_deref().unwrap_or_default() {
        "queryid" => ("s.queryid::text", "left(regexp_replace(min(s.query), '\\s+', ' ', 'g'), 120)"),
        "application_name" => ("coalesce(s.application_name, '')", "coalesce(nullif(min(s.application_name), ''), '(none)')"),
        "user" => ("coalesce(s.username, s.userid::text)", "min(coalesce(s.username, s.userid::text))"),
        "pid" => ("s.pid::text", "'backend ' || min(s.pid)"),
        _ => return Err(ApiError::new(StatusCode::BAD_REQUEST, "group by queryid, application_name, user or pid")),
    };
    let sql = format!(
        "SELECT {key} AS key, {label} AS label, count(*) AS count, sum(s.exec_time_ms) AS total_ms, \
                avg(s.exec_time_ms) AS avg_ms, max(s.exec_time_ms) AS max_ms, sum(s.rows) AS rows, \
                count(*) FILTER (WHERE s.sqlstate IS NOT NULL) AS errors, max(s.start_time) AS last \
           FROM pg_profiler_trace_statements s, (SELECT pg_profiler_trace_filter($2::jsonb) AS f) f \
          WHERE s.trace_id = $1 AND {MATCH} \
          GROUP BY 1 ORDER BY total_ms DESC NULLS LAST LIMIT 2000"
    );
    let filter = q.filter().json();
    // check the filter first, so that a bad one is a 400 rather than a database error
    let client = s.reader.get().await.map_err(ApiError::db)?;
    client.query_one("SELECT pg_profiler_trace_filter($1::jsonb)", &[&filter]).await.map_err(filter_error)?;
    drop(client);
    Ok(Json(db::rows(&s.reader, &sql, &[&id, &filter]).await?))
}

/// GET /api/traces/{id}/events
pub async fn events(State(s): State<Shared>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require_traces(&s).await?;
    Ok(Json(
        db::rows(&s.reader, "SELECT * FROM pg_profiler_trace_events WHERE trace_id = $1 ORDER BY seq LIMIT 5000", &[&id])
            .await?,
    ))
}

/// A file name made of the trace's name, without characters that need quoting.
fn file_name(id: i64, name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(60)
        .collect();
    format!("pg_profiler_trace_{id}_{clean}.ndjson")
}

/// Lines of the trace file: one header (`"type": "trace"`), then the statements and the
/// events. 64-bit ids are written as strings, like everywhere in the UI.
const EXPORT_HEADER: &str = "SELECT (jsonb_build_object('type', 'trace', 'format', 1) || \
        (to_jsonb(t) - 'next_seq' - 'next_event_seq' - 'id'))::text FROM pg_profiler_traces t WHERE id = $1";
const EXPORT_STATEMENTS: &str = "SELECT (jsonb_build_object('type', 'statement') || (to_jsonb(s) - 'trace_id') || \
        jsonb_build_object('queryid', s.queryid::text, 'plan_id', s.plan_id::text))::text \
        FROM pg_profiler_trace_statements s WHERE s.trace_id = $1 ORDER BY s.seq";
const EXPORT_EVENTS: &str = "SELECT (jsonb_build_object('type', 'event') || (to_jsonb(e) - 'trace_id'))::text \
        FROM pg_profiler_trace_events e WHERE e.trace_id = $1 ORDER BY e.seq";

/// GET /api/traces/{id}/export: the trace as JSON lines, streamed.
pub async fn export(State(s): State<Shared>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    require_traces(&s).await?;
    let t = trace_row(&s, id).await?;
    let name = t.get("name").and_then(Value::as_str).unwrap_or("trace").to_string();
    let client = s.reader.get().await.map_err(ApiError::db)?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    tokio::spawn(async move {
        for sql in [EXPORT_HEADER, EXPORT_STATEMENTS, EXPORT_EVENTS] {
            let params: [&(dyn tokio_postgres::types::ToSql + Sync); 1] = [&id];
            let rows = match client.query_raw(sql, params).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("exporting trace {id} failed: {e}");
                    let _ = tx.send(Err(std::io::Error::other("export failed"))).await;
                    return;
                }
            };
            let mut rows = std::pin::pin!(rows);
            while let Some(row) = rows.next().await {
                let line = match row {
                    Ok(r) => {
                        let mut l = r.get::<_, String>(0);
                        l.push('\n');
                        l
                    }
                    Err(e) => {
                        tracing::warn!("exporting trace {id} failed: {e}");
                        let _ = tx.send(Err(std::io::Error::other("export failed"))).await;
                        return;
                    }
                };
                if tx.send(Ok(Bytes::from(line))).await.is_err() {
                    return; // the browser went away
                }
            }
        }
    });
    let mut res = Body::from_stream(ReceiverStream::new(rx)).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/x-ndjson"));
    let disposition = format!("attachment; filename=\"{}\"", file_name(id, &name));
    h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&disposition).map_err(ApiError::db)?);
    Ok(res)
}

// ------------------------------------------------------------------ changes

#[derive(Deserialize)]
pub struct SaveBody {
    name: String,
    #[serde(default)]
    filter: Filter,
}

fn trace_name(name: &str) -> Result<String, ApiError> {
    let n = name.trim();
    if n.is_empty() || n.len() > 200 {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "give the trace a name (at most 200 characters)"));
    }
    Ok(n.to_string())
}

/// POST /api/traces/save {name, filter}: save what the buffers hold now.
pub async fn save(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Json(b): Json<SaveBody>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let status = require_traces(&s).await?;
    let name = trace_name(&b.name)?;
    let note = format!("saved by {} in the web UI", session.user);
    let (pool, standby) = writer(&s, &status)?;
    if standby {
        let id = recorder::save(&s, &pool, &name, &b.filter.json(), &note).await?;
        tracing::info!("{} saved the standby's buffers as trace {id}", session.user);
        return Ok(Json(json!({ "id": id })));
    }
    let client = pool.get().await.map_err(ApiError::db)?;
    let id: i64 = client
        .query_one("SELECT pg_profiler_trace_save($1::text, $2::jsonb, $3::text)", &[&name, &b.filter.json(), &note])
        .await
        .map_err(action_error)?
        .get(0);
    tracing::info!("{} saved the buffers as trace {id}", session.user);
    Ok(Json(json!({ "id": id })))
}

#[derive(Deserialize)]
pub struct StartBody {
    name: String,
    #[serde(default)]
    filter: Filter,
    max_statements: Option<i64>,
    duration_s: Option<f64>,
}

/// POST /api/traces/start {name, filter, max_statements, duration_s}: start a recording.
pub async fn start(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Json(b): Json<StartBody>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let status = require_traces(&s).await?;
    let name = trace_name(&b.name)?;
    let max = b.max_statements.filter(|n| *n > 0);
    let duration = b.duration_s.filter(|d| *d > 0.0 && d.is_finite());
    let (pool, standby) = writer(&s, &status)?;
    if standby {
        let note = format!("recorded from a standby by {} in the web UI", session.user);
        let d = duration.map(std::time::Duration::from_secs_f64);
        let id = recorder::start(s.clone(), pool, &name, b.filter.json(), max, d, &note).await?;
        tracing::info!("{} started recording the standby into trace {id}", session.user);
        return Ok(Json(json!({ "id": id, "status": status })));
    }
    let note = format!("started by {} in the web UI", session.user);
    let client = pool.get().await.map_err(ApiError::db)?;
    let id: i64 = client
        .query_one(
            "SELECT pg_profiler_trace_start($1::text, $2::jsonb, $3::bigint, \
                    CASE WHEN $4::float8 IS NULL THEN NULL ELSE make_interval(secs => $4::float8) END, $5::text)",
            &[&name, &b.filter.json(), &max, &duration, &note],
        )
        .await
        .map_err(action_error)?
        .get(0);
    tracing::info!("{} started recording trace {id}", session.user);
    Ok(Json(json!({ "id": id, "status": status })))
}

/// POST /api/traces/{id}/stop
pub async fn stop(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let status = require_traces(&s).await?;
    // a recording of this process finishes by itself after its last round
    if s.recorders.stop(id) {
        for _ in 0..50 {
            if !s.recorders.is_running(id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        tracing::info!("{} stopped recording trace {id}", session.user);
        return Ok(Json(json!({ "stopped": true })));
    }
    let (pool, _) = writer(&s, &status)?;
    let client = pool.get().await.map_err(ApiError::db)?;
    let stopped: bool = client
        .query_one("SELECT pg_profiler_trace_stop($1::bigint)", &[&id])
        .await
        .map_err(action_error)?
        .get(0);
    tracing::info!("{} stopped trace {id}: {stopped}", session.user);
    Ok(Json(json!({ "stopped": stopped })))
}

/// DELETE /api/traces/{id}
pub async fn delete(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let status = require_traces(&s).await?;
    if s.recorders.is_running(id) {
        return Err(ApiError::new(StatusCode::CONFLICT, "stop the recording before deleting it"));
    }
    let (pool, _) = writer(&s, &status)?;
    let client = pool.get().await.map_err(ApiError::db)?;
    let deleted: bool = client
        .query_one("SELECT pg_profiler_trace_delete($1::bigint)", &[&id])
        .await
        .map_err(action_error)?
        .get(0);
    tracing::info!("{} deleted trace {id}: {deleted}", session.user);
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize)]
pub struct ImportQuery {
    name: Option<String>,
}

/// Rows are added in batches of this many.
const IMPORT_BATCH: usize = 1000;

/// One line of a trace file, split into its kind and the row.
fn parse_line(line: &str) -> Result<Option<(String, Value)>, String> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let mut v: Value = serde_json::from_str(line).map_err(|e| format!("not JSON: {e}"))?;
    let kind = v
        .as_object_mut()
        .and_then(|o| o.remove("type"))
        .and_then(|t| t.as_str().map(str::to_string))
        .ok_or("a line has no \"type\"")?;
    Ok(Some((kind, v)))
}

/// POST /api/traces/import?name=: add a trace file (JSON lines, as exported) as a new trace.
pub async fn import(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Query(q): Query<ImportQuery>,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let status = require_traces(&s).await?;
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, m);
    let (pool, _) = writer(&s, &status)?;
    let client = pool.get().await.map_err(ApiError::db)?;

    let mut stream = body.into_data_stream().map_err(|e| e.to_string());
    let mut buf: Vec<u8> = Vec::new();
    let mut id: Option<i64> = None;
    let mut statements: Vec<Value> = Vec::new();
    let mut events: Vec<Value> = Vec::new();
    let mut total = 0usize;

    // The trace row is made when the header line is read; anything wrong after that removes it.
    let result: Result<(), ApiError> = async {
        let mut done = false;
        while !done {
            let chunk = stream.next().await;
            match chunk {
                Some(Ok(bytes)) => buf.extend_from_slice(&bytes),
                Some(Err(e)) => return Err(bad(format!("the upload failed: {e}"))),
                None => done = true,
            }
            // complete lines (all of the rest at the end)
            let cut = if done { buf.len() } else { buf.iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1) };
            let complete: Vec<u8> = buf.drain(..cut).collect();
            let text = String::from_utf8(complete).map_err(|_| bad("the file is not UTF-8 text".into()))?;
            for line in text.lines() {
                let Some((kind, row)) = parse_line(line).map_err(bad)? else { continue };
                match (kind.as_str(), id) {
                    ("trace", None) => {
                        let name = q
                            .name
                            .clone()
                            .filter(|n| !n.trim().is_empty())
                            .or_else(|| row.get("name").and_then(Value::as_str).map(|n| format!("{n} (imported)")))
                            .unwrap_or_else(|| "imported trace".to_string());
                        let name = trace_name(&name)?;
                        let server = row
                            .get("server")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| "imported file".to_string());
                        let filter = row.get("filter").cloned().unwrap_or(json!({}));
                        let qlen = row.get("max_query_len").and_then(Value::as_i64).map(|v| v as i32);
                        let plen = row.get("max_param_len").and_then(Value::as_i64).map(|v| v as i32);
                        let note = format!("imported by {} in the web UI", session.user);
                        let r = client
                            .query_one(
                                "SELECT pg_profiler_trace_create($1::text, $2::text, $3::jsonb, $4::int, $5::int, $6::text)",
                                &[&name, &server, &filter, &qlen, &plen, &note],
                            )
                            .await
                            .map_err(action_error)?;
                        id = Some(r.get(0));
                    }
                    (_, None) => return Err(bad("this is not a pg_profiler trace file (the first line must be the trace)".into())),
                    ("statement", Some(_)) => statements.push(row),
                    ("event", Some(_)) => events.push(row),
                    ("trace", Some(_)) => return Err(bad("the file holds more than one trace".into())),
                    (other, Some(_)) => return Err(bad(format!("unknown line type \"{other}\""))),
                }
                if statements.len() >= IMPORT_BATCH || events.len() >= IMPORT_BATCH {
                    total += flush(&client, id, &mut statements, &mut events).await?;
                }
            }
        }
        if id.is_none() {
            return Err(bad("the file is empty".into()));
        }
        total += flush(&client, id, &mut statements, &mut events).await?;
        client.query_one("SELECT pg_profiler_trace_stop($1::bigint)", &[&id]).await.map_err(action_error)?;
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            tracing::info!("{} imported trace {} ({total} statements)", session.user, id.unwrap_or(0));
            Ok(Json(json!({ "id": id, "statements": total })))
        }
        Err(e) => {
            if let Some(id) = id {
                let _ = client.query_one("SELECT pg_profiler_trace_delete($1::bigint)", &[&id]).await;
            }
            Err(e)
        }
    }
}

async fn flush(
    client: &deadpool_postgres::Object,
    id: Option<i64>,
    statements: &mut Vec<Value>,
    events: &mut Vec<Value>,
) -> Result<usize, ApiError> {
    if statements.is_empty() && events.is_empty() {
        return Ok(0);
    }
    let st = Value::Array(std::mem::take(statements));
    let ev = Value::Array(std::mem::take(events));
    let n: i64 = client
        .query_one("SELECT pg_profiler_trace_append($1::bigint, $2::jsonb, $3::jsonb)", &[&id, &st, &ev])
        .await
        .map_err(action_error)?
        .get(0);
    Ok(n as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_leave_out_what_is_not_set() {
        let f = Filter { text: Some("x".into()), min_ms: Some(5.0), ..Default::default() };
        assert_eq!(f.json(), json!({ "text": "x", "min_ms": 5.0 }));
        assert_eq!(Filter::default().json(), json!({}));
    }

    #[test]
    fn query_strings_fill_the_filter() {
        let q: Page = serde_json::from_value(json!({})).unwrap();
        assert_eq!(q.filter().json(), json!({}));
        let uri: axum::http::Uri = "/x?text=a+b&min_ms=5&errors_only=true&top_level_only=false&cmd=&after=3".parse().unwrap();
        let axum::extract::Query(q) = axum::extract::Query::<Page>::try_from_uri(&uri).unwrap();
        assert_eq!(q.filter().json(), json!({ "text": "a b", "min_ms": 5.0, "errors_only": true }));
        assert_eq!(q.after, Some(3));
    }

    #[test]
    fn file_names_are_plain() {
        assert_eq!(file_name(3, "night run: \"orders\""), "pg_profiler_trace_3_night_run___orders_.ndjson");
    }

    #[test]
    fn lines_have_a_type() {
        let (k, v) = parse_line(r#"{"type":"statement","seq":1}"#).unwrap().unwrap();
        assert_eq!(k, "statement");
        assert_eq!(v, json!({ "seq": 1 }));
        assert!(parse_line("  ").unwrap().is_none());
        assert!(parse_line(r#"{"seq":1}"#).is_err());
        assert!(parse_line("nope").is_err());
    }
}
