-- saved traces: saving the buffers, recordings, client traces, filters and permissions
SET pg_profiler.track = 'top';
SELECT pg_profiler_reset();
SELECT 1 AS regress_trace_a;
SELECT 2 AS regress_trace_b;
SELECT 1 / 0 AS regress_trace_err;

-- filters are checked, and empty entries dropped
SELECT pg_profiler_trace_filter('{"text": "", "min_ms": 0, "errors_only": false, "user": "x"}');
SELECT pg_profiler_trace_filter(NULL);
SELECT pg_profiler_trace_filter('{"bogus": 1}');
SELECT pg_profiler_trace_filter('{"cmd": "drop"}');
SELECT pg_profiler_trace_filter('{"min_ms": "slow"}');
SELECT pg_profiler_trace_filter('[1]');

-- save what the buffers hold: everything, and only the errors
SELECT pg_profiler_trace_save('regress all') > 0 AS saved;
SELECT pg_profiler_trace_save('regress errors', '{"errors_only": true}') > 0 AS saved;
SELECT pg_profiler_trace_save('regress all');
SELECT name, source, state, filter, statements > 0 AS has_rows, stopped IS NOT NULL AS stopped,
       max_query_len = (SELECT setting::int FROM pg_settings WHERE name = 'pg_profiler.max_query_len') AS query_len
  FROM pg_profiler_traces ORDER BY id;
SELECT t.name, s.query, s.sqlstate, s.nesting, s.username = current_user AS username,
       s.datname = current_database() AS datname
  FROM pg_profiler_trace_statements s JOIN pg_profiler_traces t ON t.id = s.trace_id
 WHERE s.query LIKE 'SELECT % AS regress_trace_%'
 ORDER BY t.id, s.seq;

-- a recording holds what runs after it started; this one stops after two statements
SELECT pg_profiler_trace_start('regress rec', '{"application": "regress_rec_app"}', max_statements => 2) AS rec \gset
SET application_name = 'regress_rec_app';
SELECT 10 AS regress_rec_1;
SELECT 11 AS regress_rec_2;
SELECT 12 AS regress_rec_3;
RESET application_name;
SELECT name, state, statements, lost FROM pg_profiler_trace_collect();
SELECT s.query FROM pg_profiler_trace_statements s WHERE s.trace_id = :rec ORDER BY s.seq;
SELECT state, note FROM pg_profiler_traces WHERE id = :rec;
-- nothing left to collect
SELECT count(*) AS collected FROM pg_profiler_trace_collect();

-- stopping by hand collects what is new first
SELECT pg_profiler_trace_start('regress rec 2', '{"application": "regress_rec_app", "cmd": "select"}') AS rec2 \gset
SET application_name = 'regress_rec_app';
SELECT 13 AS regress_rec_4;
RESET application_name;
SELECT pg_profiler_trace_stop(:rec2) AS stopped;
SELECT pg_profiler_trace_stop(:rec2) AS stopped_again;
SELECT state, statements, note LIKE 'stopped by %' AS by_hand FROM pg_profiler_traces WHERE id = :rec2;
SELECT s.query FROM pg_profiler_trace_statements s WHERE s.trace_id = :rec2 ORDER BY s.seq;
SELECT pg_profiler_trace_start('regress bad', duration => interval '-1 second');
SELECT pg_profiler_trace_start('regress bad', max_statements => 0);

-- client traces: rows added from outside (an imported file, a standby)
SELECT pg_profiler_trace_create('regress client', server => 'elsewhere') AS cl \gset
SELECT pg_profiler_trace_append(:cl,
    '[{"seq": 1, "query": "SELECT $1", "params": "$1 = ''7''", "queryid": "-8886085649470066503",
       "nesting": 0, "start_time": "2026-01-01T00:00:00Z", "exec_time_ms": 1.5, "datname": "shop"},
      {"seq": 2, "query": "SELECT 2", "trace_id": 999}]',
    '[{"seq": 1, "kind": "login", "pid": 7}]') AS added;
SELECT pg_profiler_trace_append(:cl, '[{"seq": 2, "query": "again"}]') AS added_again;
SELECT seq, queryid, query, params, exec_time_ms, datname FROM pg_profiler_trace_statements WHERE trace_id = :cl ORDER BY seq;
SELECT pg_profiler_trace_stop(:cl) AS stopped;
SELECT name, source, state, server, statements, events, note FROM pg_profiler_traces WHERE id = :cl;
SELECT pg_profiler_trace_append(:cl, '[]');
SELECT pg_profiler_trace_append(:rec, '[]');
SELECT pg_profiler_trace_append(-1, '[]');

-- permissions: readers read traces, admins change them
CREATE ROLE regress_trace_reader;
GRANT profiler_reader TO regress_trace_reader;
SET ROLE regress_trace_reader;
SELECT count(*) > 0 AS readable FROM pg_profiler_trace_statements;
SELECT pg_profiler_trace_save('regress by reader');
SELECT pg_profiler_trace_delete(:cl);
RESET ROLE;
CREATE ROLE regress_trace_admin;
GRANT profiler_admin TO regress_trace_admin;
SET ROLE regress_trace_admin;
SELECT pg_profiler_trace_save('regress by admin') > 0 AS saved;
SELECT created_by FROM pg_profiler_traces WHERE name = 'regress by admin';
SELECT pg_profiler_trace_delete(id) AS deleted FROM pg_profiler_traces WHERE name = 'regress by admin';
RESET ROLE;
DROP ROLE regress_trace_reader;
DROP ROLE regress_trace_admin;

-- deleting a trace removes its rows
SELECT pg_profiler_trace_delete(:cl) AS deleted;
SELECT pg_profiler_trace_delete(:cl) AS deleted_again;
SELECT count(*) AS rows_left FROM pg_profiler_trace_statements WHERE trace_id = :cl;
SELECT count(*) AS events_left FROM pg_profiler_trace_events WHERE trace_id = :cl;
SELECT pg_profiler_trace_delete(id) FROM pg_profiler_traces;
