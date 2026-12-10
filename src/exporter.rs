//! The OTLP exporter: a background worker that reads the statement buffer and sends each recorded
//! execution as an OpenTelemetry span to a collector (OTLP/HTTP, protobuf), without ever making a
//! backend wait: it only reads the buffer like any viewer, and when it falls behind the buffer
//! overwrites what it has not sent yet (counted as dropped).
//!
//! It connects to the archive database, only to look up database and role names. Its counters
//! live in shared memory (`pg_profiler_export_info()`), so they survive a restart of the worker,
//! which also continues from where it was. Only plain `http://` endpoints are supported (no TLS
//! library is built in): send to a collector next to the server, and let that one use TLS.

use crate::otlp::{self, Names};
use crate::record::TraceRecord;
use crate::{archiver, gucs, ring};
use pgrx::bgworkers::{BackgroundWorker, BackgroundWorkerBuilder, BgWorkerStartTime, SignalWakeFlags};
use pgrx::prelude::*;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

// ------------------------------------------------------------------ shared state

/// Bytes of the region in shared memory.
pub const REGION_SIZE: usize = 256;
const MSG_WORDS: usize = 20;

#[repr(C)]
pub struct State {
    /// Statements sent, statements dropped (overwritten before they were read, or given up on),
    /// failed requests, and requests that succeeded.
    exported: AtomicU64,
    dropped: AtomicU64,
    errors: AtomicU64,
    batches: AtomicU64,
    /// The sequence number of the last statement handled; `i64::MIN` until the worker started.
    last_seq: AtomicI64,
    /// `TimestampTz` of the last successful and the last failed request, and of the last loop.
    last_success: AtomicI64,
    last_error: AtomicI64,
    last_cycle: AtomicI64,
    /// The last error message, packed into words (may be torn when read while written).
    message: [AtomicU64; MSG_WORDS],
}

const _: () = assert!(std::mem::size_of::<State>() <= REGION_SIZE);

pub fn init(base: *mut u8) {
    unsafe {
        std::ptr::write_bytes(base, 0, REGION_SIZE);
        (*(base as *mut State)).last_seq.store(i64::MIN, Ordering::Relaxed);
    }
}

fn state() -> Option<&'static State> {
    let p = ring::export_region();
    if p.is_null() {
        None
    } else {
        Some(unsafe { &*(p as *const State) })
    }
}

impl State {
    fn set_message(&self, text: &str) {
        let mut bytes = [0u8; MSG_WORDS * 8];
        let n = text.len().min(bytes.len() - 1);
        // cut on a character boundary
        let n = (0..=n).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
        bytes[..n].copy_from_slice(&text.as_bytes()[..n]);
        for (i, w) in self.message.iter().enumerate() {
            w.store(u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap()), Ordering::Relaxed);
        }
    }
    fn message(&self) -> Option<String> {
        let mut bytes = Vec::with_capacity(MSG_WORDS * 8);
        for w in &self.message {
            bytes.extend_from_slice(&w.load(Ordering::Relaxed).to_le_bytes());
        }
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        if end == 0 {
            None
        } else {
            Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
        }
    }
}

fn now() -> i64 {
    unsafe { pg_sys::GetCurrentTimestamp() }
}

// ------------------------------------------------------------------ the worker

const RETRIES: usize = 3;

pub fn register() {
    if !gucs::OTLP_ENABLED.get() {
        return;
    }
    BackgroundWorkerBuilder::new("pg_profiler exporter")
        .set_type("pg_profiler exporter")
        .set_library("pg_profiler")
        .set_function("pg_profiler_exporter_main")
        .enable_spi_access()
        // statements run on hot standbys too
        .set_start_time(BgWorkerStartTime::ConsistentState)
        .set_restart_time(Some(Duration::from_secs(10)))
        .load();
}

fn log(msg: &str) {
    pgrx::log!("pg_profiler exporter: {msg}");
}

fn text_setting(g: &gucs::StringGuc, default: &str) -> String {
    g.get().map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| default.to_string())
}

/// `k=v,k=v` into header pairs.
pub fn parse_headers(s: &str) -> Vec<(String, String)> {
    s.split(',')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            let (k, v) = (k.trim(), v.trim());
            (!k.is_empty()).then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// The endpoint without credentials a URL may carry (`http://user:secret@host` shows as `http://host`).
pub fn display_endpoint(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let host_start = rest.find('@').filter(|&i| !rest[..i].contains('/')).map_or(0, |i| i + 1);
            format!("{scheme}://{}", &rest[host_start..])
        }
        None => url.to_string(),
    }
}

fn host_name() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len() - 1) } == 0;
    if ok {
        String::from_utf8_lossy(&buf[..buf.iter().position(|&b| b == 0).unwrap_or(0)]).into_owned()
    } else {
        "localhost".to_string()
    }
}

