-- span identity: a top-level statement starts a trace, what it runs joins it
SET pg_profiler.track = 'all';
SELECT pg_profiler_reset();
CREATE FUNCTION regress_span_fn() RETURNS int LANGUAGE plpgsql AS
$$ BEGIN RETURN (SELECT 7 AS regress_span_inner); END $$;
SELECT regress_span_fn() AS regress_span_outer;
SELECT 1 AS regress_span_other;
DO $$ BEGIN PERFORM 5 AS regress_span_in_do; END $$;
-- fails while it is planned (1 / 0 is folded then): it still gets ids
SELECT 1 / 0 AS regress_span_error;

CREATE VIEW regress_spans AS
SELECT p.seq, p.nesting, p.query, s.trace_id, s.span_id, s.parent_span_id
  FROM pg_profiler() p JOIN pg_profiler_spans() s USING (seq)
 WHERE p.query LIKE '%regress_span\_%' AND p.query NOT LIKE '%regress_spans%' AND p.query NOT LIKE 'CREATE%';

-- ids have the right length
SELECT count(*) AS statements, bool_and(length(trace_id) = 32 AND length(span_id) = 16) AS id_lengths,
       bool_and(trace_id <> repeat('0', 32) AND span_id <> repeat('0', 16)) AS non_zero
  FROM regress_spans;

-- the function's statements: the inner one joins the outer one's trace and has it as its parent
SELECT i.nesting AS inner_level, o.nesting AS outer_level,
       i.trace_id = o.trace_id AS same_trace,
       i.parent_span_id = o.span_id AS inner_parent_is_outer,
       o.parent_span_id IS NULL AS outer_is_top
  FROM regress_spans i, regress_spans o
 WHERE i.query LIKE '%regress_span_inner%' AND o.query LIKE '%regress_span_outer%';

-- another top-level statement is another trace
SELECT a.trace_id <> b.trace_id AS different_traces, a.span_id <> b.span_id AS different_spans
  FROM regress_spans a, regress_spans b
 WHERE a.query LIKE '%regress_span_outer%' AND b.query LIKE '%regress_span_other%';

-- a statement inside a utility statement (DO) has it as its parent
SELECT i.parent_span_id = d.span_id AS inside_do, i.trace_id = d.trace_id AS same_trace, d.parent_span_id IS NULL AS do_is_top
  FROM regress_spans i, regress_spans d
 WHERE i.query LIKE '%regress_span_in_do%' AND d.query LIKE 'DO %regress_span_in_do%' AND d.nesting = 0 AND i.nesting > 0;

SELECT count(*) AS limited FROM pg_profiler_spans(2);
DROP VIEW regress_spans;
DROP FUNCTION regress_span_fn();
