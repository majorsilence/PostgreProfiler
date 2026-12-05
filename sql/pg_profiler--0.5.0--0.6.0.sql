-- Upgrade pg_profiler 0.5.0 -> 0.6.0: saved traces (the pg_profiler_traces tables, saving the
-- buffers, recordings collected by the archiver, client traces for imports and standbys), and
-- pg_profiler_runtime_stats, which on a standby now shows only the standby's own intervals,
-- and table privileges that let profiler_admin record correction attempts.
-- scripts/test-upgrade.sh checks that an upgraded database matches a fresh 0.6.0 install.

-- pg_profiler_auto_correct() runs as its caller and records its attempts (also the proposals
-- of a dry run); the purge removes old ones. 0.5.0 forgot to let profiler_admin do that.
GRANT INSERT, UPDATE, DELETE ON pg_profiler_hist_corrections TO profiler_admin;

-- On a standby the history tables are the primary's copy, so only the standby's own intervals
-- in memory count.
CREATE OR REPLACE VIEW pg_profiler_runtime_stats AS
    SELECT * FROM pg_profiler_hist_stats WHERE NOT pg_is_in_recovery()
    UNION ALL
    SELECT * FROM pg_profiler_stats_memory(true) m
     WHERE pg_is_in_recovery()
        OR m.interval_start > coalesce((SELECT max(interval_start) FROM pg_profiler_hist_stats), '-infinity');

-- One row per saved trace. state: recording (rows are still being added) or done.
CREATE TABLE pg_profiler_traces (
    id             bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name           text        NOT NULL UNIQUE CHECK (name <> ''),
    source         text        NOT NULL CHECK (source IN ('buffer', 'recording', 'client')),
    state          text        NOT NULL CHECK (state IN ('recording', 'done')),
    created        timestamptz NOT NULL DEFAULT now(),
    created_by     name        NOT NULL DEFAULT current_user,
    stopped        timestamptz,
    -- a recording stops at this time, or when it holds this many statements
    stop_at        timestamptz,
    max_statements bigint,
    filter         jsonb       NOT NULL DEFAULT '{}',
    -- where a client trace was captured (null: this server)
    server         text,
    -- the server's limits when the rows were captured, to tell clipped text from complete text
    max_query_len  int,
    max_param_len  int,
    -- recording cursors: the last sequence numbers read from the statement and event buffers
    next_seq       bigint,
    next_event_seq bigint,
    statements     bigint      NOT NULL DEFAULT 0,
    events         bigint      NOT NULL DEFAULT 0,
    -- statements overwritten in the buffer before the recording could read them
    lost           bigint      NOT NULL DEFAULT 0,
    note           text
);

-- The statements of a trace: the columns of pg_profiler(), plus the role and database names
-- (OIDs mean nothing on another server, where a trace may be replayed).
CREATE TABLE pg_profiler_trace_statements (
    trace_id            bigint      NOT NULL REFERENCES pg_profiler_traces (id) ON DELETE CASCADE,
    seq                 bigint      NOT NULL,
    start_time          timestamptz,
    xact_start          timestamptz,
    userid              oid,
    dbid                oid,
    username            text,
    datname             text,
    pid                 int,
    application_name    text,
    client_addr         text,
    xid                 bigint,
    queryid             bigint,
    plan_id             bigint,
    cmd_type            text,
    nesting             int,
    exec_time_ms        float8,
    plan_time_ms        float8,
    cpu_user_ms         float8,
    cpu_sys_ms          float8,
    rows                bigint,
    shared_blks_hit     bigint,
    shared_blks_read    bigint,
    shared_blks_dirtied bigint,
    shared_blks_written bigint,
    temp_blks_read      bigint,
    temp_blks_written   bigint,
    blk_read_time_ms    float8,
    blk_write_time_ms   float8,
    wal_records         bigint,
    wal_fpi             bigint,
    wal_bytes           bigint,
    sqlstate            text,
    query               text,
    params              text,
    PRIMARY KEY (trace_id, seq)
);

