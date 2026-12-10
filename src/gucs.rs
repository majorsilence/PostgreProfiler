//! GUC definitions (`pg_profiler.*`).

use pgrx::guc::{GucContext, GucFlags, GucRegistry, GucSetting};
use pgrx::prelude::*;

/// Which statements are recorded.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PostgresGucEnum)]
pub enum TrackLevel {
    /// Do not record anything.
    #[name = c"none"]
    None,
    /// Only top-level statements.
    #[name = c"top"]
    Top,
    /// Top-level and nested statements (inside functions).
    #[name = c"all"]
    All,
}

/// Which statements get aggregated statistics.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PostgresGucEnum)]
pub enum StatsCapture {
    /// Every tracked statement.
    #[name = c"all"]
    All,
    /// Only queries that have had a run of at least `stats_auto_min_ms`, or an error.
    #[name = c"auto"]
    Auto,
    #[name = c"none"]
    None,
}

/// Format of captured plans.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PostgresGucEnum)]
pub enum PlanFormat {
    #[name = c"text"]
    Text,
    #[name = c"json"]
    Json,
}

/// What the background worker does about queries whose plan got worse.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PostgresGucEnum)]
pub enum AutoCorrection {
    /// Nothing.
    #[name = c"off"]
    Off,
    /// Record what it would force (see `pg_profiler_corrections`), force nothing.
    #[name = c"report"]
    Report,
    /// Force the best earlier plan, check that it helps, take it away if it does not.
    #[name = c"on"]
    On,
}

pub static ENABLED: GucSetting<bool> = GucSetting::<bool>::new(true);
pub static TRACK: GucSetting<TrackLevel> = GucSetting::<TrackLevel>::new(TrackLevel::Top);
pub static TRACK_UTILITY: GucSetting<bool> = GucSetting::<bool>::new(true);
pub static SAMPLE_RATE: GucSetting<f64> = GucSetting::<f64>::new(1.0);
pub static MIN_DURATION_MS: GucSetting<f64> = GucSetting::<f64>::new(0.0);
pub static BUFFER_SIZE: GucSetting<i32> = GucSetting::<i32>::new(10_000);
pub static MAX_QUERY_LEN: GucSetting<i32> = GucSetting::<i32>::new(2048);
pub static MAX_PARAM_LEN: GucSetting<i32> = GucSetting::<i32>::new(0);
pub static CAPTURE_PARAMS: GucSetting<bool> = GucSetting::<bool>::new(false);
pub static EVENTS_BUFFER_SIZE: GucSetting<i32> = GucSetting::<i32>::new(2000);
pub static EVENT_DETAIL_LEN: GucSetting<i32> = GucSetting::<i32>::new(2048);
pub static TRACK_EVENTS: GucSetting<bool> = GucSetting::<bool>::new(true);
pub static RUNNING_QUERY_LEN: GucSetting<i32> = GucSetting::<i32>::new(1024);
pub static TRACK_RUNNING: GucSetting<bool> = GucSetting::<bool>::new(true);
pub static CAPTURE_PLANS: GucSetting<bool> = GucSetting::<bool>::new(true);
pub static PLAN_FORMAT: GucSetting<PlanFormat> = GucSetting::<PlanFormat>::new(PlanFormat::Text);
pub static PLAN_BUFFER_SIZE: GucSetting<i32> = GucSetting::<i32>::new(500);
pub static MAX_PLAN_LEN: GucSetting<i32> = GucSetting::<i32>::new(8192);
pub static PLAN_SAMPLE_RATE: GucSetting<f64> = GucSetting::<f64>::new(0.0);
pub static PLAN_OUTLIER_MS: GucSetting<f64> = GucSetting::<f64>::new(1000.0);
pub static PLAN_MISESTIMATE_RATIO: GucSetting<f64> = GucSetting::<f64>::new(100.0);

