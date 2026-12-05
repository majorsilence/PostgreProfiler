//! Plan control: forced plans, query hints and the automatic plan correction.
//!
//! Reading goes through the reader connection. Forced plans and hints are kept in shared
//! memory and listed for every database; the correction attempts are in the archive database.
//!
//! Changing a hint or a forced plan has to happen in the query's own database: both belong to
//! the database they are set in, plan advice names indexes as that database knows them, and
//! `pg_hint_plan` keeps its hints in a table there. So the admin connection string is reused
//! with that database's name (one small pool per database, made when first needed). The
//! extension must be installed in that database, and the admin role must be allowed to connect.

use crate::api::{admin_pool, require_admin, AppState};
use crate::auth::Session;
use crate::db;
use crate::error::ApiError;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use deadpool_postgres::{Pool, PoolError};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

type Shared = Arc<AppState>;

/// At most this many databases get a pool of their own; beyond it the cache starts over.
const MAX_TARGETS: usize = 32;

/// A query or plan id from the browser: a number, or a string when it is beyond 2^53.
#[derive(Deserialize, Clone)]
#[serde(untagged)]
pub enum Id {
    Num(i64),
    Text(String),
}

impl Id {
    fn get(&self, name: &str) -> Result<i64, ApiError> {
        match self {
            Id::Num(n) => Ok(*n),
            Id::Text(t) => t
                .trim()
                .parse::<i64>()
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, format!("{name} is not a number"))),
        }
    }
}

/// What the installed extension has: hints came in 0.3.0, forcing in 0.4.0 and the
/// correction log in 0.5.0.
const FEATURES: &str = "SELECT to_regprocedure('pg_profiler_hints()') IS NOT NULL AS hints, \
                               to_regprocedure('pg_profiler_forced()') IS NOT NULL AS forcing, \
                               to_regclass('pg_profiler_corrections') IS NOT NULL AS corrections";

fn flag(v: &Value, name: &str) -> bool {
    v.get(name).and_then(Value::as_bool).unwrap_or(false)
}

/// Everything on the plan control page: forced plans, hints, recent correction attempts,
/// the correction settings and whether the back end for forcing is loaded.
pub async fn overview(State(s): State<Shared>) -> Result<Json<Value>, ApiError> {
    let features = db::one(&s.reader, FEATURES, &[]).await?;
    let forced = if flag(&features, "forcing") {
        db::rows(
            &s.reader,
            "SELECT f.*, q.query FROM pg_profiler_forced() f \
               LEFT JOIN pg_profiler_queries q ON q.dbid = f.dbid AND q.queryid = f.queryid \
              ORDER BY f.created DESC NULLS LAST, f.queryid",
            &[],
        )
        .await?
    } else {
        Value::Null
    };
    let hints = if flag(&features, "hints") {
        db::rows(
            &s.reader,
            "SELECT h.*, q.query FROM pg_profiler_hints() h \
               LEFT JOIN pg_profiler_queries q ON q.dbid = h.dbid AND q.queryid = h.queryid \
              ORDER BY h.created DESC NULLS LAST, h.queryid",
            &[],
        )
        .await?
    } else {
        Value::Null
    };
    let corrections = if flag(&features, "corrections") {
        db::rows(
            &s.reader,
            "SELECT c.*, d.datname AS database FROM pg_profiler_corrections c \
               LEFT JOIN pg_database d ON d.oid = c.dbid ORDER BY c.id DESC LIMIT 200",
            &[],
        )
        .await?
    } else {
        Value::Null
    };
    let settings = db::rows(
        &s.reader,
        "SELECT name, setting, unit, short_desc FROM pg_settings \
          WHERE name = 'pg_profiler.auto_correction' OR name LIKE 'pg_profiler.correction%' \
             OR name LIKE 'pg_profiler.force%' ORDER BY name",
        &[],
    )
    .await?;
    let backend = db::one(
        &s.reader,
        "SELECT current_setting('server_version_num')::int >= 190000 AS pg19, \
                current_setting('pg_plan_advice.advice', true) IS NOT NULL AS plan_advice, \
                current_setting('pg_hint_plan.enable_hint_table', true) IS NOT NULL AS pg_hint_plan",
        &[],
    )
    .await?;
    Ok(Json(json!({
        "features": features,
        "forced": forced,
        "hints": hints,
        "corrections": corrections,
        "settings": settings,
        "backend": backend,
    })))
}