-- The events of a trace (logins, deadlocks, lock waits, cancels, ...).
CREATE TABLE pg_profiler_trace_events (
    trace_id         bigint      NOT NULL REFERENCES pg_profiler_traces (id) ON DELETE CASCADE,
    seq              bigint      NOT NULL,
    ts               timestamptz,
    kind             text,
    pid              int,
    userid           oid,
    dbid             oid,
    username         text,
    datname          text,
    application_name text,
    client_addr      text,
    sqlstate         text,
    duration_ms      float8,
    detail           text,
    PRIMARY KEY (trace_id, seq)
);

-- Check a trace filter and drop its empty entries. The keys are the live trace's filters:
-- text (in the statement, parameters, application or SQLSTATE), application, user, database
-- (parts of the name), cmd (select, insert, ..., utility), min_ms, errors_only, top_level_only.
CREATE FUNCTION pg_profiler_trace_filter(trace_filter jsonb) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    k text;
    f jsonb;
BEGIN
    IF trace_filter IS NULL OR trace_filter = 'null'::jsonb THEN
        RETURN '{}';
    END IF;
    IF jsonb_typeof(trace_filter) <> 'object' THEN
        RAISE EXCEPTION 'a trace filter must be a JSON object';
    END IF;
    FOR k IN SELECT jsonb_object_keys(trace_filter) LOOP
        IF k NOT IN ('text', 'application', 'user', 'database', 'cmd', 'min_ms', 'errors_only', 'top_level_only') THEN
            RAISE EXCEPTION 'unknown trace filter "%"', k
                USING HINT = 'The filters are text, application, user, database, cmd, min_ms, errors_only and top_level_only.';
        END IF;
    END LOOP;
    -- leave out empty text, zero and false: they do not filter
    SELECT coalesce(jsonb_object_agg(key, value), '{}') INTO f
      FROM jsonb_each(trace_filter)
     WHERE value <> 'null'::jsonb AND value <> '""'::jsonb AND value <> 'false'::jsonb AND value <> '0'::jsonb;
    BEGIN
        PERFORM (f->>'min_ms')::float8, (f->>'errors_only')::bool, (f->>'top_level_only')::bool;
    EXCEPTION WHEN others THEN
        RAISE EXCEPTION 'min_ms must be a number, errors_only and top_level_only true or false';
    END;
    IF f ? 'cmd' AND f->>'cmd' NOT IN ('select', 'insert', 'update', 'delete', 'merge', 'utility') THEN
        RAISE EXCEPTION 'unknown statement type "%"', f->>'cmd'
            USING HINT = 'Use select, insert, update, delete, merge or utility.';
    END IF;
    RETURN f;
END $$;

-- Does a statement pass a (checked) filter? Text filters ignore case, like the live trace.
CREATE FUNCTION pg_profiler_trace_match(
    f jsonb, query text, params text, application_name text, username text, datname text,
    cmd_type text, exec_time_ms float8, sqlstate text, nesting int)
RETURNS bool LANGUAGE sql IMMUTABLE AS $$
    SELECT (NOT f ? 'text'
            OR strpos(lower(coalesce(query, '')), lower(f->>'text')) > 0
            OR strpos(lower(coalesce(params, '')), lower(f->>'text')) > 0
            OR strpos(lower(coalesce(application_name, '')), lower(f->>'text')) > 0
            OR strpos(lower(coalesce(sqlstate, '')), lower(f->>'text')) > 0)
       AND (NOT f ? 'application' OR strpos(lower(coalesce(application_name, '')), lower(f->>'application')) > 0)
       AND (NOT f ? 'user' OR strpos(lower(coalesce(username, '')), lower(f->>'user')) > 0)
       AND (NOT f ? 'database' OR strpos(lower(coalesce(datname, '')), lower(f->>'database')) > 0)
       AND (NOT f ? 'cmd' OR cmd_type = f->>'cmd')
       AND (NOT f ? 'min_ms' OR exec_time_ms >= (f->>'min_ms')::float8)
       AND (NOT f ? 'errors_only' OR NOT (f->>'errors_only')::bool OR sqlstate IS NOT NULL)
       AND (NOT f ? 'top_level_only' OR NOT (f->>'top_level_only')::bool OR nesting = 0)
