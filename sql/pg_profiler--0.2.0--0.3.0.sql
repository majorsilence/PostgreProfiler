-- Upgrade pg_profiler 0.2.0 -> 0.3.0: query hints (planner settings per query id).
-- Only additions: nothing from 0.2.0 changes. Written from the difference of the
-- generated install scripts; scripts/test-upgrade.sh checks that an upgraded database
-- matches a fresh 0.3.0 install.

/* <begin connected objects> */
-- src/sql.rs:686
-- pg_profiler::sql::pg_profiler_hints
CREATE  FUNCTION "pg_profiler_hints"() RETURNS TABLE (
	"dbid" oid,  /* pg_sys :: Oid */
	"database" TEXT,  /* Option < String > */
	"queryid" bigint,  /* i64 */
	"hints" TEXT,  /* String */
	"created" timestamp with time zone,  /* Option < TimestampWithTimeZone > */
	"applied" bigint  /* i64 */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_hints_rows_wrapper';
/* </end connected objects> */

/* <begin connected objects> */
-- src/sql.rs:652
-- pg_profiler::sql::pg_profiler_hint_set
CREATE  FUNCTION "pg_profiler_hint_set"(
	"queryid" bigint, /* i64 */
	"hints" TEXT /* & str */
) RETURNS TEXT /* String */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_hint_set_wrapper';
/* </end connected objects> */

/* <begin connected objects> */
-- src/sql.rs:675
-- pg_profiler::sql::pg_profiler_hint_remove
CREATE  FUNCTION "pg_profiler_hint_remove"(
	"queryid" bigint /* i64 */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_hint_remove_wrapper';
/* </end connected objects> */

/* <begin connected objects> */
-- src/sql.rs:709
-- requires:
--   roles_and_grants
REVOKE ALL ON FUNCTION pg_profiler_hint_set(bigint, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_hint_remove(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION pg_profiler_hint_set(bigint, text) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_hint_remove(bigint) TO profiler_admin;
/* </end connected objects> */
