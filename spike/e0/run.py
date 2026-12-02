"""E0 spike: can a stored plan be forced?  Runs the corpus against one running container.

    python run.py <container> <pg-major> [out.json]

For each corpus query: capture its plan at baseline, change the statistics (and, in a second
scenario, the cost settings), and try to bring the baseline plan back with
  guc    enable_* switches alone (all 2048 combinations, planning only)
  inline pg_hint_plan hints translated from the stored JSON plan, as a /*+ */ comment
  table  the same hints from the hint_plan.hints table (no change to the query text)
  native PG 19 pg_plan_advice, advice stored in pg_stash_advice under the query id
A plan counts as reproduced when pg_profiler's plan_id after execution equals the baseline's.
"""
import json
import pathlib
import re
import subprocess
import sys
import time

import translate

HERE = pathlib.Path(__file__).parent
CONTAINER, PG = sys.argv[1], int(sys.argv[2])
OUT = sys.argv[3] if len(sys.argv) > 3 else None

QUERIES = [
    ("Q1 point lookup", "SELECT * FROM orders WHERE customer_id = 42"),
    ("Q2 range count", "SELECT count(*) FROM orders WHERE created > now() - interval '30 days'"),
    ("Q3 join + aggregate", "SELECT c.region, count(*), sum(o.total) FROM customers c JOIN orders o ON o.customer_id = c.id WHERE c.region = 'north' GROUP BY c.region"),
    ("Q4 3-way join", "SELECT p.category, sum(i.qty) FROM order_items i JOIN orders o ON o.id = i.order_id JOIN products p ON p.id = i.product_id WHERE o.status = 'open' GROUP BY p.category"),
    ("Q5 4-way join", "SELECT c.name, p.name, i.qty FROM customers c JOIN orders o ON o.customer_id = c.id JOIN order_items i ON i.order_id = o.id JOIN products p ON p.id = i.product_id WHERE c.id = 7 AND p.category = 'cat3'"),
    ("Q6 left join", "SELECT c.id, count(o.id) FROM customers c LEFT JOIN orders o ON o.customer_id = c.id AND o.status = 'open' WHERE c.tier = 3 GROUP BY c.id"),
    ("Q7 exists", "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.total > 90)"),
    ("Q8 in subquery", "SELECT * FROM products WHERE id IN (SELECT product_id FROM order_items WHERE qty > 4)"),
    ("Q9 top-n", "SELECT * FROM orders ORDER BY created DESC LIMIT 20"),
    ("Q10 cte", "WITH recent AS MATERIALIZED (SELECT * FROM orders WHERE created > now() - interval '7 days') SELECT c.region, count(*) FROM recent r JOIN customers c ON c.id = r.customer_id GROUP BY c.region"),
    ("Q11 partitions", "SELECT kind, count(*) FROM events WHERE at >= '2026-02-01' AND at < '2026-03-01' GROUP BY kind"),
    ("Q12 self join", "SELECT count(*) FROM orders a JOIN orders b ON a.customer_id = b.customer_id AND a.id < b.id WHERE a.customer_id < 20"),
]

SCENARIOS = [
    ("S1 data and statistics changed", ""),
    ("S2 S1 plus cost settings", "SET random_page_cost = 40;\nSET effective_cache_size = '1MB';\nSET work_mem = '64kB';\n"),
]

PRE = "SET max_parallel_workers_per_gather = 0;\nSET statement_timeout = '60s';\nSET client_min_messages = notice;\n"


def psql(script, db="e0", timeout=1800):
    # bytes in and out: text mode would turn \n into \r\n on Windows and change dollar-quoted strings
    p = subprocess.run(
        ["docker", "exec", "-i", CONTAINER, "psql", "-X", "-q", "-A", "-t", "-U", "postgres", "-d", db],
        input=script.encode("utf-8"), capture_output=True, timeout=timeout)
    return p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")


def sections(out):
    res, name = {}, None
    for line in out.splitlines():
        if line.startswith("@@"):
            name = line[2:].strip()
            res[name] = []
        elif name is not None:
            res[name].append(line)
    return {k: "\n".join(v).strip("\n") for k, v in res.items()}


def clean_plan(text):
    lines = [l.rstrip() for l in text.splitlines() if not re.match(r"^\s*Disabled: true\s*$", l)]
    return "\n".join(lines)


def split_advice(text):
    """PG 19: EXPLAIN (PLAN_ADVICE) output into plan and generated advice."""
    if "Generated Plan Advice:" not in text:
        return text, None
    head, _, tail = text.partition("Generated Plan Advice:")
    return head.rstrip(), " ".join(l.strip() for l in tail.splitlines() if l.strip())


def hint_table_key(q):
    """pg_hint_plan's normalised statement text: constants become ?."""
    s = re.sub(r"'(?:[^']|'')*'", "?", q)
    s = re.sub(r"(?<![\w.$])-?\d+(?:\.\d+)?(?![\w])", "?", s)
    return re.sub(r"\s+", " ", s).strip()