$$;

-- Events only have the application, user and database filters.
CREATE FUNCTION pg_profiler_trace_event_match(f jsonb, application_name text, username text, datname text)
RETURNS bool LANGUAGE sql IMMUTABLE AS $$
    SELECT (NOT f ? 'application' OR strpos(lower(coalesce(application_name, '')), lower(f->>'application')) > 0)
       AND (NOT f ? 'user' OR strpos(lower(coalesce(username, '')), lower(f->>'user')) > 0)
       AND (NOT f ? 'database' OR strpos(lower(coalesce(datname, '')), lower(f->>'database')) > 0)
$$;

-- Copy the statements and events after the given sequence numbers that pass the filter into a
-- trace. The web UI's own statements are never copied, nor those of exclude_pid. Reports the
-- range of sequence numbers it read (all rows, not only the copied ones) and what it copied.
CREATE FUNCTION pg_profiler_trace_copy(
    trace bigint, f jsonb, after_seq bigint, after_event_seq bigint, max_rows int,
    max_copied bigint DEFAULT NULL, stop_at timestamptz DEFAULT NULL, exclude_pid int DEFAULT NULL,
    OUT first_seq bigint, OUT last_seq bigint, OUT copied bigint,
    OUT first_event_seq bigint, OUT last_event_seq bigint, OUT copied_events bigint)
LANGUAGE plpgsql
SET search_path FROM CURRENT
AS $$
BEGIN
    WITH s AS MATERIALIZED (
        SELECT * FROM pg_profiler_since(after_seq, max_rows)
    ), keep AS (
        SELECT s.*, r.rolname::text AS username, d.datname::text AS datname
          FROM s
          LEFT JOIN pg_catalog.pg_roles r ON r.oid = s.userid
          LEFT JOIN pg_catalog.pg_database d ON d.oid = s.dbid
         WHERE s.application_name IS DISTINCT FROM 'pg_profiler_ui'
           AND s.pid IS DISTINCT FROM exclude_pid
           AND (stop_at IS NULL OR s.start_time <= stop_at)
           AND pg_profiler_trace_match(f, s.query, s.params, s.application_name, r.rolname::text,
                                       d.datname::text, s.cmd_type, s.exec_time_ms, s.sqlstate, s.nesting)
         ORDER BY s.seq
         LIMIT max_copied
    ), ins AS (
        INSERT INTO pg_profiler_trace_statements (
            trace_id, seq, start_time, xact_start, userid, dbid, username, datname, pid,
            application_name, client_addr, xid, queryid, plan_id, cmd_type, nesting,
            exec_time_ms, plan_time_ms, cpu_user_ms, cpu_sys_ms, rows,
            shared_blks_hit, shared_blks_read, shared_blks_dirtied, shared_blks_written,
            temp_blks_read, temp_blks_written, blk_read_time_ms, blk_write_time_ms,
            wal_records, wal_fpi, wal_bytes, sqlstate, query, params)
        SELECT trace, k.seq, k.start_time, k.xact_start, k.userid, k.dbid, k.username, k.datname, k.pid,
               k.application_name, k.client_addr, k.xid, k.queryid, k.plan_id, k.cmd_type, k.nesting,
               k.exec_time_ms, k.plan_time_ms, k.cpu_user_ms, k.cpu_sys_ms, k.rows,
               k.shared_blks_hit, k.shared_blks_read, k.shared_blks_dirtied, k.shared_blks_written,
               k.temp_blks_read, k.temp_blks_written, k.blk_read_time_ms, k.blk_write_time_ms,
               k.wal_records, k.wal_fpi, k.wal_bytes, k.sqlstate, k.query, k.params
          FROM keep k
        RETURNING 1
    )
    SELECT min(s.seq), max(s.seq), (SELECT count(*) FROM ins)
      INTO first_seq, last_seq, copied
      FROM s;

    WITH e AS MATERIALIZED (
        SELECT * FROM pg_profiler_events_since(after_event_seq, max_rows)
    ), ins AS (
        INSERT INTO pg_profiler_trace_events (
            trace_id, seq, ts, kind, pid, userid, dbid, username, datname,
            application_name, client_addr, sqlstate, duration_ms, detail)
        SELECT trace, e.seq, e.ts, e.kind, e.pid, e.userid, e.dbid, r.rolname::text, d.datname::text,
               e.application_name, e.client_addr, e.sqlstate, e.duration_ms, e.detail
          FROM e
          LEFT JOIN pg_catalog.pg_roles r ON r.oid = e.userid
          LEFT JOIN pg_catalog.pg_database d ON d.oid = e.dbid
         WHERE e.application_name IS DISTINCT FROM 'pg_profiler_ui'
           AND e.pid IS DISTINCT FROM exclude_pid
           AND (stop_at IS NULL OR e.ts <= stop_at)
           AND pg_profiler_trace_event_match(f, e.application_name, r.rolname::text, d.datname::text)
        RETURNING 1
    )
    SELECT min(e.seq), max(e.seq), (SELECT count(*) FROM ins)
      INTO first_event_seq, last_event_seq, copied_events
      FROM e;
