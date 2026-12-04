//! Forcing and un-forcing a plan on behalf of the automatic correction, in a short-lived
//! background worker that is connected to the database of the query.
//!
//! The directions for the planner are built from the catalogs of that database (index
//! schemas, the `pg_hint_plan` hint table), and the archiver is connected to the archive
//! database, so it cannot do this itself. The request (a small JSON document, which holds
//! the stored plan) travels in a dynamic shared memory segment; the answer comes back in the
//! same segment once the worker has exited.

use crate::archiver::in_transaction;
use pgrx::bgworkers::{BackgroundWorker, BackgroundWorkerBuilder, SignalWakeFlags};
use pgrx::prelude::*;
use serde_json::{json, Value};

/// Bytes at the start of the segment: the length of the request.
const HEAD: usize = 8;
/// Room for the answer: a status word, a length and the text.
const MSG: usize = 1024;
const RESULT: usize = 8 + MSG;

const ANSWER_NONE: u32 = 0;
const ANSWER_OK: u32 = 1;
const ANSWER_ERROR: u32 = 2;

fn pad(n: usize) -> usize {
    (n + 7) & !7
}

fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Force the stored plan `plan` (JSON) as plan `plan_id` of the query in database `dbid`.
/// Returns the directions that were given to the planner.
pub fn force(schema: &str, dbid: u32, queryid: i64, plan_id: i64, plan: &str) -> Result<String, String> {
    call(
        dbid,
        json!({"op": "force", "schema": schema, "queryid": queryid, "plan_id": plan_id, "plan": plan}),
    )
}

/// Stop forcing the plan of the query in database `dbid`.
pub fn unforce(schema: &str, dbid: u32, queryid: i64) -> Result<String, String> {
    call(dbid, json!({"op": "unforce", "schema": schema, "queryid": queryid}))
}

fn call(dbid: u32, request: Value) -> Result<String, String> {
    let body = request.to_string().into_bytes();
    let size = HEAD + pad(body.len()) + RESULT;
    unsafe {
        // flag 1: return NULL instead of an error when there are no segment slots left
        let seg = pg_sys::dsm_create(size, 1);
        if seg.is_null() {
            return Err("no shared memory segment is available for the request".to_string());
        }
        let base = pg_sys::dsm_segment_address(seg) as *mut u8;
        std::ptr::write_bytes(base, 0, size);
        std::ptr::copy_nonoverlapping((body.len() as u64).to_ne_bytes().as_ptr(), base, HEAD);
        std::ptr::copy_nonoverlapping(body.as_ptr(), base.add(HEAD), body.len());
        let handle = pg_sys::dsm_segment_handle(seg);

        let started = BackgroundWorkerBuilder::new("pg_profiler corrector")
            .set_type("pg_profiler corrector")
            .set_library("pg_profiler")
            .set_function("pg_profiler_corrector_main")
            .set_argument(Some(pg_sys::Datum::from(handle as usize)))
            .set_extra(&dbid.to_string())
            .set_notify_pid(pg_sys::MyProcPid)
            .enable_spi_access()
            .set_restart_time(None)
            .load_dynamic();
        let outcome = match started {
            Err(_) => Err("no background worker slot is free (see max_worker_processes)".to_string()),
            Ok(worker) => {
                // A worker that is done before the first wait reports "stopped" there; the answer
                // in the segment says how it went either way.
                let _ = worker.wait_for_startup();
                let _ = worker.wait_for_shutdown();
                Ok(())
            }
        };
        let answer = read_answer(base, pad(body.len()));
        pg_sys::dsm_detach(seg);
        outcome?;
        match answer {
            Some((true, msg)) => Ok(msg),
            Some((false, msg)) => Err(msg),
            None => Err(format!(
                "the worker ended without an answer (is database {dbid} still there, and does it have pg_profiler?)"
            )),
        }
    }
}

unsafe fn read_answer(base: *mut u8, body_padded: usize) -> Option<(bool, String)> {
    unsafe {
        let at = base.add(HEAD + body_padded);
        let status = (at as *const u32).read_unaligned();
        let len = (at.add(4) as *const u32).read_unaligned() as usize;
        if status == ANSWER_NONE {
            return None;
        }
        let len = len.min(MSG);
        let text = String::from_utf8_lossy(std::slice::from_raw_parts(at.add(8), len)).into_owned();
        Some((status == ANSWER_OK, text))
    }
}