/// Database and role names, for the spans. Failing to read them only costs the names.
fn refresh_names(names: &mut Names) {
    let r = archiver::in_transaction(|| -> Result<Names, String> {
        let mut n = Names::default();
        Spi::connect(|c| {
            for r in c.select("SELECT oid::int8, datname::text FROM pg_database", None, &[])? {
                if let (Some(oid), Some(name)) = (r.get::<i64>(1)?, r.get::<String>(2)?) {
                    n.databases.insert(oid as u32, name);
                }
            }
            for r in c.select("SELECT oid::int8, rolname::text FROM pg_roles", None, &[])? {
                if let (Some(oid), Some(name)) = (r.get::<i64>(1)?, r.get::<String>(2)?) {
                    n.roles.insert(oid as u32, name);
                }
            }
            Ok::<_, pgrx::spi::Error>(())
        })
        .map_err(|e| e.to_string())?;
        Ok(n)
    });
    match r {
        Ok(Ok(n)) => *names = n,
        Ok(Err(e)) | Err(e) => log(&format!("cannot read names: {e}")),
    }
}

enum Sent {
    Ok,
    /// Worth trying again (the collector is down or busy).
    Retry(String),
    /// The collector refused the data: trying again will not help.
    Refused(String),
}

fn send(endpoint: &str, headers: &[(String, String)], body: &[u8], timeout: Duration) -> Sent {
    let url = format!("{}/v1/traces", endpoint.trim_end_matches('/'));
    let mut req = ureq::AgentBuilder::new().timeout(timeout).build().post(&url).set("Content-Type", "application/x-protobuf");
    for (k, v) in headers {
        req = req.set(k, v);
    }
    match req.send_bytes(body) {
        Ok(_) => Sent::Ok,
        Err(ureq::Error::Status(code, _)) if code == 429 || code >= 500 => Sent::Retry(format!("the collector answered {code}")),
        Err(ureq::Error::Status(code, _)) => Sent::Refused(format!("the collector refused the spans ({code})")),
        Err(e) => Sent::Retry(e.to_string()),
    }
}

#[no_mangle]
#[pg_guard]
pub extern "C-unwind" fn pg_profiler_exporter_main(_arg: pg_sys::Datum) {
    BackgroundWorker::attach_signal_handlers(SignalWakeFlags::SIGHUP | SignalWakeFlags::SIGTERM);
    let db = gucs::ARCHIVE_DATABASE.get().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let db = if db.is_empty() { "postgres".to_string() } else { db };
    BackgroundWorker::connect_worker_to_spi(Some(&db), None);
    let Some(st) = state() else { return };
    log(&format!("started, sending to {}", display_endpoint(&text_setting(&gucs::OTLP_ENDPOINT, "http://localhost:4318"))));

    let mut names = Names::default();
    let mut names_at = 0i64;
    let ring = ring::stmt_ring();
    if st.last_seq.load(Ordering::Relaxed) == i64::MIN {
        // only what is recorded from now on
        st.last_seq.store(ring.stats().next_seq - 1, Ordering::Relaxed);
    }
    let host = host_name();

    loop {
        let interval = Duration::from_millis(gucs::OTLP_EXPORT_INTERVAL_MS.get().max(10) as u64);
        if !BackgroundWorker::wait_latch(Some(interval)) {
            break;
        }
        if BackgroundWorker::sighup_received() {
            unsafe { pg_sys::ProcessConfigFile(pg_sys::GucContext::PGC_SIGHUP) };
        }
        st.last_cycle.store(now(), Ordering::Relaxed);
        if now() - names_at > 60_000_000 {
            names_at = now();
            refresh_names(&mut names);
        }
        let endpoint = text_setting(&gucs::OTLP_ENDPOINT, "http://localhost:4318");
        let headers = parse_headers(&text_setting(&gucs::OTLP_HEADERS, ""));
        let service = text_setting(&gucs::OTLP_SERVICE_NAME, "postgresql");
        let opts = otlp::Options { service_name: &service, host_name: &host, include_query_text: gucs::OTLP_INCLUDE_QUERY_TEXT.get() };
        let timeout = Duration::from_millis(gucs::OTLP_TIMEOUT_MS.get().max(100) as u64);
        let batch = gucs::OTLP_BATCH_SIZE.get().max(1) as usize;

        // send until caught up (a few batches per cycle at most)
        for _ in 0..8 {
            let after = st.last_seq.load(Ordering::Relaxed);
            let rows: Vec<(TraceRecord, Vec<u8>)> = ring.since(after, batch);
            let Some(first) = rows.first().map(|(r, _)| r.seq as i64) else { break };
            let last = rows.last().map(|(r, _)| r.seq as i64).unwrap_or(first);
            // the buffer wrapped before we read these
            if first > after + 1 {
                st.dropped.fetch_add((first - after - 1) as u64, Ordering::Relaxed);
            }
            let (body, n) = otlp::export_request(&rows, &names, &opts);
            let mut outcome = if n == 0 { Sent::Ok } else { send(&endpoint, &headers, &body, timeout) };
            let mut attempt = 1;
            while let Sent::Retry(msg) = &outcome {
                st.errors.fetch_add(1, Ordering::Relaxed);
                st.last_error.store(now(), Ordering::Relaxed);
                st.set_message(msg);
                if attempt >= RETRIES || !BackgroundWorker::wait_latch(Some(Duration::from_millis(500 << attempt))) {
                    break;
                }
                attempt += 1;
                outcome = send(&endpoint, &headers, &body, timeout);
            }
            match outcome {
                Sent::Ok => {
                    st.exported.fetch_add(n as u64, Ordering::Relaxed);
                    st.batches.fetch_add(1, Ordering::Relaxed);
                    st.last_success.store(now(), Ordering::Relaxed);
                    st.last_seq.store(last, Ordering::Relaxed);
                }
                Sent::Retry(_) => {
                    // the collector stays away: give the batch up rather than hold on to it, so
                    // that the worker never falls behind for good
                    st.dropped.fetch_add(n as u64, Ordering::Relaxed);
                    st.last_seq.store(last, Ordering::Relaxed);
                    break;
                }
                Sent::Refused(msg) => {
                    st.errors.fetch_add(1, Ordering::Relaxed);
                    st.dropped.fetch_add(n as u64, Ordering::Relaxed);
                    st.last_error.store(now(), Ordering::Relaxed);
                    st.set_message(&msg);
                    st.last_seq.store(last, Ordering::Relaxed);
                }
            }
            if rows.len() < batch {
                break;
            }
        }
    }
    log("stopped");
}

