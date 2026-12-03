//! Post-parse-analyze hook (PostgreSQL 17 and 18 only).
//!
//! `pg_hint_plan` reads the hints of a statement while the statement is being
//! analysed, not when it is planned, so the planner hook is too late to switch its
//! hint table on for one query. This hook does that: when the analysed query has a
//! forced plan it sets `pg_hint_plan.enable_hint_table` around the call to the hook
//! it replaced (`pg_hint_plan`'s own, when that library is preloaded before this one).
//! Nothing else is done here.

use super::guard;
use crate::{force, gucs, hints};
use pgrx::prelude::*;

static mut PREV_PARSE: pg_sys::post_parse_analyze_hook_type = None;

pub fn install() {
    unsafe {
        PREV_PARSE = pg_sys::post_parse_analyze_hook;
        pg_sys::post_parse_analyze_hook = Some(post_parse_analyze);
    }
}

#[pg_guard]
unsafe extern "C-unwind" fn post_parse_analyze(
    pstate: *mut pg_sys::ParseState,
    query: *mut pg_sys::Query,
    jstate: *mut pg_sys::JumbleState,
) {
    unsafe {
        let Some(prev) = PREV_PARSE else { return };
        let queryid: i64 = (*query).queryId as _;
        if queryid != 0 && gucs::APPLY_HINTS.get() && force::wants_hint_table(pg_sys::MyDatabaseId.to_u32(), queryid) {
            let on = [("pg_hint_plan.enable_hint_table".to_string(), "on".to_string())];
            hints::with_guc_list(&on, pg_sys::DEBUG1 as i32, || guard(|| prev(pstate, query, jstate)));
        } else {
            guard(|| prev(pstate, query, jstate));
        }
    }
}
