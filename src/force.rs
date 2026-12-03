//! Plan forcing: keep a query on a plan that was stored earlier.
//!
//! A *forced plan* is a record per `(database, query id)`: the plan that must come out
//! (its `plan_id`), the directions that produce it, and what has been observed since.
//! The directions come from the stored plan (see `translate.rs`):
//!
//! * PostgreSQL 19: plan advice, applied by setting `pg_plan_advice.advice` while the
//!   query is planned.
//! * PostgreSQL 17 and 18: `pg_hint_plan` hints. They are written to its hint table
//!   (`hint_plan.hints`, by `pg_profiler_force`) and the table is switched on while
//!   the query is planned (`pg_hint_plan.enable_hint_table`).
//!
//! plus a few planner switches for what neither can name (Materialize, Memoize,
//! hashed versus sorted aggregation). They are applied the same way as query hints
//! (`hints.rs`): set for the duration of the planner call and put back afterwards.
//!
//! Neither back end says when it could not follow its directions, so every execution
//! of a forced query compares its `plan_id` with the expected one ([`observe`]). After
//! `pg_profiler.force_max_misses` misses in a row the forced plan is marked failed and is
//! no longer applied; the record stays, with what was observed, until it is removed.
//!
//! The table lives in the shared memory area next to the hints and is saved to
//! `pg_profiler_forces.tsv` in the data directory, so it survives a restart (the
//! counters do not). It is not replicated and not transactional, like the hints.

use crate::gucs;
use crate::hints::{self, Setting, MAX_SETTINGS};
use crate::ring;
use pgrx::pg_sys;
use std::fmt::Write as _;
use std::ptr;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

pub const MAX_FORCES: usize = 64;
/// Longest advice or hint string that can be stored.
pub const TEXT_LEN: usize = 2048;
const FILE: &str = "pg_profiler_forces.tsv";

/// The back end that carries a forced plan.
pub const ADVICE: u8 = 1;
pub const HINT_PLAN: u8 = 2;

/// The back end this server uses.
pub const fn current_backend() -> u8 {
    if cfg!(feature = "pg19") {
        ADVICE
    } else {
        HINT_PLAN
    }
}

pub fn backend_name(b: u8) -> &'static str {
    match b {
        ADVICE => "plan advice",
        _ => "pg_hint_plan",
    }
}

#[derive(Copy, Clone)]
#[repr(C)]
struct Key {
    queryid: i64,
    dbid: u32,
    /// 0 = free slot.
    used: u32,
}

#[repr(C)]
struct Force {
    plan_id: i64,
    /// Microseconds since 2000-01-01 (a `TimestampTz`).
    created: i64,
    backend: u8,
    nsettings: u8,
    text_len: u16,
    settings: [Setting; MAX_SETTINGS],
    /// Times the planner applied the directions.
    applied: AtomicU64,
    /// Executions that had the expected plan, and executions that did not.
    matched: AtomicU64,
    missed: AtomicU64,
    /// Misses since the last match.
    streak: AtomicU64,
    /// The plan of the latest execution, and when it was seen.
    observed: AtomicI64,
    checked: AtomicI64,
    /// 1 once the forced plan has been given up.
    failed: AtomicU32,
    text: [u8; TEXT_LEN],
}

#[repr(C)]
struct Block {
    count: u32,
    keys: [Key; MAX_FORCES],
    forces: [Force; MAX_FORCES],
}

pub const BLOCK_SIZE: usize = (std::mem::size_of::<Block>() + 7) & !7;

fn block() -> *mut Block {
    ring::forces_region() as *mut Block
}

/// A forced plan as listed by `pg_profiler_forced()`.
pub struct Listed {
    pub dbid: u32,
    pub queryid: i64,
    pub plan_id: i64,
    pub backend: u8,
    pub created: i64,
    pub switches: Vec<Setting>,
    pub text: String,
    pub applied: u64,
    pub matched: u64,
    pub missed: u64,
    pub observed: i64,
    pub checked: i64,
    pub failed: bool,
    pub streak: u64,
}

impl Listed {
    /// `pending` (not run yet), `ok`, `mismatch` (the last run had another plan) or `failed`.
    pub fn status(&self) -> &'static str {
        if self.failed {
            "failed"
        } else if self.matched + self.missed == 0 {
            "pending"
        } else if self.streak > 0 {
            "mismatch"
        } else {
            "ok"
        }
    }
}

fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// Called with the freshly allocated shared memory: empty table, then the saved file.
pub fn init(base: *mut u8) {
    unsafe {
        ptr::write_bytes(base, 0, BLOCK_SIZE);
        let b = base as *mut Block;
        let Ok(content) = std::fs::read_to_string(FILE) else {
            return;
        };
        for line in content.lines() {
            let mut f = line.splitn(7, '\t');
            let (Some(dbid), Some(queryid), Some(plan_id), Some(created), Some(backend), Some(switches), Some(text)) =
                (f.next(), f.next(), f.next(), f.next(), f.next(), f.next(), f.next())
            else {
                continue;
            };
            let (Ok(dbid), Ok(queryid), Ok(plan_id), Ok(created), Ok(backend)) = (
                dbid.parse::<u32>(),
                queryid.parse::<i64>(),
                plan_id.parse::<i64>(),
                created.parse::<i64>(),
                backend.parse::<u8>(),
            ) else {
                continue;
            };
            let list = if switches.is_empty() { Vec::new() } else { hints::parse(switches).unwrap_or_default() };
            let Some(i) = (*b).keys.iter().position(|k| k.used == 0) else {
                break;
            };
            if text.len() > TEXT_LEN {
                continue;
            }
            let (s, n) = hints::to_settings(&list);
            (*b).keys[i] = Key { queryid, dbid, used: 1 };
            let slot = &mut (*b).forces[i];
            slot.plan_id = plan_id;
            slot.created = created;
            slot.backend = backend;
            slot.nsettings = n as u8;
            slot.settings = s;
            slot.text_len = text.len() as u16;
            slot.text[..text.len()].copy_from_slice(text.as_bytes());
            (*b).count += 1;
        }
    }
}

/// Write the table to the file. The caller holds the lock.
fn save(b: *mut Block) {
    let mut out = String::new();
    unsafe {
        for (k, f) in (*b).keys.iter().zip((*b).forces.iter()).filter(|(k, _)| k.used != 0) {
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                k.dbid,
                k.queryid,
                f.plan_id,
                f.created,
                f.backend,
                hints::format(&f.settings[..f.nsettings as usize]).replace(" = ", "="),
                std::str::from_utf8(&f.text[..f.text_len as usize]).unwrap_or("")
            );
        }
    }
    let tmp = format!("{FILE}.tmp");
    if std::fs::write(&tmp, out).and_then(|_| std::fs::rename(&tmp, FILE)).is_err() {
        pgrx::warning!("pg_profiler: could not write {FILE}; forced plans will not survive a restart");
    }
}

/// Force (or replace the forced plan of) a query. Returns true if one was replaced.
pub fn set(
    dbid: u32,
    queryid: i64,
    plan_id: i64,
    backend: u8,
    switches: &[(String, String)],
    text: &str,
) -> Result<bool, String> {
    let text = clean(text);
    if text.len() > TEXT_LEN {
        return Err(format!(
            "the directions for this plan are {} bytes; at most {TEXT_LEN} can be stored",
            text.len()
        ));
    }
    if switches.len() > MAX_SETTINGS {
        return Err(format!("more than {MAX_SETTINGS} planner switches"));
    }
    ring::ensure_ready();
    let _g = ring::hints_lock().acquire(pg_sys::LWLockMode::LW_EXCLUSIVE);
    unsafe {
        let b = block();
        let existing = (*b).keys.iter().position(|k| k.used != 0 && k.dbid == dbid && k.queryid == queryid);
        let idx = match existing {
            Some(i) => i,
            None => match (*b).keys.iter().position(|k| k.used == 0) {
                Some(i) => {
                    (*b).count += 1;
                    i
                }
                None => return Err(format!("too many forced plans (maximum is {MAX_FORCES})")),
            },
        };
        let (s, n) = hints::to_settings(switches);
        // taken out of use while it is rewritten
        (*b).keys[idx].used = 0;
        let f = &mut (*b).forces[idx];
        f.plan_id = plan_id;
        f.created = pg_sys::GetCurrentTimestamp();
        f.backend = backend;
        f.nsettings = n as u8;
        f.settings = s;
        f.text_len = text.len() as u16;
        f.text[..text.len()].copy_from_slice(text.as_bytes());
        for c in [&f.applied, &f.matched, &f.missed, &f.streak] {
            c.store(0, Ordering::Relaxed);
        }
        f.observed.store(0, Ordering::Relaxed);
        f.checked.store(0, Ordering::Relaxed);
        f.failed.store(0, Ordering::Relaxed);
        (*b).keys[idx] = Key { queryid, dbid, used: 1 };
        save(b);
        Ok(existing.is_some())
    }
}

pub fn remove(dbid: u32, queryid: i64) -> bool {
    ring::ensure_ready();
    let _g = ring::hints_lock().acquire(pg_sys::LWLockMode::LW_EXCLUSIVE);
    unsafe {
        let b = block();
        match (*b).keys.iter_mut().find(|k| k.used != 0 && k.dbid == dbid && k.queryid == queryid) {
            Some(k) => {
                k.used = 0;
                (*b).count -= 1;
                save(b);
                true
            }
            None => false,
        }
    }
}

