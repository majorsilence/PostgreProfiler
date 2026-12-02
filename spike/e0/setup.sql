-- E0 corpus schema and data (baseline statistics).
CREATE EXTENSION IF NOT EXISTS pg_profiler;
DROP TABLE IF EXISTS order_items, orders, products, customers, events CASCADE;

CREATE TABLE customers (id int PRIMARY KEY, name text, region text, email text UNIQUE, tier int);
CREATE TABLE products (id int PRIMARY KEY, name text, category text, price numeric);
CREATE TABLE orders (id int PRIMARY KEY, customer_id int, created timestamptz, status text, total numeric);
CREATE TABLE order_items (id int PRIMARY KEY, order_id int, product_id int, qty int);
CREATE TABLE events (id bigint, at timestamptz, kind text, payload text) PARTITION BY RANGE (at);
CREATE TABLE events_01 PARTITION OF events FOR VALUES FROM ('2026-01-01') TO ('2026-02-01');
CREATE TABLE events_02 PARTITION OF events FOR VALUES FROM ('2026-02-01') TO ('2026-03-01');
CREATE TABLE events_03 PARTITION OF events FOR VALUES FROM ('2026-03-01') TO ('2026-04-01');

INSERT INTO customers SELECT g, 'cust' || g, (ARRAY['north','south','east','west','central'])[1 + g % 5],
       'c' || g || '@example.com', 1 + g % 4 FROM generate_series(1, 2000) g;
INSERT INTO products SELECT g, 'prod' || g, 'cat' || (g % 20), (g % 97) + 0.99 FROM generate_series(1, 500) g;
INSERT INTO orders SELECT g, 1 + (g * 7919) % 2000, now() - ((g * 31) % 400) * interval '1 day',
       CASE WHEN g % 100 < 95 THEN 'done' WHEN g % 100 < 99 THEN 'open' ELSE 'void' END, (g % 100) + 0.5
  FROM generate_series(1, 40000) g;
INSERT INTO order_items SELECT g, 1 + (g * 104729) % 40000, 1 + (g * 31) % 500, 1 + g % 6
  FROM generate_series(1, 120000) g;
INSERT INTO events SELECT g, timestamptz '2026-01-01' + ((g * 37) % 90) * interval '1 day', 'k' || (g % 10), 'p'
  FROM generate_series(1, 30000) g;

CREATE INDEX orders_customer ON orders (customer_id);
CREATE INDEX orders_created ON orders (created);
CREATE INDEX items_order ON order_items (order_id);
CREATE INDEX items_product ON order_items (product_id);
CREATE INDEX events_kind ON events (kind);
ANALYZE;

-- Which plans can the enable_* switches alone produce for a query?  Plans are compared as
-- EXPLAIN (COSTS OFF) text without the "Disabled" markers PG 18 adds.
CREATE OR REPLACE FUNCTION plan_text(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text; o text := '';
BEGIN
  FOR r IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF r !~ '^\s*Disabled: true\s*$' THEN o := o || r || E'\n'; END IF;
  END LOOP;
  RETURN o;
END $$;

CREATE OR REPLACE FUNCTION guc_reach(q text, target text, OUT combos int, OUT distinct_plans int, OUT reached boolean)
LANGUAGE plpgsql AS $$
DECLARE
  names text[] := ARRAY['enable_seqscan','enable_indexscan','enable_indexonlyscan','enable_bitmapscan',
                        'enable_nestloop','enable_hashjoin','enable_mergejoin','enable_material',
                        'enable_memoize','enable_sort','enable_hashagg'];
  n int := array_length(names, 1);
  seen text[] := '{}';
  t text; k int; i int;
BEGIN
  combos := 0;
  FOR k IN 0 .. (1 << n) - 1 LOOP
    FOR i IN 1 .. n LOOP
      PERFORM set_config(names[i], CASE WHEN ((k >> (i - 1)) & 1) = 1 THEN 'off' ELSE 'on' END, false);
    END LOOP;
    t := plan_text(q);
    IF NOT (t = ANY (seen)) THEN seen := seen || t; END IF;
    combos := combos + 1;
  END LOOP;
  FOR i IN 1 .. n LOOP PERFORM set_config(names[i], 'on', false); END LOOP;
  distinct_plans := cardinality(seen);
  reached := target = ANY (seen);
END $$;