END $$;

-- Save what the statement and event buffers hold now as a new trace. Returns its id.
CREATE FUNCTION pg_profiler_trace_save(trace_name text, trace_filter jsonb DEFAULT '{}', note text DEFAULT NULL)
RETURNS bigint
LANGUAGE plpgsql
SET search_path FROM CURRENT
AS $$
DECLARE
    f jsonb := pg_profiler_trace_filter(trace_filter);
    t bigint;
    c record;
BEGIN
    IF pg_is_in_recovery() THEN
        RAISE EXCEPTION 'a standby cannot save a trace: it is read-only'
            USING HINT = 'The web UI can record a standby into the primary (PROFILER_ARCHIVE_DB_URL), or export the trace to a file.';
    END IF;
    INSERT INTO pg_profiler_traces (name, source, state, filter, stopped, max_query_len, max_param_len, note)
    VALUES (trace_name, 'buffer', 'done', f, now(),
            (SELECT setting::int FROM pg_catalog.pg_settings WHERE name = 'pg_profiler.max_query_len'), (SELECT setting::int FROM pg_catalog.pg_settings WHERE name = 'pg_profiler.max_param_len'), note)
    RETURNING id INTO t;
    SELECT * INTO c FROM pg_profiler_trace_copy(t, f, -1, -1, 2147483647);
    UPDATE pg_profiler_traces tr SET statements = c.copied, events = c.copied_events WHERE tr.id = t;
    RETURN t;
END $$;

-- Start a recording: from now on, the archiver copies the statements and events that pass the
-- filter into the trace, until pg_profiler_trace_stop(), the duration is over or the trace holds
-- max_statements statements. Returns the trace's id.
CREATE FUNCTION pg_profiler_trace_start(
    trace_name text, trace_filter jsonb DEFAULT '{}', max_statements bigint DEFAULT 1000000,
    duration interval DEFAULT NULL, note text DEFAULT NULL)
RETURNS bigint
LANGUAGE plpgsql
SET search_path FROM CURRENT
AS $$
DECLARE
    f jsonb := pg_profiler_trace_filter(trace_filter);
    archive_db text := coalesce(nullif(current_setting('pg_profiler.archive_database', true), ''), 'postgres');
    t bigint;