pub static STATS_CAPTURE: GucSetting<StatsCapture> = GucSetting::<StatsCapture>::new(StatsCapture::All);
pub static STATS_AUTO_MIN_MS: GucSetting<f64> = GucSetting::<f64>::new(1.0);
pub static STATS_INTERVAL: GucSetting<i32> = GucSetting::<i32>::new(300);
pub static STATS_ENTRIES: GucSetting<i32> = GucSetting::<i32>::new(5000);
pub static STATS_TEXT_LEN: GucSetting<i32> = GucSetting::<i32>::new(1024);
pub static WAIT_SAMPLE_MS: GucSetting<i32> = GucSetting::<i32>::new(10);
pub static APPLY_HINTS: GucSetting<bool> = GucSetting::<bool>::new(true);
pub static FORCE_MAX_MISSES: GucSetting<i32> = GucSetting::<i32>::new(3);
pub static AUTO_CORRECTION: GucSetting<AutoCorrection> = GucSetting::<AutoCorrection>::new(AutoCorrection::Off);
pub static CORRECTION_WINDOW: GucSetting<i32> = GucSetting::<i32>::new(1800);
pub static CORRECTION_BASELINE: GucSetting<i32> = GucSetting::<i32>::new(86_400);
pub static CORRECTION_MIN_CALLS: GucSetting<i32> = GucSetting::<i32>::new(20);
pub static CORRECTION_MIN_RATIO: GucSetting<f64> = GucSetting::<f64>::new(2.0);
pub static CORRECTION_MIN_GAIN: GucSetting<f64> = GucSetting::<f64>::new(1.2);
pub static CORRECTION_VERIFY_CALLS: GucSetting<i32> = GucSetting::<i32>::new(20);
pub static CORRECTION_VERIFY_TIMEOUT: GucSetting<i32> = GucSetting::<i32>::new(3600);
pub static CORRECTION_COOLDOWN: GucSetting<i32> = GucSetting::<i32>::new(21_600);
pub static CORRECTION_MAX_FORCED: GucSetting<i32> = GucSetting::<i32>::new(20);
pub static ARCHIVE: GucSetting<bool> = GucSetting::<bool>::new(true);
/// Unset means "postgres".
/// A string setting.
pub type StringGuc = GucSetting<Option<std::ffi::CString>>;

pub static OTLP_ENABLED: GucSetting<bool> = GucSetting::<bool>::new(false);
pub static OTLP_ENDPOINT: StringGuc = GucSetting::<Option<std::ffi::CString>>::new(Some(c"http://localhost:4318"));
pub static OTLP_HEADERS: StringGuc = GucSetting::<Option<std::ffi::CString>>::new(None);
pub static OTLP_SERVICE_NAME: StringGuc = GucSetting::<Option<std::ffi::CString>>::new(Some(c"postgresql"));
pub static OTLP_INCLUDE_QUERY_TEXT: GucSetting<bool> = GucSetting::<bool>::new(true);
pub static OTLP_EXPORT_INTERVAL_MS: GucSetting<i32> = GucSetting::<i32>::new(1000);
pub static OTLP_BATCH_SIZE: GucSetting<i32> = GucSetting::<i32>::new(512);
pub static OTLP_TIMEOUT_MS: GucSetting<i32> = GucSetting::<i32>::new(5000);
pub static ARCHIVE_DATABASE: GucSetting<Option<std::ffi::CString>> =
    GucSetting::<Option<std::ffi::CString>>::new(None);
pub static RETENTION_DAYS: GucSetting<i32> = GucSetting::<i32>::new(30);
pub static MAX_ARCHIVE_SIZE_MB: GucSetting<i32> = GucSetting::<i32>::new(1024);
pub static MAX_PLANS_PER_QUERY: GucSetting<i32> = GucSetting::<i32>::new(20);