def run_query_block(q, hint="", qid=None):
    # pg_hint_plan's own table lookups are recorded as statements too, so pick our row by query id
    where = f"WHERE queryid = {qid} " if qid is not None else ""
    return (f"\\o /dev/null\n{hint}{q};\n\\o\n"
            f"\\echo @@exec\nSELECT queryid || ' ' || plan_id FROM pg_profiler() {where}ORDER BY seq DESC LIMIT 1;\n")


def explain_block(q, hint="", advice=False):
    opt = "COSTS OFF, PLAN_ADVICE" if advice else "COSTS OFF"
    return f"\\echo @@explain\n{hint}EXPLAIN ({opt}) {q};\n"


def parse_exec(sec):
    m = re.match(r"(-?\d+) (-?\d+)", sec.get("exec", ""))
    return (int(m.group(1)), int(m.group(2))) if m else (None, None)


def wait_ready():
    for _ in range(120):
        r = subprocess.run(["docker", "exec", CONTAINER, "pg_isready", "-U", "postgres"], capture_output=True)
        if r.returncode == 0:
            time.sleep(2)
            return
        time.sleep(1)
    raise SystemExit("server did not start")


def main():
    wait_ready()
    psql("DROP DATABASE IF EXISTS e0;\nCREATE DATABASE e0;\n", db="postgres")
    out, err = psql((HERE / "setup.sql").read_text(encoding="utf-8"))
    if "ERROR" in err:
        print("setup errors:", err[:600])
    native = PG >= 19
    if native:
        out, err = psql("CREATE EXTENSION IF NOT EXISTS pg_stash_advice;\nSELECT pg_create_advice_stash('e0');\n")
        if "ERROR" in err:
            print("stash setup:", err[:400])
    psql("CREATE EXTENSION IF NOT EXISTS pg_hint_plan;\n")
    out, _ = psql("SELECT column_name FROM information_schema.columns "
                  "WHERE table_schema = 'hint_plan' AND table_name = 'hints';\n")
    hint_cols = out.split()
    out, _ = psql("SELECT extversion FROM pg_extension WHERE extname = 'pg_hint_plan';\n")
    print("pg_hint_plan", out.strip(), "hint table columns:", hint_cols, flush=True)

    # baseline plans
    base = {}
    for name, q in QUERIES:
        script = PRE + run_query_block(q) + "\\echo @@json\nEXPLAIN (COSTS OFF, FORMAT JSON) " + q + ";\n"
        script += "\\echo @@explain\nEXPLAIN (COSTS OFF" + (", PLAN_ADVICE" if native else "") + ") " + q + ";\n"
        script += "\\echo @@verbose\nEXPLAIN (VERBOSE, COSTS OFF) " + q + ";\n"
        out, err = psql(script)
        sec = sections(out)
        qid, pid = parse_exec(sec)
        plan, advice = split_advice(sec["explain"])
        core = re.search(r"Query Identifier: (-?\d+)", sec.get("verbose", ""))
        js = json.loads(sec["json"])
        base[name] = dict(query=q, queryid=qid, plan_id=pid, plan=clean_plan(plan), advice=advice,
                          hints=translate.translate(js, pg=PG), json=js,
                          core_queryid_matches=bool(core and qid is not None and int(core.group(1)) == qid))
        print(f"baseline {name}: plan_id={pid} hints={base[name]['hints'].count(chr(10)) + 1} lines", flush=True)

    results = []
    for si, (sname, settings) in enumerate(SCENARIOS):
        if si == 0:
            out, err = psql((HERE / "skew.sql").read_text(encoding="utf-8"))
            if "ERROR" in err:
                print("skew errors:", err[:400])
        for name, q in QUERIES:
            b = base[name]
            row = dict(scenario=sname, query=name, baseline_plan_id=b["plan_id"])
            pre = PRE + settings

            # unforced
            out, err = psql(pre + run_query_block(q, qid=b["queryid"]) + explain_block(q))
            sec = sections(out)
            _, pid = parse_exec(sec)
            row["unforced_plan_id"] = pid
            row["changed"] = pid != b["plan_id"]
            row["unforced_plan"] = clean_plan(sec.get("explain", ""))
            if not row["changed"]:
                row["note"] = "planner still chooses the baseline plan, nothing to force"
                results.append(row)
                print(f"{sname} | {name}: unchanged", flush=True)
                continue

            # guc switches
            tgt = b["plan"]
            out, err = psql(pre + "\\echo @@reach\nSELECT combos || ' ' || distinct_plans || ' ' || reached "
                            f"FROM guc_reach($q${q}$q$, $t${tgt}\n$t$);\n")
            m = re.match(r"(\d+) (\d+) (t|f)", sections(out).get("reach", ""))
            row["guc"] = dict(combos=int(m.group(1)), distinct=int(m.group(2)), reached=m.group(3) == "t") if m else dict(error=err[:200])

            # inline hints
            hint_text = b["hints"]
            hint = "/*+\n" + hint_text + "\n*/\n"
            out, err = psql(pre + "SET pg_hint_plan.debug_print = on;\nSET pg_hint_plan.message_level = notice;\n"
                            + run_query_block(q, hint, b["queryid"]) + explain_block(q, hint))
            sec = sections(out)
            _, pid = parse_exec(sec)
            row["inline"] = dict(ok=pid == b["plan_id"], plan_id=pid,
                                 same_text=clean_plan(sec.get("explain", "")) == tgt,
                                 log=err.strip()[:700], text=clean_plan(sec.get("explain", "")))

            # hint table
            if "query_id" in hint_cols:
                ins = (f"INSERT INTO hint_plan.hints (query_id, application_name, hints) VALUES "
                       f"({b['queryid']}, '', $h${hint_text}$h$);\n")
            else:
                ins = ("INSERT INTO hint_plan.hints (norm_query_string, application_name, hints) VALUES "
                       f"($k${hint_table_key(q)}$k$, '', $h${hint_text}$h$);\n")
            out, err = psql("TRUNCATE hint_plan.hints;\n" + ins)
            if "ERROR" in err:
                print("hint table insert:", err[:300])
            out, err = psql(pre + "SET pg_hint_plan.enable_hint_table = on;\nSET pg_hint_plan.debug_print = on;\nSET pg_hint_plan.message_level = notice;\n"
                            + run_query_block(q, qid=b["queryid"]) + explain_block(q))
            sec = sections(out)
            _, pid = parse_exec(sec)
            row["table"] = dict(ok=pid == b["plan_id"], plan_id=pid, log=err.strip()[:500])
            psql("TRUNCATE hint_plan.hints;\n")

            # native advice
            if native and b["advice"]:
                setup = (f"SELECT pg_set_stashed_advice('e0', {b['queryid']}, $a${b['advice']}$a$);\n"
                         "SET pg_stash_advice.stash_name = 'e0';\n")
                out, err = psql(pre + setup + run_query_block(q, qid=b["queryid"]) + explain_block(q))
                sec = sections(out)
                _, pid = parse_exec(sec)
                row["native"] = dict(ok=pid == b["plan_id"], plan_id=pid, advice=b["advice"],
                                     same_text=clean_plan(sec.get("explain", "")) == tgt,
                                     feedback=sec.get("explain", "")[-700:], log=err.strip()[:300])
                # advice cannot name aggregation or Material/Memoize: add the statement's switches
                gucs = "".join(f"SET {n} = {v};\n" for n, v in translate.guc_overrides(b["json"], PG))
                out, err = psql(pre + gucs + setup + run_query_block(q, qid=b["queryid"]) + explain_block(q))
                _, pid2 = parse_exec(sections(out))
                row["native"]["ok_with_gucs"] = pid2 == b["plan_id"]
                row["native"]["gucs"] = gucs.replace("\n", " ")
                psql(f"SELECT pg_set_stashed_advice('e0', {b['queryid']}, NULL);\n")

                # the same, but with advice written from the stored plan, not generated by EXPLAIN
                adv2 = translate.to_advice(b["json"])
                setup2 = (f"SELECT pg_set_stashed_advice('e0', {b['queryid']}, $a${adv2}$a$);\n"
                          "SET pg_stash_advice.stash_name = 'e0';\n")
                out, err = psql(pre + gucs + setup2 + run_query_block(q, qid=b["queryid"]) + explain_block(q))
                sec = sections(out)
                _, pid3 = parse_exec(sec)
                row["from_plan"] = dict(ok=pid3 == b["plan_id"], advice=adv2, generated=b["advice"],
                                        feedback=sec.get("explain", "")[-600:])
                psql(f"SELECT pg_set_stashed_advice('e0', {b['queryid']}, NULL);\n")
            results.append(row)
            flags = " ".join(f"{k}={'Y' if row[k].get('ok', row[k].get('reached')) else 'n'}"
                             for k in ("guc", "inline", "table", "native", "from_plan") if k in row)
            print(f"{sname} | {name}: changed; {flags}", flush=True)

    summary = dict(pg=PG, baseline={k: {kk: vv for kk, vv in v.items() if kk != "json"} for k, v in base.items()},
                   results=results)
    if OUT:
        pathlib.Path(OUT).write_text(json.dumps(summary, indent=2), encoding="utf-8")
    # table
    print("\nscenario | query | guc | inline | table | native")
    for r in results:
        if not r["changed"]:
            continue
        cell = lambda k: (("yes" if r[k].get("ok", r[k].get("reached")) else ("with GUCs" if r[k].get("ok_with_gucs") else "NO")) if k in r else "-")
        print(f"{r['scenario'][:2]} | {r['query']} | {cell('guc')} | {cell('inline')} | {cell('table')} | {cell('native')} | {cell('from_plan')}")


main()