BEGIN
    IF pg_is_in_recovery() THEN
        RAISE EXCEPTION 'a standby cannot record a trace: it is read-only'
            USING HINT = 'The web UI can record a standby into the primary (PROFILER_ARCHIVE_DB_URL).';
    END IF;
    IF max_statements IS NOT NULL AND max_statements <= 0 THEN
        RAISE EXCEPTION 'max_statements must be greater than zero';
    END IF;
    IF duration IS NOT NULL AND duration <= interval '0' THEN
        RAISE EXCEPTION 'duration must be greater than zero';
    END IF;
    INSERT INTO pg_profiler_traces (name, source, state, filter, stop_at, max_statements,
                                    max_query_len, max_param_len, next_seq, next_event_seq, note)
    SELECT trace_name, 'recording', 'recording', f, now() + duration, max_statements,
           (SELECT setting::int FROM pg_catalog.pg_settings WHERE name = 'pg_profiler.max_query_len'), (SELECT setting::int FROM pg_catalog.pg_settings WHERE name = 'pg_profiler.max_param_len'),
           i.next_seq - 1, i.events_total_written - 1, note
      FROM pg_profiler_info() i
    RETURNING id INTO t;
    IF current_database() <> archive_db THEN
        RAISE WARNING 'the archiver collects recordings in database "%" only', archive_db
            USING HINT = 'Start the recording there, or run pg_profiler_trace_collect() in this database yourself.';
    ELSIF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_stat_activity WHERE backend_type = 'pg_profiler archiver') THEN
        RAISE WARNING 'the pg_profiler archiver is not running, so nothing is collected yet';
    END IF;
    RETURN t;
END $$;

-- Collect new rows for one recording. Returns why the recording stopped, or null if it goes on.
CREATE FUNCTION pg_profiler_trace_collect_one(trace bigint, max_rows int, exclude_pid int) RETURNS text
LANGUAGE plpgsql
SET search_path FROM CURRENT
AS $$
DECLARE
    t record;
    c record;
    head bigint;
    event_head bigint;
    why text;
BEGIN
    SELECT * INTO t FROM pg_profiler_traces tr WHERE tr.id = trace;
    SELECT i.next_seq - 1, i.events_total_written - 1 INTO head, event_head FROM pg_profiler_info() i;
    IF t.next_seq > head OR t.next_event_seq > event_head THEN
        -- the buffers start again at zero after a restart
        why := 'the server restarted';
    ELSE
        SELECT * INTO c FROM pg_profiler_trace_copy(t.id, t.filter, t.next_seq, t.next_event_seq, max_rows,
                                                     t.max_statements - t.statements, t.stop_at, exclude_pid);
        UPDATE pg_profiler_traces tr
           SET next_seq = coalesce(c.last_seq, tr.next_seq),
               next_event_seq = coalesce(c.last_event_seq, tr.next_event_seq),
               statements = tr.statements + c.copied,
               events = tr.events + c.copied_events,
               lost = tr.lost + greatest(coalesce(c.first_seq - tr.next_seq - 1, 0), 0)
         WHERE tr.id = t.id;
        IF t.max_statements IS NOT NULL AND t.statements + c.copied >= t.max_statements THEN
            why := 'it reached its statement limit';
        ELSIF t.stop_at IS NOT NULL AND now() >= t.stop_at THEN
            why := 'its time was up';
        END IF;
    END IF;
    IF why IS NOT NULL THEN
        UPDATE pg_profiler_traces tr
           SET state = 'done', stopped = now(), note = concat_ws('; ', tr.note, 'stopped: ' || why)
         WHERE tr.id = t.id;
    END IF;
    RETURN why;
END $$;

-- One round of recording: copy the new rows of every running recording. The archiver runs this
-- every second in the archive database (and leaves its own statements out).
CREATE FUNCTION pg_profiler_trace_collect(max_rows int DEFAULT 100000)
RETURNS TABLE (trace_id bigint, name text, state text, statements bigint, events bigint, lost bigint)
LANGUAGE plpgsql
SET search_path FROM CURRENT
AS $$
DECLARE
    t record;
    me int;
    done bigint[] := '{}';