pub fn register() {
    GucRegistry::define_int_guc(
        c"pg_profiler.force_max_misses",
        c"Gives up a forced plan after this many executions in a row with another plan.",
        c"0 never gives up. A forced plan that is given up stays listed with status failed.",
        &FORCE_MAX_MISSES,
        0,
        1_000_000,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_enum_guc(
        c"pg_profiler.auto_correction",
        c"Fixes queries whose plan changed for the worse by forcing the best earlier plan.",
        c"off: nothing, report: only record the proposals in pg_profiler_corrections, on: force the plan, check that it helps and take it away if it does not. Runs in the archiver, so it needs the archive database.",
        &AUTO_CORRECTION,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.correction_window",
        c"Length of the recent period that is checked for a regression, in seconds.",
        c"",
        &CORRECTION_WINDOW,
        60,
        2_592_000,
        GucContext::Suset,
        GucFlags::UNIT_S,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.correction_baseline",
        c"Length of the period before the recent one in which the good plan is looked for, in seconds.",
        c"",
        &CORRECTION_BASELINE,
        60,
        31_536_000,
        GucContext::Suset,
        GucFlags::UNIT_S,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.correction_min_calls",
        c"Executions needed in the recent period and with the good plan before a query is corrected.",
        c"",
        &CORRECTION_MIN_CALLS,
        2,
        i32::MAX,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_float_guc(
        c"pg_profiler.correction_min_ratio",
        c"How many times slower than with the good plan a query must have become to be corrected.",
        c"",
        &CORRECTION_MIN_RATIO,
        1.0,
        1.0e6,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_float_guc(
        c"pg_profiler.correction_min_gain",
        c"How many times faster than before a forced plan must be to be kept.",
        c"",
        &CORRECTION_MIN_GAIN,
        1.0,
        1.0e6,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.correction_verify_calls",
        c"Executions of a forced plan needed to decide whether it helps.",
        c"",
        &CORRECTION_VERIFY_CALLS,
        1,
        i32::MAX,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.correction_verify_timeout",
        c"A forced plan that has not been run often enough to decide after this many seconds is taken away.",
        c"",
        &CORRECTION_VERIFY_TIMEOUT,
        10,
        i32::MAX,
        GucContext::Suset,
        GucFlags::UNIT_S,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.correction_cooldown",
        c"Seconds before a query whose correction was taken away or failed is tried again.",
        c"",
        &CORRECTION_COOLDOWN,
        0,
        i32::MAX,
        GucContext::Suset,
        GucFlags::UNIT_S,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.correction_max_forced",
        c"No plan is forced automatically while this many plans are forced in the instance.",
        c"",
        &CORRECTION_MAX_FORCED,
        1,
        64,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.apply_hints",
        c"Applies the planner hints and forced plans stored in pg_profiler.",
        c"Turn off to plan every query without hints or forced plans.",
        &APPLY_HINTS,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.enabled",
        c"Enables recording of statement executions.",
        c"",
        &ENABLED,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_enum_guc(
        c"pg_profiler.track",
        c"Selects which statements are recorded.",
        c"none: nothing, top: top-level statements only, all: also nested statements.",
        &TRACK,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.track_utility",
        c"Selects whether utility commands (DDL etc.) are recorded.",
        c"",
        &TRACK_UTILITY,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_float_guc(
        c"pg_profiler.sample_rate",
        c"Fraction of top-level statements that are recorded.",
        c"Nested statements follow the decision made for their top-level statement.",
        &SAMPLE_RATE,
        0.0,
        1.0,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_float_guc(
        c"pg_profiler.min_duration_ms",
        c"Statements faster than this are not recorded.",
        c"Errors are always recorded.",
        &MIN_DURATION_MS,
        0.0,
        f64::from(i32::MAX),
        GucContext::Suset,
        GucFlags::UNIT_MS,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.buffer_size",
        c"Number of statement executions kept in the ring buffer.",
        c"Each slot costs roughly sizeof(record) + max_query_len bytes of shared memory.",
        &BUFFER_SIZE,
        100,
        1_000_000,
        GucContext::Postmaster,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.max_query_len",
        c"Maximum number of bytes of query text stored per execution.",
        c"0 disables query text capture.",
        &MAX_QUERY_LEN,
        0,
        65_536,
        GucContext::Postmaster,
        GucFlags::UNIT_BYTE,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.max_param_len",
        c"Maximum bytes of bind-parameter text stored per execution.",
        c"0 (the default) allocates no space for parameters, so they can never be captured.",
        &MAX_PARAM_LEN,
        0,
        16_384,
        GucContext::Postmaster,
        GucFlags::UNIT_BYTE,
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.capture_params",
        c"Record bind parameter values (sensitive: may contain personal data).",
        c"Only effective when pg_profiler.max_param_len is greater than 0.",
        &CAPTURE_PARAMS,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.events_buffer_size",
        c"Number of events (logins, deadlocks, lock waits, ...) kept in the event ring.",
        c"",
        &EVENTS_BUFFER_SIZE,
        10,
        1_000_000,
        GucContext::Postmaster,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.event_detail_len",
        c"Maximum bytes of detail text stored per event.",
        c"",
        &EVENT_DETAIL_LEN,
        0,
        16_384,
        GucContext::Postmaster,
        GucFlags::UNIT_BYTE,
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.track_events",
        c"Selects whether non-statement events are recorded.",
        c"",
        &TRACK_EVENTS,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.running_query_len",
        c"Bytes of query text kept per backend for the running-statements view.",
        c"",
        &RUNNING_QUERY_LEN,
        0,
        16_384,
        GucContext::Postmaster,
        GucFlags::UNIT_BYTE,
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.track_running",
        c"Selects whether the currently running statement of each backend is published.",
        c"",
        &TRACK_RUNNING,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.capture_plans",
        c"Store the plan of each statement the first time a new plan shape is seen.",
        c"Plan text can contain constants from the query. Needs pg_profiler.max_plan_len > 0.",
        &CAPTURE_PLANS,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_enum_guc(
        c"pg_profiler.plan_format",
        c"Format of captured plans.",
        c"text: EXPLAIN text, json: EXPLAIN (FORMAT JSON).",
        &PLAN_FORMAT,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.plan_buffer_size",
        c"Number of plans kept in the plan ring.",
        c"",
        &PLAN_BUFFER_SIZE,
        10,
        100_000,
        GucContext::Postmaster,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.max_plan_len",
        c"Maximum bytes of plan text stored per plan.",
        c"0 disables plan capture and allocates no space for it.",
        &MAX_PLAN_LEN,
        0,
        1_048_576,
        GucContext::Postmaster,
        GucFlags::UNIT_BYTE,
    );
    GucRegistry::define_float_guc(
        c"pg_profiler.plan_sample_rate",
        c"Fraction of statements run with row counting so that outliers can be stored with actual rows.",
        c"0 (the default) never counts rows. Counting is cheap but not free.",
        &PLAN_SAMPLE_RATE,
        0.0,
        1.0,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_float_guc(
        c"pg_profiler.plan_outlier_ms",
        c"A sampled statement slower than this has its plan stored with actual rows.",
        c"0 disables the slow-statement trigger.",
        &PLAN_OUTLIER_MS,
        0.0,
        f64::from(i32::MAX),
        GucContext::Suset,
        GucFlags::UNIT_MS,
    );
    GucRegistry::define_float_guc(
        c"pg_profiler.plan_misestimate_ratio",
        c"A sampled statement with a row estimate off by more than this factor has its plan stored.",
        c"0 disables the misestimate trigger.",
        &PLAN_MISESTIMATE_RATIO,
        0.0,
        1.0e9,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_enum_guc(
        c"pg_profiler.stats_capture",
        c"Which statements are aggregated into per-interval statistics.",
        c"all: every tracked statement, auto: only queries with a run of at least stats_auto_min_ms, none: off.",
        &STATS_CAPTURE,
        GucContext::Suset,
        GucFlags::default(),
    );
    GucRegistry::define_float_guc(
        c"pg_profiler.stats_auto_min_ms",
        c"In auto capture mode, the run time that makes a query worth tracking.",
        c"",
        &STATS_AUTO_MIN_MS,
        0.0,
        f64::from(i32::MAX),
        GucContext::Suset,
        GucFlags::UNIT_MS,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.stats_interval",
        c"Length of one statistics interval, in seconds.",
        c"Should divide a day evenly so that intervals line up with the clock.",
        &STATS_INTERVAL,
        5,
        86_400,
        GucContext::Postmaster,
        GucFlags::UNIT_S,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.stats_entries",
        c"Distinct (database, role, query, plan) entries kept per statistics interval.",
        c"Memory is allocated for four intervals of this many entries (about 500 bytes each) plus one query text per entry.",
        &STATS_ENTRIES,
        100,
        1_000_000,
        GucContext::Postmaster,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.stats_text_len",
        c"Bytes of query text kept per query for the statistics.",
        c"",
        &STATS_TEXT_LEN,
        0,
        65_536,
        GucContext::Postmaster,
        GucFlags::UNIT_BYTE,
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.archive",
        c"Store closed statistics intervals in the archive database.",
        c"",
        &ARCHIVE,
        GucContext::Sighup,
        GucFlags::default(),
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.otlp_enabled",
        c"Send recorded statements as OpenTelemetry spans to a collector (OTLP/HTTP).",
        c"Starts the exporter worker; it needs a server restart. See pg_profiler_export_info().",
        &OTLP_ENABLED,
        GucContext::Postmaster,
        GucFlags::default(),
    );
    GucRegistry::define_string_guc(
        c"pg_profiler.otlp_endpoint",
        c"Base URL of the OTLP collector; spans go to <endpoint>/v1/traces.",
        c"Only plain http:// is supported (no TLS): use a collector next to the server.",
        &OTLP_ENDPOINT,
        GucContext::Sighup,
        GucFlags::SUPERUSER_ONLY,
    );
    GucRegistry::define_string_guc(
        c"pg_profiler.otlp_headers",
        c"Extra HTTP headers for the collector, as name=value pairs separated by commas.",
        c"For example authorization=Bearer abc. Only superusers can see this setting.",
        &OTLP_HEADERS,
        GucContext::Sighup,
        GucFlags::SUPERUSER_ONLY,
    );
    GucRegistry::define_string_guc(
        c"pg_profiler.otlp_service_name",
        c"The service.name resource attribute of the exported spans.",
        c"",
        &OTLP_SERVICE_NAME,
        GucContext::Sighup,
        GucFlags::default(),
    );
    GucRegistry::define_bool_guc(
        c"pg_profiler.otlp_include_query_text",
        c"Put the statement text in the exported spans (db.query.text).",
        c"The text is not normalised and may contain literal values. Bind parameters are never exported.",
        &OTLP_INCLUDE_QUERY_TEXT,
        GucContext::Sighup,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.otlp_export_interval_ms",
        c"How often the exporter looks for new statements to send.",
        c"",
        &OTLP_EXPORT_INTERVAL_MS,
        10,
        60_000,
        GucContext::Sighup,
        GucFlags::UNIT_MS,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.otlp_batch_size",
        c"Statements per request to the collector.",
        c"",
        &OTLP_BATCH_SIZE,
        1,
        100_000,
        GucContext::Sighup,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.otlp_timeout_ms",
        c"How long to wait for the collector to answer a request.",
        c"",
        &OTLP_TIMEOUT_MS,
        100,
        600_000,
        GucContext::Sighup,
        GucFlags::UNIT_MS,
    );
    GucRegistry::define_string_guc(
        c"pg_profiler.archive_database",
        c"Database that stores the statistics history; needs CREATE EXTENSION pg_profiler.",
        c"Defaults to postgres when empty.",
        &ARCHIVE_DATABASE,
        GucContext::Postmaster,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.retention_days",
        c"Days of statistics history to keep (0 keeps everything).",
        c"",
        &RETENTION_DAYS,
        0,
        36_500,
        GucContext::Sighup,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.max_archive_size_mb",
        c"Size cap of the statistics history; the oldest day is dropped when it is exceeded (0 = no cap).",
        c"",
        &MAX_ARCHIVE_SIZE_MB,
        0,
        i32::MAX,
        GucContext::Sighup,
        GucFlags::UNIT_MB,
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.max_plans_per_query",
        c"Plans kept per query in the history; the least recently seen are removed (0 = no cap).",
        c"",
        &MAX_PLANS_PER_QUERY,
        0,
        10_000,
        GucContext::Sighup,
        GucFlags::default(),
    );
    GucRegistry::define_int_guc(
        c"pg_profiler.wait_sample_ms",
        c"How often the wait sampler looks at what running statements wait for, in milliseconds.",
        c"0 disables wait sampling. Needs pg_profiler.track_running. Statements shorter than the period show no waits.",
        &WAIT_SAMPLE_MS,
        0,
        1000,
        GucContext::Postmaster,
        GucFlags::UNIT_MS,
    );
}
