-- Upgrade pg_profiler 0.6.0 -> 0.7.0: OTLP trace export. Statement records carry an OpenTelemetry
-- trace and span id (pg_profiler_spans() shows them). Additions only here; the exporter's
-- counters and settings follow in the same version.
-- scripts/test-upgrade.sh checks that an upgraded database matches a fresh 0.7.0 install.

/* <begin connected objects> */
-- src/sql.rs
-- pg_profiler::sql::pg_profiler_spans
CREATE  FUNCTION "pg_profiler_spans"(
	"lim" INT DEFAULT 1000 /* i32 */
) RETURNS TABLE (
	"seq" bigint,  /* i64 */
	"trace_id" TEXT,  /* alloc::string::String */
	"span_id" TEXT,  /* alloc::string::String */
	"parent_span_id" TEXT  /* core::option::Option<alloc::string::String> */
)
STRICT 
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_spans_rows_wrapper';
/* </end connected objects> */

/* <begin connected objects> */
-- src/exporter.rs
-- pg_profiler::exporter::pg_profiler_export_info
CREATE  FUNCTION "pg_profiler_export_info"() RETURNS TABLE (
	"enabled" bool,  /* bool */
	"running" bool,  /* bool */
	"endpoint" TEXT,  /* core::option::Option<alloc::string::String> */
	"exported" bigint,  /* i64 */
	"dropped" bigint,  /* i64 */
	"errors" bigint,  /* i64 */
	"batches" bigint,  /* i64 */
	"pending" bigint,  /* i64 */
	"last_success" timestamp with time zone,  /* core::option::Option<pgrx::datum::datetime_support::TimestampWithTimeZone> */
	"last_error" timestamp with time zone,  /* core::option::Option<pgrx::datum::datetime_support::TimestampWithTimeZone> */
	"last_error_message" TEXT  /* core::option::Option<alloc::string::String> */
)
STRICT 
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pg_profiler_export_info_rows_wrapper';
/* </end connected objects> */