BEGIN
    IF pg_is_in_recovery() THEN
        RETURN;
    END IF;
    SELECT CASE WHEN a.backend_type = 'pg_profiler archiver' THEN a.pid END INTO me
      FROM pg_catalog.pg_stat_activity a WHERE a.pid = pg_backend_pid();
    FOR t IN SELECT tr.id FROM pg_profiler_traces tr
              WHERE tr.state = 'recording' AND tr.source = 'recording'
              ORDER BY tr.id FOR UPDATE SKIP LOCKED LOOP
        PERFORM pg_profiler_trace_collect_one(t.id, max_rows, me);
        done := done || t.id;
    END LOOP;
    RETURN QUERY SELECT tr.id, tr.name, tr.state, tr.statements, tr.events, tr.lost
                   FROM pg_profiler_traces tr WHERE tr.id = ANY (done) ORDER BY tr.id;
END $$;

-- Stop a recording (after collecting what it has not read yet), or end a client trace.
-- False if there is no such trace or it was not recording.
CREATE FUNCTION pg_profiler_trace_stop(trace_id bigint) RETURNS bool
LANGUAGE plpgsql
SET search_path FROM CURRENT
AS $$
DECLARE
    t record;
BEGIN
    SELECT * INTO t FROM pg_profiler_traces tr WHERE tr.id = trace_id FOR UPDATE;
    IF NOT FOUND OR t.state <> 'recording' THEN
        RETURN false;
    END IF;
    IF t.source = 'recording' AND pg_profiler_trace_collect_one(t.id, 100000, NULL) IS NOT NULL THEN
        RETURN true;   -- it stopped by itself while collecting
    END IF;
    UPDATE pg_profiler_traces tr
       SET state = 'done', stopped = now(),
           note = CASE WHEN t.source = 'recording' THEN concat_ws('; ', tr.note, 'stopped by ' || current_user) ELSE tr.note END
     WHERE tr.id = t.id;
    RETURN true;
END $$;

-- Delete a trace and its rows.
CREATE FUNCTION pg_profiler_trace_delete(trace_id bigint) RETURNS bool
LANGUAGE sql
SET search_path FROM CURRENT
AS $$
    WITH d AS (DELETE FROM pg_profiler_traces WHERE id = $1 RETURNING 1) SELECT count(*) > 0 FROM d
$$;

-- A trace that a client fills with pg_profiler_trace_append() and ends with
-- pg_profiler_trace_stop(): an imported file, or a standby recorded by the web UI.
CREATE FUNCTION pg_profiler_trace_create(
    trace_name text, server text DEFAULT NULL, trace_filter jsonb DEFAULT '{}',
    max_query_len int DEFAULT NULL, max_param_len int DEFAULT NULL, note text DEFAULT NULL)
RETURNS bigint
LANGUAGE plpgsql
SET search_path FROM CURRENT
AS $$
DECLARE
    t bigint;
BEGIN
    INSERT INTO pg_profiler_traces (name, source, state, filter, server, max_query_len, max_param_len, note)
    VALUES (trace_name, 'client', 'recording', pg_profiler_trace_filter(trace_filter), server,
            max_query_len, max_param_len, note)
    RETURNING id INTO t;
    RETURN t;
END $$;

-- Add statements and events (JSON arrays of objects with the columns of the trace tables;
-- trace_id is ignored) to a client trace. Rows whose seq is already there are skipped.
-- Returns the number of statements added.
CREATE FUNCTION pg_profiler_trace_append(trace_id bigint, statements jsonb, events jsonb DEFAULT NULL)
RETURNS bigint
LANGUAGE plpgsql
SET search_path FROM CURRENT
AS $$
DECLARE
    t record;
    n bigint := 0;
    m bigint := 0;