#[derive(Deserialize)]
pub struct QueryRef {
    dbid: String,
    queryid: String,
}

fn query_ref(q: &QueryRef) -> Result<(u32, i64), ApiError> {
    let dbid =
        q.dbid.parse::<u32>().map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "dbid is not an OID"))?;
    let queryid = Id::Text(q.queryid.clone()).get("queryid")?;
    Ok((dbid, queryid))
}

/// The forced plan, the hint and the correction attempts of one query.
pub async fn query(State(s): State<Shared>, Query(q): Query<QueryRef>) -> Result<Json<Value>, ApiError> {
    let (dbid, queryid) = query_ref(&q)?;
    let features = db::one(&s.reader, FEATURES, &[]).await?;
    let forced = if flag(&features, "forcing") {
        db::one(
            &s.reader,
            "SELECT * FROM pg_profiler_forced() WHERE dbid = $1::oid AND queryid = $2::bigint",
            &[&dbid, &queryid],
        )
        .await?
    } else {
        Value::Null
    };
    let hint = if flag(&features, "hints") {
        db::one(
            &s.reader,
            "SELECT * FROM pg_profiler_hints() WHERE dbid = $1::oid AND queryid = $2::bigint",
            &[&dbid, &queryid],
        )
        .await?
    } else {
        Value::Null
    };
    let corrections = if flag(&features, "corrections") {
        db::rows(
            &s.reader,
            "SELECT * FROM pg_profiler_corrections WHERE dbid = $1::oid AND queryid = $2::bigint \
              ORDER BY id DESC LIMIT 20",
            &[&dbid, &queryid],
        )
        .await?
    } else {
        Value::Array(vec![])
    };
    Ok(Json(json!({ "features": features, "forced": forced, "hint": hint, "corrections": corrections })))
}

// ------------------------------------------------------------------ changes

/// An error of an admin action. The admin may see what the database said (it explains
/// what is missing: a library that is not loaded, a setting that is not allowed, ...).
pub(crate) fn action_error(e: tokio_postgres::Error) -> ApiError {
    match e.as_db_error() {
        Some(d) => {
            tracing::info!("admin action refused by the database: {}", d.message());
            let mut msg = d.message().to_string();
            if let Some(h) = d.hint() {
                msg.push_str(&format!(" ({h})"));
            }
            ApiError::new(StatusCode::BAD_REQUEST, msg)
        }
        None => ApiError::db(e),
    }
}

fn connect_error(database: &str, e: PoolError) -> ApiError {
    if let PoolError::Backend(b) = &e {
        if let Some(d) = b.as_db_error() {
            tracing::warn!("cannot connect to database {database}: {}", d.message());
            return ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("could not connect to database {database} with the admin connection: {}", d.message()),
            );
        }
    }
    tracing::warn!("cannot connect to database {database}: {e}");
    ApiError::new(StatusCode::BAD_GATEWAY, format!("could not connect to database {database} with the admin connection"))
}

