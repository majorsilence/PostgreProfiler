-- E0 statistics change: the data grows and skews, then statistics are refreshed.
INSERT INTO orders SELECT 40000 + g, 1 + (g % 5), now() - (g % 30) * interval '1 day', 'open', 95 + (g % 5)
  FROM generate_series(1, 60000) g;
INSERT INTO order_items SELECT 120000 + g, 40000 + g, 1 + (g % 3), 1 + g % 6
  FROM generate_series(1, 120000) g;
UPDATE customers SET region = 'north' WHERE id % 5 <> 0;
UPDATE customers SET tier = 3 WHERE id % 2 = 0;
UPDATE products SET category = 'cat3' WHERE id % 4 = 0;
ANALYZE;
