//! Query hints: planner settings that are applied to one query id.
//!
//! A hint is a short list of `name = value` settings (`enable_hashagg = off`,
//! `random_page_cost = 1.1`, ...) stored under `(database, query id)`. When the
//! planner hook sees a query with that id it sets them for the duration of the
//! planning call and puts the old values back afterwards, so a hint never leaks
//! into the session. Only planner settings are accepted (see [`allowed`]).
//!
//! The table is small and lives in the shared memory area, next to the capture
//! rules. It is written to `pg_profiler_hints.tsv` in the data directory after
//! every change and read back at server start, so hints survive a restart. It is
//! not replicated: a standby has its own hints.
//!
//! Hints act when a statement is planned. A statement that already has a cached
//! plan (prepared statements, PL/pgSQL) keeps it until it is replanned; the SQL
//! functions that change hints therefore invalidate cached plans of the database
//! when the transaction commits.

use crate::ring;
use pgrx::pg_sys;
use std::ffi::CString;
use std::fmt::Write as _;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_HINTS: usize = 256;
pub const MAX_SETTINGS: usize = 8;
const NAME_LEN: usize = 40;
const VALUE_LEN: usize = 24;
const FILE: &str = "pg_profiler_hints.tsv";

/// Settings that are not `enable_*` switches but are still planner inputs.
const EXTRA: &[&str] = &[
    "seq_page_cost",
    "random_page_cost",
    "cpu_tuple_cost",
    "cpu_index_tuple_cost",
    "cpu_operator_cost",
    "parallel_setup_cost",
    "parallel_tuple_cost",
    "effective_cache_size",
    "work_mem",
    "hash_mem_multiplier",
    "join_collapse_limit",
    "from_collapse_limit",
    "max_parallel_workers_per_gather",
    "geqo",
    "geqo_threshold",
    "jit",
    "constraint_exclusion",
    "cursor_tuple_fraction",
];

#[derive(Copy, Clone)]
#[repr(C)]
pub struct Setting {
    name_len: u8,
    value_len: u8,
    name: [u8; NAME_LEN],
    value: [u8; VALUE_LEN],
}

impl Setting {
    const fn empty() -> Setting {
        Setting { name_len: 0, value_len: 0, name: [0; NAME_LEN], value: [0; VALUE_LEN] }
    }
    pub fn name(&self) -> &str {
        std::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("")
    }
    pub fn value(&self) -> &str {
        std::str::from_utf8(&self.value[..self.value_len as usize]).unwrap_or("")
    }
}

/// What the planner searches: kept apart from the settings so that a lookup walks
/// 4 KB instead of the whole table.
#[derive(Copy, Clone)]
#[repr(C)]
struct Key {
    queryid: i64,
    dbid: u32,
    /// 0 = free slot.
    used: u32,
}

#[repr(C)]
struct Hint {
    count: u8,
    /// Microseconds since 2000-01-01 (a `TimestampTz`).
    created: i64,
    /// Number of times the planner applied this hint.
    applied: AtomicU64,
    settings: [Setting; MAX_SETTINGS],
}

#[repr(C)]
struct Block {
    count: u32,
    keys: [Key; MAX_HINTS],
    hints: [Hint; MAX_HINTS],
}

pub const BLOCK_SIZE: usize = (std::mem::size_of::<Block>() + 7) & !7;

/// A hint as listed by `pg_profiler_hints()`.
pub struct Listed {
    pub dbid: u32,
    pub queryid: i64,
    pub created: i64,
    pub applied: u64,
    pub settings: Vec<Setting>,
}

/// What the planner applies: the settings of one hint, copied out of shared memory.
pub struct Applied {
    pub count: usize,
    pub settings: [Setting; MAX_SETTINGS],
}

fn block() -> *mut Block {
    ring::hints_region() as *mut Block
}

/// A setting name the hint table accepts.
pub fn allowed(name: &str) -> bool {
    let plain = name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    plain && (name.starts_with("enable_") || EXTRA.contains(&name))
}