pub fn list() -> Vec<Listed> {
    ring::ensure_ready();
    let _g = ring::hints_lock().acquire(pg_sys::LWLockMode::LW_SHARED);
    unsafe {
        let b = block();
        (*b).keys
            .iter()
            .zip((*b).forces.iter())
            .filter(|(k, _)| k.used != 0)
            .map(|(k, f)| Listed {
                dbid: k.dbid,
                queryid: k.queryid,
                plan_id: f.plan_id,
                backend: f.backend,
                created: f.created,
                switches: f.settings[..f.nsettings as usize].to_vec(),
                text: String::from_utf8_lossy(&f.text[..f.text_len as usize]).into_owned(),
                applied: f.applied.load(Ordering::Relaxed),
                matched: f.matched.load(Ordering::Relaxed),
                missed: f.missed.load(Ordering::Relaxed),
                observed: f.observed.load(Ordering::Relaxed),
                checked: f.checked.load(Ordering::Relaxed),
                failed: f.failed.load(Ordering::Relaxed) != 0,
                streak: f.streak.load(Ordering::Relaxed),
            })
            .collect()
    }
}

/// Is there any forced plan at all? One unlocked read.
fn any() -> bool {
    let b = block();
    !b.is_null() && unsafe { ptr::read_volatile(&raw const (*b).count) } != 0
}

/// Is this query's plan forced through `pg_hint_plan` (and not given up)? Does not count as an application.
#[cfg(any(feature = "pg17", feature = "pg18"))]
pub fn wants_hint_table(dbid: u32, queryid: i64) -> bool {
    if !any() {
        return false;
    }
    let _g = ring::hints_lock().acquire(pg_sys::LWLockMode::LW_SHARED);
    unsafe {
        let b = block();
        (*b).keys
            .iter()
            .position(|k| k.queryid == queryid && k.dbid == dbid && k.used != 0)
            .is_some_and(|i| (*b).forces[i].backend == HINT_PLAN && (*b).forces[i].failed.load(Ordering::Relaxed) == 0)
    }
}

/// The settings to plan this query with, if its plan is forced: the planner switches
/// and the one setting that hands the directions to the back end.
pub fn lookup(dbid: u32, queryid: i64) -> Option<Vec<(String, String)>> {
    if !any() {
        return None;
    }
    let _g = ring::hints_lock().acquire(pg_sys::LWLockMode::LW_SHARED);
    unsafe {
        let b = block();
        let i = (*b).keys.iter().position(|k| k.queryid == queryid && k.dbid == dbid && k.used != 0)?;
        let f = &(*b).forces[i];
        if f.failed.load(Ordering::Relaxed) != 0 {
            return None;
        }
        f.applied.fetch_add(1, Ordering::Relaxed);
        let mut out: Vec<(String, String)> =
            f.settings[..f.nsettings as usize].iter().map(|s| (s.name().to_string(), s.value().to_string())).collect();
        let text = String::from_utf8_lossy(&f.text[..f.text_len as usize]).into_owned();
        if f.backend == ADVICE {
            out.push(("pg_plan_advice.advice".to_string(), text));
        } else {
            out.push(("pg_hint_plan.enable_hint_table".to_string(), "on".to_string()));
        }
        Some(out)
    }
}

/// Called for every tracked execution with the plan it got: compares it with the forced
/// plan of that query, if there is one.
pub fn observe(dbid: u32, queryid: i64, plan_id: i64) {
    if !any() {
        return;
    }
    let _g = ring::hints_lock().acquire(pg_sys::LWLockMode::LW_SHARED);
    unsafe {
        let b = block();
        let Some(i) = (*b).keys.iter().position(|k| k.queryid == queryid && k.dbid == dbid && k.used != 0) else {
            return;
        };
        let f = &(*b).forces[i];
        if f.failed.load(Ordering::Relaxed) != 0 {
            return;
        }
        f.observed.store(plan_id, Ordering::Relaxed);
        f.checked.store(pg_sys::GetCurrentTimestamp(), Ordering::Relaxed);
        if f.plan_id == plan_id {
            f.matched.fetch_add(1, Ordering::Relaxed);
            f.streak.store(0, Ordering::Relaxed);
        } else {
            f.missed.fetch_add(1, Ordering::Relaxed);
            let streak = f.streak.fetch_add(1, Ordering::Relaxed) + 1;
            let limit = gucs::FORCE_MAX_MISSES.get();
            if limit > 0 && streak >= limit as u64 {
                f.failed.store(1, Ordering::Relaxed);
            }
        }
    }
}

/// Can this server apply forced plans? The message says what is missing.
pub fn check_available() -> Result<(), String> {
    let (guc, what) = if current_backend() == ADVICE {
        (c"pg_plan_advice.advice", "pg_plan_advice is not loaded: add it to shared_preload_libraries")
    } else {
        (
            c"pg_hint_plan.enable_hint_table",
            "pg_hint_plan is not loaded: add it to shared_preload_libraries, before pg_profiler",
        )
    };
    let v = unsafe { pg_sys::GetConfigOption(guc.as_ptr(), true, false) };
    if v.is_null() {
        Err(what.to_string())
    } else {
        Ok(())
    }
}
