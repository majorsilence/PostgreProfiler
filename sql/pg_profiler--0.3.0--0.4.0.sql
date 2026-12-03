-- Upgrade pg_profiler 0.3.0 -> 0.4.0: plan forcing (pg_profiler_force and friends).
-- Only additions: nothing from 0.3.0 changes. Written from the difference of the
-- generated install scripts; scripts/test-upgrade.sh checks that an upgraded database
-- matches a fresh 0.4.0 install.

/* <begin connected objects> */
-- src/sql.rs:846
-- pg_profiler::sql::pg_profiler_forced
CREATE  FUNCTION "pg_profiler_forced"() RETURNS TABLE (
	"dbid" oid,  /* pg_sys :: Oid */
	"database" TEXT,  /* Option < String > */
	"queryid" bigint,  /* i64 */
	"plan_id" bigint,  /* i64 */
	"backend" TEXT,  /* String */
	"status" TEXT,  /* String */
	"directions" TEXT,  /* String */
	"switches" TEXT,  /* String */
	"created" timestamp with time zone,  /* Option < TimestampWithTimeZone > */
	"applied" bigint,  /* i64 */
	"matched" bigint,  /* i64 */
	"missed" bigint,  /* i64 */
	"observed_plan_id" bigint,  /* Option < i64 > */
	"checked" timestamp with time zone,  /* Option < TimestampWithTimeZone > */
	"reason" TEXT  /* Option < String > */
)
STRICT 
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_forced_rows_wrapper';
/* </end connected objects> */

/* <begin connected objects> */
-- src/sql.rs:823
-- pg_profiler::sql::pg_profiler_force_plan
CREATE  FUNCTION "pg_profiler_force_plan"(
	"queryid" bigint, /* i64 */
	"plan_id" bigint, /* i64 */
	"plan" TEXT /* & str */
) RETURNS TEXT /* String */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_force_plan_wrapper';
/* </end connected objects> */

/* <begin connected objects> */
-- src/sql.rs:814
-- pg_profiler::sql::pg_profiler_force
CREATE  FUNCTION "pg_profiler_force"(
	"queryid" bigint, /* i64 */
	"plan_id" bigint /* i64 */
) RETURNS TEXT /* String */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_force_wrapper';
/* </end connected objects> */

/* <begin connected objects> */
-- src/sql.rs:829
-- pg_profiler::sql::pg_profiler_unforce
CREATE  FUNCTION "pg_profiler_unforce"(
	"queryid" bigint /* i64 */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_unforce_wrapper';
/* </end connected objects> */

/* <begin connected objects> */
-- src/sql.rs
-- requires:
--   roles_and_grants
REVOKE ALL ON FUNCTION pg_profiler_force(bigint, bigint) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_force_plan(bigint, bigint, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_unforce(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION pg_profiler_force(bigint, bigint) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_force_plan(bigint, bigint, text) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_unforce(bigint) TO profiler_admin;
/* </end connected objects> */