/// Parse `name = value, name = value`. Names are lower-cased; values may be
/// quoted with single quotes (`work_mem = '64MB'`). Checks syntax and sizes only;
/// whether PostgreSQL accepts the value is checked by the caller.
pub fn parse(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((name, value)) = part.split_once('=') else {
            return Err(format!("\"{part}\" is not name = value"));
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().trim_matches('\'').trim().to_string();
        if !allowed(&name) {
            return Err(format!(
                "\"{name}\" cannot be used as a hint; only enable_* planner switches and planning cost settings can"
            ));
        }
        if name.len() >= NAME_LEN {
            return Err(format!("setting name \"{name}\" is too long"));
        }
        if value.is_empty() || value.len() >= VALUE_LEN || value.bytes().any(|b| b.is_ascii_control() || b == b',' || b == b'\'') {
            return Err(format!("\"{value}\" is not a usable value for {name}"));
        }
        if out.iter().any(|(n, _)| *n == name) {
            return Err(format!("{name} is given twice"));
        }
        out.push((name, value));
    }
    if out.is_empty() {
        return Err("no hints given".into());
    }
    if out.len() > MAX_SETTINGS {
        return Err(format!("at most {MAX_SETTINGS} settings per hint"));
    }
    Ok(out)
}

pub fn format(settings: &[Setting]) -> String {
    let mut s = String::new();
    for (i, st) in settings.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        let _ = write!(s, "{} = {}", st.name(), st.value());
    }
    s
}

pub fn to_settings(list: &[(String, String)]) -> ([Setting; MAX_SETTINGS], usize) {
    let mut out = [Setting::empty(); MAX_SETTINGS];
    for (i, (n, v)) in list.iter().enumerate() {
        out[i].name[..n.len()].copy_from_slice(n.as_bytes());
        out[i].name_len = n.len() as u8;
        out[i].value[..v.len()].copy_from_slice(v.as_bytes());
        out[i].value_len = v.len() as u8;
    }
    (out, list.len())
}

/// Called with the freshly allocated shared memory: empty table, then the saved file.
pub fn init(base: *mut u8) {
    unsafe {
        ptr::write_bytes(base, 0, BLOCK_SIZE);
        let b = base as *mut Block;
        let Ok(text) = std::fs::read_to_string(FILE) else {
            return;
        };
        for line in text.lines() {
            let mut f = line.splitn(4, '\t');
            let (Some(dbid), Some(queryid), Some(created), Some(settings)) = (f.next(), f.next(), f.next(), f.next()) else {
                continue;
            };
            let (Ok(dbid), Ok(queryid), Ok(created), Ok(list)) =
                (dbid.parse::<u32>(), queryid.parse::<i64>(), created.parse::<i64>(), parse(settings))
            else {
                continue;
            };
            let Some(i) = (*b).keys.iter().position(|k| k.used == 0) else {
                break;
            };
            let (s, n) = to_settings(&list);
            (*b).keys[i] = Key { queryid, dbid, used: 1 };
            let slot = &mut (*b).hints[i];
            slot.count = n as u8;
            slot.created = created;
            slot.settings = s;
            (*b).count += 1;
        }
    }
}

/// Write the table to the file. The caller holds the lock.
fn save(b: *mut Block) {
    let mut text = String::new();
    unsafe {
        for (k, h) in (*b).keys.iter().zip((*b).hints.iter()).filter(|(k, _)| k.used != 0) {
            let _ = writeln!(
                text,
                "{}\t{}\t{}\t{}",
                k.dbid,
                k.queryid,
                h.created,
                format(&h.settings[..h.count as usize]).replace(" = ", "=")
            );
        }
    }
    let tmp = format!("{FILE}.tmp");
    if std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, FILE)).is_err() {
        pgrx::warning!("pg_profiler: could not write {FILE}; hints will not survive a restart");
    }
}

