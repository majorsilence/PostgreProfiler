"""E0 spike: translate an EXPLAIN (FORMAT JSON) plan into pg_hint_plan hints.

The point of the spike is to learn how much of a stored plan can be expressed as hints:
scan methods and indexes, join methods, join order (Leading), and a few Set() switches for
what hints cannot name (Material, Memoize, sorted versus hashed aggregation).

    python translate.py < explain.json
"""
import json
import re
import sys

SCANS = {
    "Seq Scan", "Sample Scan", "Index Scan", "Index Only Scan", "Bitmap Heap Scan",
    "Tid Scan", "Tid Range Scan", "CTE Scan", "Subquery Scan", "Function Scan",
    "Values Scan", "Foreign Scan", "WorkTable Scan",
}
JOINS = {"Nested Loop", "Hash Join", "Merge Join"}
JOIN_HINT = {"Nested Loop": "NestLoop", "Hash Join": "HashJoin", "Merge Join": "MergeJoin"}


def base_alias(node):
    """Partition scans are aliased `parent_1`; hints name the parent."""
    alias = node.get("Alias") or node.get("Relation Name")
    rel = node.get("Relation Name")
    if rel and alias != rel and re.search(r"_\d+$", alias or ""):
        return re.sub(r"_\d+$", "", alias)
    return alias


def bitmap_indexes(node):
    out = []
    for c in node.get("Plans", []) or []:
        if c["Node Type"] == "Bitmap Index Scan":
            out.append(c["Index Name"])
        else:
            out += bitmap_indexes(c)
    return out


class Walker:
    def __init__(self):
        self.scans = []        # hint strings, one per base relation
        self.joins = []        # (hint name, aliases) per join
        self.kinds = set()     # node types seen
        self.seen_alias = set()

    def leaves(self, node):
        """Aliases under a node, in plan order, once each."""
        t = node["Node Type"]
        if t in SCANS:
            return [base_alias(node)]
        out = []
        for c in node.get("Plans", []) or []:
            for a in self.leaves(c):
                if a not in out:
                    out.append(a)
        return out

    def tree(self, node):
        """The join tree as nested lists (outer first) for Leading()."""
        t = node["Node Type"]
        if t in SCANS:
            return base_alias(node)
        kids = [c for c in node.get("Plans", []) or [] if c.get("Parent Relationship") != "InitPlan"
                and c.get("Parent Relationship") != "SubPlan"]
        if t in JOINS and len(kids) == 2:
            outer = next(c for c in kids if c.get("Parent Relationship") == "Outer")
            inner = next(c for c in kids if c.get("Parent Relationship") == "Inner")
            return [self.tree(outer), self.tree(inner)]
        if t in ("Append", "Merge Append"):
            names = []
            for c in kids:
                x = self.tree(c)
                if x not in names:
                    names.append(x)
            return names[0] if len(names) == 1 else names
        if len(kids) == 1:
            return self.tree(kids[0])
        names = [self.tree(c) for c in kids]
        return names[0] if len(names) == 1 else names

    def visit(self, node):
        t = node["Node Type"]
        self.kinds.add(t)
        alias = base_alias(node)
        if t == "Seq Scan" and alias not in self.seen_alias:
            self.scans.append(f"SeqScan({alias})")
        elif t == "Index Scan" and alias not in self.seen_alias:
            self.scans.append(f"IndexScan({alias} {node['Index Name']})")
        elif t == "Index Only Scan" and alias not in self.seen_alias:
            self.scans.append(f"IndexOnlyScan({alias} {node['Index Name']})")
        elif t == "Bitmap Heap Scan" and alias not in self.seen_alias:
            self.scans.append(f"BitmapScan({alias} {' '.join(bitmap_indexes(node))})")
        elif t in ("Tid Scan", "Tid Range Scan") and alias not in self.seen_alias:
            self.scans.append(f"TidScan({alias})")
        if t in SCANS:
            self.seen_alias.add(alias)
        if t in JOINS:
            self.joins.append((JOIN_HINT[t], self.leaves(node)))
        for c in node.get("Plans", []) or []:
            self.visit(c)


def fmt(x):
    return x if isinstance(x, str) else "(" + " ".join(fmt(i) for i in x) + ")"


def translate(explain_json, extras=True, pg=18):
    plan = explain_json[0]["Plan"] if isinstance(explain_json, list) else explain_json["Plan"]
    w = Walker()
    w.visit(plan)
    hints = list(w.scans)
    for name, aliases in w.joins:
        hints.append(f"{name}({' '.join(aliases)})")
    tree = w.tree(plan)
    if isinstance(tree, list):
        hints.append(f"Leading({fmt(tree)})")
    if extras:
        # things hints cannot name are expressed as switches for this statement only
        hints += [f"Set({n} {v})" for n, v in guc_overrides(explain_json, pg)]
    return "\n".join(hints)