/// A pool of admin connections to the database with this OID, and its name.
async fn target(s: &AppState, dbid: u32) -> Result<(Pool, String), ApiError> {
    let admin = admin_pool(s)?;
    let row = db::one(
        admin,
        "SELECT datname::text AS name, datallowconn AS allowed, datname = current_database() AS here \
           FROM pg_database WHERE oid = $1::oid",
        &[&dbid],
    )
    .await?;
    let Some(name) = row.get("name").and_then(Value::as_str).map(str::to_string) else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, format!("there is no database with OID {dbid} any more")));
    };
    if !flag(&row, "allowed") {
        return Err(ApiError::new(StatusCode::CONFLICT, format!("database {name} does not accept connections")));
    }
    if flag(&row, "here") {
        return Ok((admin.clone(), name));
    }
    let Some(mut cfg) = s.admin_cfg.clone() else {
        return Err(ApiError::new(StatusCode::NOT_IMPLEMENTED, "no admin database connection is configured"));
    };
    let mut targets = s.targets.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(p) = targets.get(&dbid) {
        return Ok((p.clone(), name));
    }
    cfg.dbname(&name);
    let pool = db::pool_from(cfg, 2).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if targets.len() >= MAX_TARGETS {
        targets.clear();
    }
    targets.insert(dbid, pool.clone());
    Ok((pool, name))
}

/// Call a function of the extension in the database with this OID; `call` is the call
/// without the schema, for example `pg_profiler_unforce($1::bigint)`.
async fn call_in(
    s: &AppState,
    dbid: u32,
    call: &str,
    params: db::Params<'_>,
) -> Result<(Value, String), ApiError> {
    let (pool, database) = target(s, dbid).await?;
    let client = pool.get().await.map_err(|e| connect_error(&database, e))?;
    let schema = client
        .query_opt(
            "SELECT quote_ident(n.nspname::text) FROM pg_extension e \
               JOIN pg_namespace n ON n.oid = e.extnamespace WHERE e.extname = 'pg_profiler'",
            &[],
        )
        .await
        .map_err(action_error)?
        .map(|r| r.get::<_, String>(0));
    let Some(schema) = schema else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "pg_profiler is not installed in database {database}: run CREATE EXTENSION pg_profiler there \
                 to force plans or set hints for its queries"
            ),
        ));
    };
    let row = client.query_one(&format!("SELECT to_jsonb({schema}.{call})"), params).await.map_err(action_error)?;
    Ok((row.get::<_, Option<Value>>(0).unwrap_or(Value::Null), database))
}

#[derive(Deserialize)]
pub struct ForceBody {
    dbid: u32,
    queryid: Id,
    plan_id: Id,
}

/// Force a stored plan: the newest copy of it in the archive or the plan buffer, which must be
/// JSON (`pg_profiler.plan_format = 'json'`).
pub async fn force(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Json(b): Json<ForceBody>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let (queryid, plan_id) = (b.queryid.get("queryid")?, b.plan_id.get("plan_id")?);
    let stored = db::one(
        &s.reader,
        "SELECT plan, format FROM ( \
           SELECT plan, format, last_seen AS ts, 0 AS src FROM pg_profiler_hist_plans \
            WHERE dbid = $1::oid AND queryid = $2::bigint AND plan_id = $3::bigint \
           UNION ALL \
           SELECT plan, format, ts, 1 FROM pg_profiler_plans(2000) \
            WHERE dbid = $1::oid AND queryid = $2::bigint AND plan_id = $3::bigint AND NOT has_actuals) x \
         ORDER BY format = 'json' DESC, src, ts DESC LIMIT 1",
        &[&b.dbid, &queryid, &plan_id],
    )
    .await?;
    let Some(plan) = stored.get("plan").and_then(Value::as_str).map(str::to_string) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "this plan is no longer stored (the plan buffer is small and the history keeps a limited number per query)",
        ));
    };
    if stored.get("format").and_then(Value::as_str) != Some("json") {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this plan is stored as text, and forcing needs it in JSON: set pg_profiler.plan_format = 'json' \
             and force it once the query has run with this plan again",
        ));
    }
    let (directions, database) = call_in(
        &s,
        b.dbid,
        "pg_profiler_force_plan($1::bigint, $2::bigint, $3::text)",
        &[&queryid, &plan_id, &plan],
    )
    .await?;
    tracing::info!("{} forced plan {plan_id} of query {queryid} in database {database}: {directions}", session.user);
    Ok(Json(json!({ "directions": directions, "database": database })))
}

#[derive(Deserialize)]
pub struct QueryBody {
    dbid: u32,
    queryid: Id,
}