BEGIN
    SELECT * INTO t FROM pg_profiler_traces tr WHERE tr.id = $1 FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'there is no trace %', $1;
    END IF;
    IF t.source <> 'client' OR t.state <> 'recording' THEN
        RAISE EXCEPTION 'rows can only be added to a trace made with pg_profiler_trace_create() that is not stopped';
    END IF;
    IF $2 IS NOT NULL AND jsonb_typeof($2) = 'array' THEN
        WITH ins AS (
            INSERT INTO pg_profiler_trace_statements (
                trace_id, seq, start_time, xact_start, userid, dbid, username, datname, pid,
                application_name, client_addr, xid, queryid, plan_id, cmd_type, nesting,
                exec_time_ms, plan_time_ms, cpu_user_ms, cpu_sys_ms, rows,
                shared_blks_hit, shared_blks_read, shared_blks_dirtied, shared_blks_written,
                temp_blks_read, temp_blks_written, blk_read_time_ms, blk_write_time_ms,
                wal_records, wal_fpi, wal_bytes, sqlstate, query, params)
            SELECT t.id, x.seq, x.start_time, x.xact_start, x.userid, x.dbid, x.username, x.datname, x.pid,
                   x.application_name, x.client_addr, x.xid, x.queryid, x.plan_id, x.cmd_type, x.nesting,
                   x.exec_time_ms, x.plan_time_ms, x.cpu_user_ms, x.cpu_sys_ms, x.rows,
                   x.shared_blks_hit, x.shared_blks_read, x.shared_blks_dirtied, x.shared_blks_written,
                   x.temp_blks_read, x.temp_blks_written, x.blk_read_time_ms, x.blk_write_time_ms,
                   x.wal_records, x.wal_fpi, x.wal_bytes, x.sqlstate, x.query, x.params
              FROM jsonb_populate_recordset(NULL::pg_profiler_trace_statements, $2) x
            ON CONFLICT ON CONSTRAINT pg_profiler_trace_statements_pkey DO NOTHING
            RETURNING 1
        )
        SELECT count(*) INTO n FROM ins;
    END IF;
    IF $3 IS NOT NULL AND jsonb_typeof($3) = 'array' THEN
        WITH ins AS (
            INSERT INTO pg_profiler_trace_events (
                trace_id, seq, ts, kind, pid, userid, dbid, username, datname,
                application_name, client_addr, sqlstate, duration_ms, detail)
            SELECT t.id, x.seq, x.ts, x.kind, x.pid, x.userid, x.dbid, x.username, x.datname,
                   x.application_name, x.client_addr, x.sqlstate, x.duration_ms, x.detail
              FROM jsonb_populate_recordset(NULL::pg_profiler_trace_events, $3) x
            ON CONFLICT ON CONSTRAINT pg_profiler_trace_events_pkey DO NOTHING
            RETURNING 1
        )
        SELECT count(*) INTO m FROM ins;
    END IF;
    UPDATE pg_profiler_traces tr SET statements = tr.statements + n, events = tr.events + m WHERE tr.id = t.id;
    RETURN n;
END $$;

GRANT SELECT ON pg_profiler_traces, pg_profiler_trace_statements, pg_profiler_trace_events TO profiler_reader;
GRANT INSERT, UPDATE, DELETE ON pg_profiler_traces, pg_profiler_trace_statements, pg_profiler_trace_events
      TO profiler_admin;
REVOKE ALL ON FUNCTION pg_profiler_trace_copy(bigint, jsonb, bigint, bigint, int, bigint, timestamptz, int) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_trace_save(text, jsonb, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_trace_start(text, jsonb, bigint, interval, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_trace_collect_one(bigint, int, int) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_trace_collect(int) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_trace_stop(bigint) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_trace_delete(bigint) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_trace_create(text, text, jsonb, int, int, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION pg_profiler_trace_append(bigint, jsonb, jsonb) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_copy(bigint, jsonb, bigint, bigint, int, bigint, timestamptz, int) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_save(text, jsonb, text) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_start(text, jsonb, bigint, interval, text) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_collect_one(bigint, int, int) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_collect(int) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_stop(bigint) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_delete(bigint) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_create(text, text, jsonb, int, int, text) TO profiler_admin;
GRANT EXECUTE ON FUNCTION pg_profiler_trace_append(bigint, jsonb, jsonb) TO profiler_admin;
