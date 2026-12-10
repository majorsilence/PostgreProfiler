//! Per-backend state. Backends are single-threaded, so plain `thread_local!`
//! cells are enough; nothing here is shared with other backends.

use crate::gucs::{self, TrackLevel};
use crate::record::{copy_into, SpanIds, TraceRecord, APP_NAME_LEN, CLIENT_ADDR_LEN};
use pgrx::pg_sys;
use std::cell::{Cell, RefCell};

/// What we remember about a tracked statement between `ExecutorStart` and
/// `ExecutorEnd` (or an error).
#[derive(Clone, Copy)]
pub struct StartInfo {
    /// Address of the `QueryDesc` (0 for utility statements); only compared,
    /// never dereferenced.
    pub qd: usize,
    pub start_ts: i64,
    pub plan_us: f64,
    pub nesting: i32,
    pub subid: pg_sys::SubTransactionId,
    /// Fingerprint of the plan (0 for utility statements).
    pub plan_id: i64,
    /// The statement runs with row counting, so an outlier can be stored with
    /// actual rows (`pg_profiler.plan_sample_rate`).
    pub plan_sampled: bool,
    /// CPU time (user, system) of this process when the statement started.
    pub cpu_user_us: i64,
    pub cpu_sys_us: i64,
    /// Session/transaction context captured when the statement started.
    pub ctx: Ctx,
    /// Identity of the statement in its trace.
    pub span: SpanIds,
}

/// Session and transaction context of a statement, captured at its start
/// (a `COMMIT` would otherwise report the transaction that follows it).
#[derive(Clone, Copy)]
pub struct Ctx {
    pub app: [u8; APP_NAME_LEN],
    pub xid: u32,
    pub xact_start: i64,
}

pub fn capture_ctx() -> Ctx {
    let mut app = [0u8; APP_NAME_LEN];
    unsafe {
        let name = pg_sys::application_name;
        if !name.is_null() {
            copy_into(&mut app, std::ffi::CStr::from_ptr(name).to_bytes());
        }
        Ctx {
            app,
            xid: pg_sys::GetTopTransactionIdIfAny().into(),
            xact_start: pg_sys::GetCurrentTransactionStartTimestamp(),
        }
    }
}

thread_local! {
    static CLIENT_ADDR: Cell<[u8; CLIENT_ADDR_LEN]> = const { Cell::new([0; CLIENT_ADDR_LEN]) };
}

/// Text form of this backend's client address ("[local]" for unix sockets),
/// resolved once per backend.
pub fn client_addr() -> [u8; CLIENT_ADDR_LEN] {
    let cached = CLIENT_ADDR.with(Cell::get);
    if cached[0] != 0 {
        return cached;
    }
    let mut out = [0u8; CLIENT_ADDR_LEN];
    unsafe {
        let be = pg_sys::MyBEEntry;
        if be.is_null() {
            return out;
        }
        let sa = &raw const (*be).st_clientaddr.addr as *const libc::sockaddr;
        let text = match (*sa).sa_family as i32 {
            libc::AF_INET => {
                let a = &*(sa as *const libc::sockaddr_in);
                std::net::Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)).to_string()
            }
            libc::AF_INET6 => {
                let a = &*(sa as *const libc::sockaddr_in6);
                std::net::Ipv6Addr::from(a.sin6_addr.s6_addr).to_string()
            }
            libc::AF_UNIX => "[local]".to_string(),
            _ => return out,
        };
        copy_into(&mut out, text.as_bytes());
    }
    CLIENT_ADDR.with(|c| c.set(out));
    out
}

/// Cumulative (user, system) CPU time of this process in microseconds.
pub fn cpu_now() -> (i64, i64) {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
        return (0, 0);
    }
    #[allow(clippy::unnecessary_cast)] // field widths differ across platforms
    let us = |t: libc::timeval| t.tv_sec as i64 * 1_000_000 + t.tv_usec as i64;
    (us(ru.ru_utime), us(ru.ru_stime))
}

thread_local! {
    static NESTING: Cell<i32> = const { Cell::new(0) };
    static SAMPLED: Cell<bool> = const { Cell::new(true) };
    /// (address of the last PlannedStmt we timed, planning time in us)
    static PLAN_STASH: Cell<(usize, f64)> = const { Cell::new((0, 0.0)) };
    static STARTS: RefCell<Vec<StartInfo>> = const { RefCell::new(Vec::new()) };
    /// The statements that are running (tracked ones, executor and utility), innermost last,
    /// with the sub-transaction they started in.
    static SPANS: RefCell<Vec<(SpanIds, pg_sys::SubTransactionId)>> = const { RefCell::new(Vec::new()) };
}

fn random_u64() -> u64 {
    unsafe { pg_sys::pg_prng_uint64(&raw mut pg_sys::pg_global_prng_state) }
}

/// A random, non-zero id of `N` bytes (all-zero ids are invalid in OpenTelemetry).
fn random_id<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    for chunk in out.chunks_mut(8) {
        chunk.copy_from_slice(&random_u64().to_le_bytes()[..chunk.len()]);
    }
    if out.iter().all(|&b| b == 0) {
        out[0] = 1;
    }
    out
}