// ------------------------------------------------------------------ SQL

fn ts(v: i64) -> Option<TimestampWithTimeZone> {
    if v == 0 {
        None
    } else {
        TimestampWithTimeZone::try_from(v).ok()
    }
}

/// The state of the OTLP exporter: whether it is switched on and running, where it sends, and how
/// many statements it sent, lost and failed to send.
#[pg_extern(name = "pg_profiler_export_info")]
#[allow(clippy::type_complexity)]
fn pg_profiler_export_info_rows() -> TableIterator<
    'static,
    (
        name!(enabled, bool),
        name!(running, bool),
        name!(endpoint, Option<String>),
        name!(exported, i64),
        name!(dropped, i64),
        name!(errors, i64),
        name!(batches, i64),
        name!(pending, i64),
        name!(last_success, Option<TimestampWithTimeZone>),
        name!(last_error, Option<TimestampWithTimeZone>),
        name!(last_error_message, Option<String>),
    ),
> {
    ring::ensure_ready();
    let enabled = gucs::OTLP_ENABLED.get();
    let st = state().expect("shared memory is attached");
    let last_seq = st.last_seq.load(Ordering::Relaxed);
    let head = ring::stmt_ring().stats().next_seq;
    let pending = if last_seq == i64::MIN { 0 } else { (head - 1 - last_seq).max(0) };
    // the worker wakes at least every interval, so a recent cycle means it runs
    let running = enabled && now() - st.last_cycle.load(Ordering::Relaxed) < 10_000_000 + 2_000 * i64::from(gucs::OTLP_EXPORT_INTERVAL_MS.get());
    let endpoint = enabled.then(|| display_endpoint(&text_setting(&gucs::OTLP_ENDPOINT, "http://localhost:4318")));
    TableIterator::once((
        enabled,
        running,
        endpoint,
        st.exported.load(Ordering::Relaxed) as i64,
        st.dropped.load(Ordering::Relaxed) as i64,
        st.errors.load(Ordering::Relaxed) as i64,
        st.batches.load(Ordering::Relaxed) as i64,
        pending,
        ts(st.last_success.load(Ordering::Relaxed)),
        ts(st.last_error.load(Ordering::Relaxed)),
        st.message(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers() {
        assert_eq!(
            parse_headers("Authorization=Bearer abc, x-team = db,,bad,=x"),
            vec![("Authorization".to_string(), "Bearer abc".to_string()), ("x-team".to_string(), "db".to_string())]
        );
        assert!(parse_headers("").is_empty());
    }

    #[test]
    fn endpoints_hide_credentials() {
        assert_eq!(display_endpoint("http://user:secret@collector:4318"), "http://collector:4318");
        assert_eq!(display_endpoint("http://collector:4318/a@b"), "http://collector:4318/a@b");
        assert_eq!(display_endpoint("collector:4318"), "collector:4318");
    }
}