def to_advice(explain_json):
    """The same plan as PG 19 plan advice (pg_plan_advice), written from a stored plan
    rather than generated by EXPLAIN (PLAN_ADVICE)."""
    plan = explain_json[0]["Plan"]
    w = Walker()
    tags = []
    scans = {}

    def schema_of(n):
        return (n.get("Schema") or "public") + "."

    def scan_tags(n):
        t, a = n["Node Type"], base_alias(n)
        if a in scans or t not in SCANS:
            return
        if t == "Seq Scan":
            scans[a] = f"SEQ_SCAN({a})"
        elif t == "Index Scan":
            scans[a] = f"INDEX_SCAN({a} {schema_of(n)}{n['Index Name']})"
        elif t == "Index Only Scan":
            scans[a] = f"INDEX_ONLY_SCAN({a} {schema_of(n)}{n['Index Name']})"
        elif t == "Bitmap Heap Scan":
            scans[a] = f"BITMAP_HEAP_SCAN({a})"
        elif t in ("Tid Scan", "Tid Range Scan"):
            scans[a] = f"TID_SCAN({a})"

    def kids(n):
        return [c for c in n.get("Plans", []) or [] if c.get("Parent Relationship") not in ("InitPlan", "SubPlan")]

    def child(n, rel):
        return next(c for c in kids(n) if c.get("Parent Relationship") == rel)

    def under(n, kind):
        """First node of the given type below n, ignoring joins' other side."""
        while n:
            if n["Node Type"] == kind:
                return n
            k = kids(n)
            n = k[0] if len(k) == 1 else None
        return None

    def item(t):
        return t if isinstance(t, str) else "(" + " ".join(seq(t)) + ")"

    def seq(t):
        return [t] if isinstance(t, str) else seq(t[0]) + [item(t[1])]

    def flat(t):
        return [t] if isinstance(t, str) else flat(t[0]) + flat(t[1])

    def walk(n):
        scan_tags(n)
        t = n["Node Type"]
        if t in JOINS and len(kids(n)) == 2:
            outer, inner = child(n, "Outer"), child(n, "Inner")
            tree_inner = w.tree(inner)
            who = tree_inner if isinstance(tree_inner, str) else "(" + " ".join(flat(tree_inner)) + ")"
            probe = inner
            if probe["Node Type"] == "Hash":
                probe = kids(probe)[0]
            if t == "Hash Join":
                method = "HASH_JOIN"
            elif t == "Nested Loop":
                method = {"Materialize": "NESTED_LOOP_MATERIALIZE", "Memoize": "NESTED_LOOP_MEMOIZE"}.get(
                    probe["Node Type"], "NESTED_LOOP_PLAIN")
            else:
                method = "MERGE_JOIN_MATERIALIZE" if under(inner, "Materialize") else "MERGE_JOIN_PLAIN"
            tags.append(f"{method}({who})")
            jt = n.get("Join Type", "")
            if jt == "Semi":
                tags.append(f"SEMIJOIN_NON_UNIQUE({who})")
            elif jt == "Right Semi":
                o = w.tree(outer)
                tags.append(f"SEMIJOIN_NON_UNIQUE({o if isinstance(o, str) else '(' + ' '.join(flat(o)) + ')'})")
            else:
                for side in (outer, inner):
                    top = under(side, "Unique") or (
                        under(side, "Aggregate") if (under(side, "Aggregate") or {}).get("Strategy") == "Hashed"
                        and (under(side, "Aggregate") or {}).get("Partial Mode") is None else None)
                    if top is not None and not isinstance(w.tree(side), list):
                        tags.append(f"SEMIJOIN_UNIQUE({w.tree(side)})")
        for c in n.get("Plans", []) or []:
            walk(c)

    walk(plan)
    tree = w.tree(plan)
    out = []
    if isinstance(tree, list):
        out.append(f"JOIN_ORDER({' '.join(seq(tree))})")
    out += tags
    out += list(scans.values())
    return " ".join(out)


def guc_overrides(explain_json, pg=18):
    """Switches for what neither hints nor plan advice can name: Material, Memoize, how a
    GROUP BY is aggregated, and (PG 19) eager aggregation."""
    w = Walker()
    w.visit(explain_json[0]["Plan"])
    out = []
    if "Materialize" not in w.kinds:
        out.append(("enable_material", "off"))
    if "Memoize" not in w.kinds:
        out.append(("enable_memoize", "off"))
    if "Sorted" in aggregate_kinds(explain_json):
        out.append(("enable_hashagg", "off"))
    if pg >= 19 and not has_partial_aggregate(explain_json):
        out.append(("enable_eager_aggregate", "off"))
    return out


def has_partial_aggregate(explain_json):
    def go(n):
        if n.get("Partial Mode") in ("Partial", "Finalize"):
            return True
        return any(go(c) for c in n.get("Plans", []) or [])

    return go(explain_json[0]["Plan"])


def aggregate_kinds(explain_json):
    """Strategy of each aggregate (Plain, Sorted, Hashed), which hints cannot choose."""
    out = []

    def go(n):
        if n["Node Type"] == "Aggregate":
            out.append(n.get("Strategy", "Plain"))
        for c in n.get("Plans", []) or []:
            go(c)

    go(explain_json[0]["Plan"])
    return out


if __name__ == "__main__":
    print(translate(json.load(sys.stdin)))