/// A statement is starting: give it an identity. The outermost statement starts a trace, one
/// that runs inside another statement joins that trace and has it as its parent.
pub fn span_begin() -> SpanIds {
    let ids = SPANS.with(|s| {
        let mut v = s.borrow_mut();
        let ids = match v.last() {
            Some((p, _)) => SpanIds { trace_id: p.trace_id, span_id: random_id(), parent_span_id: p.span_id },
            None => SpanIds { trace_id: random_id(), span_id: random_id(), parent_span_id: [0; 8] },
        };
        v.push((ids, unsafe { pg_sys::GetCurrentSubTransactionId() }));
        ids
    });
    ids
}

/// The identity of a statement that ends where it starts (one that failed while it was being
/// planned): a child of whatever runs, nothing of its own on the stack.
pub fn leaf_span() -> SpanIds {
    let s = span_begin();
    span_end(s.span_id);
    s
}

/// The statement with this span id has finished (or failed).
pub fn span_end(span_id: [u8; 8]) {
    SPANS.with(|s| {
        let mut v = s.borrow_mut();
        if let Some(pos) = v.iter().rposition(|(i, _)| i.span_id == span_id) {
            v.remove(pos);
        }
    });
}

pub fn nesting() -> i32 {
    NESTING.with(Cell::get)
}

pub fn enter() {
    NESTING.with(|n| n.set(n.get() + 1));
}

pub fn leave() {
    NESTING.with(|n| n.set((n.get() - 1).max(0)));
}

/// Called at transaction abort to drop any state an `ERROR` left behind.
pub fn reset_all() {
    NESTING.with(|n| n.set(0));
    STARTS.with(|s| s.borrow_mut().clear());
    SPANS.with(|s| s.borrow_mut().clear());
    PLAN_STASH.with(|p| p.set((0, 0.0)));
}

/// Remember the planning time of the plan the planner just produced.
pub fn stash_plan(stmt: *mut pg_sys::PlannedStmt, plan_us: f64) {
    PLAN_STASH.with(|p| p.set((stmt as usize, plan_us)));
}

/// Planning time for `stmt`, if the planner we hooked produced it just now.
/// Plans from the plan cache (prepared statements) report 0.
pub fn take_plan_time(stmt: *mut pg_sys::PlannedStmt) -> f64 {
    PLAN_STASH.with(|p| {
        let (addr, us) = p.get();
        if addr == stmt as usize && addr != 0 {
            p.set((0, 0.0));
            us
        } else {
            0.0
        }
    })
}

/// A subtransaction aborted: forget statements that started inside it.
pub fn abort_subxact(my_subid: pg_sys::SubTransactionId) {
    STARTS.with(|s| s.borrow_mut().retain(|i| i.subid < my_subid));
    SPANS.with(|s| s.borrow_mut().retain(|(_, sub)| *sub < my_subid));
}

/// Decide whether the top-level statement that is starting is sampled.
/// Nested statements keep the decision, so a sampled statement's children are
/// kept together.
pub fn begin_top_level() {
    let rate = gucs::SAMPLE_RATE.get();
    let sampled = if rate >= 1.0 {
        true
    } else if rate <= 0.0 {
        false
    } else {
        unsafe { pg_sys::pg_prng_double(&raw mut pg_sys::pg_global_prng_state) < rate }
    };
    SAMPLED.with(|s| s.set(sampled));
}

/// Should a statement at this nesting level be recorded?
pub fn is_tracked(level: i32) -> bool {
    if !gucs::ENABLED.get() || !SAMPLED.with(Cell::get) {
        return false;
    }
    match gucs::TRACK.get() {
        TrackLevel::None => false,
        TrackLevel::Top => level == 0,
        TrackLevel::All => true,
    }
}

/// True if a successful statement is faster than `pg_profiler.min_duration_ms`
/// and should be dropped. Errors are always recorded.
pub fn below_min_duration(exec_us: f64) -> bool {
    exec_us < gucs::MIN_DURATION_MS.get() * 1000.0
}

pub fn push_start(info: StartInfo) {
    STARTS.with(|s| s.borrow_mut().push(info));
}

/// Remove and return the start info for `qd`, if it was tracked.
pub fn take_start(qd: usize) -> Option<StartInfo> {
    STARTS.with(|s| {
        let mut v = s.borrow_mut();
        let pos = v.iter().rposition(|i| i.qd == qd)?;
        let info = v.remove(pos);
        span_end(info.span.span_id);
        Some(info)
    })
}

/// A record pre-filled with the identity and context fields common to every
/// statement.
pub fn base_record(start_ts: i64, nesting: i32, ctx: &Ctx) -> TraceRecord {
    unsafe {
        TraceRecord {
            start_ts,
            xact_start: ctx.xact_start,
            xid: ctx.xid,
            userid: pg_sys::GetUserId().to_u32(),
            dbid: pg_sys::MyDatabaseId.to_u32(),
            pid: pg_sys::MyProcPid,
            nesting,
            toplevel: nesting == 0,
            application_name: ctx.app,
            client_addr: client_addr(),
            ..TraceRecord::default()
        }
    }
}