/// Run the request. Errors come back as their message.
fn execute(request: &Value) -> Result<String, String> {
    let schema = request["schema"].as_str().unwrap_or("public");
    let queryid = request["queryid"].as_i64().ok_or("the request has no query id")?;
    let s = quote_ident(schema);
    // Do not wait for a lock for long; the archiver is waiting for this worker.
    Spi::run("SELECT set_config('lock_timeout', '10s', true), set_config('statement_timeout', '60s', true)")
        .map_err(|e| e.to_string())?;
    match request["op"].as_str() {
        Some("force") => {
            let plan_id = request["plan_id"].as_i64().ok_or("the request has no plan id")?;
            let plan = request["plan"].as_str().ok_or("the request has no plan")?;
            Spi::get_one_with_args::<String>(
                &format!("SELECT {s}.pg_profiler_force_plan($1, $2, $3)"),
                &[queryid.into(), plan_id.into(), plan.into()],
            )
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no directions returned".to_string())
        }
        Some("unforce") => Spi::get_one_with_args::<bool>(
            &format!("SELECT {s}.pg_profiler_unforce($1)"),
            &[queryid.into()],
        )
        .map_err(|e| e.to_string())?
        .map(|b| b.to_string())
        .ok_or_else(|| "no answer".to_string()),
        _ => Err("unknown request".to_string()),
    }
}

/// Write the answer into the segment of `handle`.
fn answer(handle: u32, ok: bool, msg: &str) {
    let r = in_transaction(|| unsafe {
        let seg = pg_sys::dsm_attach(handle);
        if seg.is_null() {
            return;
        }
        let base = pg_sys::dsm_segment_address(seg) as *mut u8;
        let mut len = [0u8; 8];
        std::ptr::copy_nonoverlapping(base, len.as_mut_ptr(), HEAD);
        let at = base.add(HEAD + pad(u64::from_ne_bytes(len) as usize));
        let mut n = msg.len().min(MSG);
        while !msg.is_char_boundary(n) {
            n -= 1;
        }
        std::ptr::copy_nonoverlapping(msg.as_ptr(), at.add(8), n);
        (at.add(4) as *mut u32).write_unaligned(n as u32);
        (at as *mut u32).write_unaligned(if ok { ANSWER_OK } else { ANSWER_ERROR });
        pg_sys::dsm_detach(seg);
    });
    if let Err(e) = r {
        pgrx::log!("pg_profiler corrector: could not write the answer: {e}");
    }
}

#[no_mangle]
#[pg_guard]
pub extern "C-unwind" fn pg_profiler_corrector_main(arg: pg_sys::Datum) {
    BackgroundWorker::attach_signal_handlers(SignalWakeFlags::SIGTERM);
    let dbid: u32 = BackgroundWorker::get_extra().parse().unwrap_or(0);
    let handle = arg.value() as u32;
    BackgroundWorker::connect_worker_to_spi_by_oid(Some(pg_sys::Oid::from(dbid)), None);

    // Read the request in one transaction, run it in another, so that the segment is not
    // attached while the request runs (and an abort cannot lose the way to answer).
    let request = in_transaction(|| unsafe {
        let seg = pg_sys::dsm_attach(handle);
        if seg.is_null() {
            return None;
        }
        let base = pg_sys::dsm_segment_address(seg) as *mut u8;
        let mut len = [0u8; 8];
        std::ptr::copy_nonoverlapping(base, len.as_mut_ptr(), HEAD);
        let n = u64::from_ne_bytes(len) as usize;
        let body = std::slice::from_raw_parts(base.add(HEAD), n).to_vec();
        pg_sys::dsm_detach(seg);
        serde_json::from_slice::<Value>(&body).ok()
    });
    let Ok(Some(request)) = request else {
        answer(handle, false, "the request could not be read");
        return;
    };
    match in_transaction(|| execute(&request)).and_then(|r| r) {
        Ok(msg) => answer(handle, true, &msg),
        Err(e) => answer(handle, false, &e),
    }
}