pub async fn unforce(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Json(b): Json<QueryBody>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let queryid = b.queryid.get("queryid")?;
    let (removed, database) = call_in(&s, b.dbid, "pg_profiler_unforce($1::bigint)", &[&queryid]).await?;
    tracing::info!("{} un-forced the plan of query {queryid} in database {database}: {removed}", session.user);
    Ok(Json(json!({ "removed": removed })))
}

#[derive(Deserialize)]
pub struct HintBody {
    dbid: u32,
    queryid: Id,
    hints: String,
}

pub async fn hint_set(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Json(b): Json<HintBody>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let queryid = b.queryid.get("queryid")?;
    let hints = b.hints.trim().to_string();
    if hints.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "no settings given (to remove the hint, use Remove)"));
    }
    let (stored, database) =
        call_in(&s, b.dbid, "pg_profiler_hint_set($1::bigint, $2::text)", &[&queryid, &hints]).await?;
    tracing::info!("{} set the hint of query {queryid} in database {database}: {stored}", session.user);
    Ok(Json(json!({ "hints": stored })))
}

pub async fn hint_remove(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Json(b): Json<QueryBody>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let queryid = b.queryid.get("queryid")?;
    let (removed, database) = call_in(&s, b.dbid, "pg_profiler_hint_remove($1::bigint)", &[&queryid]).await?;
    tracing::info!("{} removed the hint of query {queryid} in database {database}: {removed}", session.user);
    Ok(Json(json!({ "removed": removed })))
}

#[derive(Deserialize)]
pub struct CorrectBody {
    dry_run: Option<bool>,
}

/// Run one round of the automatic plan correction now, on the history of the admin
/// connection's database (which should be the archive database).
pub async fn correct(
    State(s): State<Shared>,
    Extension(session): Extension<Session>,
    Json(b): Json<CorrectBody>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&session)?;
    let dry_run = b.dry_run.unwrap_or(true);
    let client = admin_pool(&s)?.get().await.map_err(ApiError::db)?;
    let row = client
        .query_one(
            "SELECT coalesce(jsonb_agg(to_jsonb(t)), '[]'::jsonb) FROM pg_profiler_auto_correct($1::bool) t",
            &[&dry_run],
        )
        .await
        .map_err(action_error)?;
    let mut actions = row.get::<_, Value>(0);
    db::stringify_big(&mut actions);
    let n = actions.as_array().map_or(0, Vec::len);
    tracing::info!("{} ran a plan correction round (dry run: {dry_run}): {n} actions", session.user);
    Ok(Json(json!({ "dry_run": dry_run, "actions": actions })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_come_as_numbers_or_strings() {
        let v: Id = serde_json::from_str("42").unwrap();
        assert_eq!(v.get("q").unwrap(), 42);
        let v: Id = serde_json::from_str("\"-8886085649470066503\"").unwrap();
        assert_eq!(v.get("q").unwrap(), -8886085649470066503);
        let v: Id = serde_json::from_str("\"1; DROP TABLE x\"").unwrap();
        assert!(v.get("q").is_err());
    }

    #[test]
    fn a_force_request_is_read() {
        let b: ForceBody =
            serde_json::from_str(r#"{"dbid": 5, "queryid": "-8886085649470066503", "plan_id": 12}"#).unwrap();
        assert_eq!(b.dbid, 5);
        assert_eq!(b.queryid.get("queryid").unwrap(), -8886085649470066503);
        assert_eq!(b.plan_id.get("plan_id").unwrap(), 12);
        assert!(serde_json::from_str::<ForceBody>(r#"{"dbid": -1, "queryid": 1, "plan_id": 1}"#).is_err());
    }

    #[test]
    fn query_refs_are_checked() {
        let ok = QueryRef { dbid: "16384".into(), queryid: "-1".into() };
        assert_eq!(query_ref(&ok).unwrap(), (16384, -1));
        let bad = QueryRef { dbid: "x".into(), queryid: "1".into() };
        assert!(query_ref(&bad).is_err());
    }
}
