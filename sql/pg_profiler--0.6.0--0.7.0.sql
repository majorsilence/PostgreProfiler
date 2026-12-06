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
