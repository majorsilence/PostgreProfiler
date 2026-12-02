"""E0 spike: what do the forcing mechanisms cost per statement?

    python bench.py <container> <pg-major> <results.json from run.py>

Plans a four-way join (EXPLAIN, not executed) with pgbench -M simple in
several modes and reports transactions per second.  One client, a few seconds per mode:
read the ratios, not the absolute numbers.
"""
import json
import re
import subprocess
import sys

CONTAINER, PG, RESULTS = sys.argv[1], int(sys.argv[2]), sys.argv[3]
SECONDS = 8
Q = "Q5 4-way join"
base = json.load(open(RESULTS, encoding="utf-8"))["baseline"][Q]
OTHER_ID = 12345


def sh(args, data=None):
    p = subprocess.run(["docker", "exec", "-i", CONTAINER] + args, input=data.encode() if data else None,
                       capture_output=True)
    return p.stdout.decode("utf-8", "replace") + p.stderr.decode("utf-8", "replace")


def psql(sql):
    return sh(["psql", "-X", "-q", "-A", "-t", "-U", "postgres", "-d", "e0"], sql)


def tps(env):
    args = ["env"] + [f"PGOPTIONS={env}"] if env else []
    out = sh(args + ["pgbench", "-n", "-M", "simple", "-c", "1", "-T", str(SECONDS), "-f", "/tmp/q.sql",
                     "-U", "postgres", "e0"])
    m = re.search(r"tps = ([\d.]+)", out)
    return float(m.group(1)) if m else float("nan")


EXPLAIN = "EXPLAIN (COSTS OFF) "  # plan only: the forced plan is a slow one on the changed data
sh(["sh", "-c", "cat > /tmp/q.sql"], EXPLAIN + base["query"] + ";\n")
psql("SET max_parallel_workers_per_gather = 0;")
# make sure the settings the harness used do not leak: planner switches are per session
opts = "-c max_parallel_workers_per_gather=0"
res = {}
psql("TRUNCATE hint_plan.hints;")
res["plain"] = tps(opts)
res["plain again"] = tps(opts)
if PG >= 19:
    psql("SELECT pg_set_stashed_advice('e0', %d, 'SEQ_SCAN(nothing)');" % OTHER_ID)
    res["stash selected, no entry for this query"] = tps(opts + " -c pg_stash_advice.stash_name=e0")
    psql("SELECT pg_set_stashed_advice('e0', %d, $a$%s$a$);" % (base["queryid"], base["advice"]))
    res["stash selected, advice for this query"] = tps(opts + " -c pg_stash_advice.stash_name=e0")
    psql("SELECT pg_set_stashed_advice('e0', %d, NULL);SELECT pg_set_stashed_advice('e0', %d, NULL);" % (base["queryid"], OTHER_ID))
res["hint table on, no row"] = tps(opts + " -c pg_hint_plan.enable_hint_table=on")
hints = base["hints"].replace("\r", "")
psql("INSERT INTO hint_plan.hints (query_id, application_name, hints) VALUES (%d, '', $h$%s$h$);" % (base["queryid"], hints))
res["hint table on, hints for this query"] = tps(opts + " -c pg_hint_plan.enable_hint_table=on")
psql("TRUNCATE hint_plan.hints;")
inline = "/*+\n" + hints + "\n*/\n" + EXPLAIN + base["query"] + ";\n"
sh(["sh", "-c", "cat > /tmp/q.sql"], inline)
res["inline hints in the text"] = tps(opts)
ref = res["plain"]
print(f"PG{PG}")
for k, v in res.items():
    print(f"  {k:45s} {v:9.0f} tps  {100 * v / ref:5.0f} %")