/// Set (or replace) the hint of a query. Returns true if one was replaced.
pub fn set(dbid: u32, queryid: i64, list: &[(String, String)]) -> Result<bool, &'static str> {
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
                None => return Err("too many hints (maximum is 256)"),
            },
        };
        let (s, n) = to_settings(list);
        (*b).keys[idx] = Key { queryid, dbid, used: 1 };
        let h = &mut (*b).hints[idx];
        h.count = n as u8;
        h.created = pg_sys::GetCurrentTimestamp();
        h.applied.store(0, Ordering::Relaxed);
        h.settings = s;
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
            .zip((*b).hints.iter())
            .filter(|(k, _)| k.used != 0)
            .map(|(k, h)| Listed {
                dbid: k.dbid,
                queryid: k.queryid,
                created: h.created,
                applied: h.applied.load(Ordering::Relaxed),
                settings: h.settings[..h.count as usize].to_vec(),
            })
            .collect()
    }
}

/// The hint for this query, if any. Called for every planned statement, so the
/// common case (no hints at all) costs one read and no lock.
pub fn lookup(dbid: u32, queryid: i64) -> Option<Applied> {
    let b = block();
    if b.is_null() || unsafe { ptr::read_volatile(&raw const (*b).count) } == 0 {
        return None;
    }
    let _g = ring::hints_lock().acquire(pg_sys::LWLockMode::LW_SHARED);
    unsafe {
        let i = (*b).keys.iter().position(|k| k.queryid == queryid && k.dbid == dbid && k.used != 0)?;
        let h = &(*b).hints[i];
        h.applied.fetch_add(1, Ordering::Relaxed);
        Some(Applied { count: h.count as usize, settings: h.settings })
    }
}

/// How a setting is passed to the GUC machinery.
///
/// `elevel` is ERROR when a hint is being validated (the caller sees the message)
/// and a quiet level when it is applied during planning: a hint that no longer
/// parses must not make queries fail.
pub unsafe fn set_guc(name: &str, value: &str, elevel: i32) -> bool {
    let (Ok(n), Ok(v)) = (CString::new(name), CString::new(value)) else {
        return false;
    };
    unsafe {
        pg_sys::set_config_option(
            n.as_ptr(),
            v.as_ptr(),
            // stored by an administrator, so applied with that privilege (also for
            // settings of other modules that only a superuser may change)
            pg_sys::GucContext::PGC_SUSET,
            pg_sys::GucSource::PGC_S_SESSION,
            pg_sys::GucAction::GUC_ACTION_SAVE,
            true,
            elevel,
            false,
        ) > 0
    }
}

/// Run `f` with the settings applied (a hint, plus a forced plan's settings); the previous
/// values are restored afterwards, also when `f` fails.
pub unsafe fn with_guc_list<R>(list: &[(String, String)], elevel: i32, f: impl FnOnce() -> R) -> R {
    use pgrx::prelude::*;
    unsafe {
        let level = pg_sys::NewGUCNestLevel();
        for (n, v) in list {
            set_guc(n, v, elevel);
        }
        PgTryBuilder::new(std::panic::AssertUnwindSafe(f))
            .finally(move || pg_sys::AtEOXact_GUC(true, level))
            .execute()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_parser() {
        let ok = parse("enable_seqscan=off , Random_Page_Cost = '1.1'").unwrap();
        assert_eq!(ok, vec![("enable_seqscan".into(), "off".into()), ("random_page_cost".into(), "1.1".into())]);
        assert!(parse("").is_err());
        assert!(parse("enable_seqscan").is_err());
        assert!(parse("enable_seqscan=off, enable_seqscan=on").is_err());
        assert!(parse("shared_buffers=1GB").is_err());
        assert!(parse("pg_profiler.enabled=off").is_err());
        assert!(parse("enable_seqscan=0123456789012345678901234").is_err());
        let nine = (0..9).map(|i| format!("enable_x{i}=off")).collect::<Vec<_>>().join(",");
        assert!(parse(&nine).is_err());
    }
}
