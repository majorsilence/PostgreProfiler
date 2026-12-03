//! Stored plan to planner directions (phase E2).
//!
//! A stored `EXPLAIN (FORMAT JSON)` plan is turned into what a planner can be told
//! to reproduce it:
//!
//! * [`advice`]: PostgreSQL 19 plan advice (`pg_plan_advice`): scan and join methods,
//!   join order and semi-join strategy.
//! * [`hints`]: `pg_hint_plan` hints for PostgreSQL 17 and 18: scan methods and
//!   indexes, join methods and `Leading`.
//! * [`switches`]: planner switches for what neither can name (Material, Memoize,
//!   hashed versus sorted aggregation, PostgreSQL 19 eager aggregation).
//!
//! This is the Rust version of the spike's `translate.py` (see
//! `docs/PLAN-FORCING-SPIKE.md`). Neither back end reports why advice was not
//! followed, so whether a forced plan came out is decided by comparing `plan_id`s
//! afterwards (see `force.rs`), not here.

use serde_json::Value;

const SCANS: &[&str] = &[
    "Seq Scan",
    "Sample Scan",
    "Index Scan",
    "Index Only Scan",
    "Bitmap Heap Scan",
    "Tid Scan",
    "Tid Range Scan",
    "CTE Scan",
    "Subquery Scan",
    "Function Scan",
    "Values Scan",
    "Foreign Scan",
    "WorkTable Scan",
];
const JOINS: &[&str] = &["Nested Loop", "Hash Join", "Merge Join"];

/// A plan in the JSON format of `EXPLAIN`, or what is wrong with the text.
pub fn parse_plan(text: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(text.trim()).map_err(|_| {
        "the plan is not JSON; plans are stored as text unless pg_profiler.plan_format = 'json'".to_string()
    })?;
    let root = match &v {
        Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    match root.get("Plan") {
        Some(p) if p.is_object() => Ok(p.clone()),
        _ => Err("the JSON has no \"Plan\" object".to_string()),
    }
}

fn kind(n: &Value) -> &str {
    n.get("Node Type").and_then(Value::as_str).unwrap_or("")
}

fn text<'a>(n: &'a Value, key: &str) -> Option<&'a str> {
    n.get(key).and_then(Value::as_str)
}

fn is_scan(n: &Value) -> bool {
    SCANS.contains(&kind(n))
}

fn is_join(n: &Value) -> bool {
    JOINS.contains(&kind(n))
}

fn all_children(n: &Value) -> &[Value] {
    n.get("Plans").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Children that are part of the join tree (not init plans or sub plans).
fn kids(n: &Value) -> Vec<&Value> {
    all_children(n)
        .iter()
        .filter(|c| !matches!(text(c, "Parent Relationship"), Some("InitPlan" | "SubPlan")))
        .collect()
}

fn child<'a>(n: &'a Value, rel: &str) -> Option<&'a Value> {
    kids(n).into_iter().find(|c| text(c, "Parent Relationship") == Some(rel))
}

/// The name a hint uses for a scan. Partition scans are aliased `parent_1`; hints name the parent.
fn base_alias(n: &Value) -> String {
    let rel = text(n, "Relation Name");
    let alias = text(n, "Alias").or(rel).unwrap_or("");
    if let Some(rel) = rel {
        if alias != rel {
            if let Some(cut) = alias.rfind('_') {
                let tail = &alias[cut + 1..];
                if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                    return alias[..cut].to_string();
                }
            }
        }
    }
    alias.to_string()
}

fn bitmap_indexes(n: &Value, out: &mut Vec<String>) {
    for c in all_children(n) {
        if kind(c) == "Bitmap Index Scan" {
            if let Some(i) = text(c, "Index Name") {
                out.push(i.to_string());
            }
        } else {
            bitmap_indexes(c, out);
        }
    }
}

/// The join tree: leaves are scan names, nodes list their inputs (outer side first).
#[derive(Clone, PartialEq, Debug)]
enum Tree {
    Leaf(String),
    Node(Vec<Tree>),
}

fn tree(n: &Value) -> Tree {
    if is_scan(n) {
        return Tree::Leaf(base_alias(n));
    }
    let k = kids(n);
    if is_join(n) && k.len() == 2 {
        if let (Some(o), Some(i)) = (child(n, "Outer"), child(n, "Inner")) {
            return Tree::Node(vec![tree(o), tree(i)]);
        }
    }
    let mut names: Vec<Tree> = Vec::new();
    for c in k {
        let t = tree(c);
        if !names.contains(&t) {
            names.push(t);
        }
    }
    if names.len() == 1 {
        names.remove(0)
    } else {
        Tree::Node(names)
    }
}

/// Scan names under a node, in plan order, once each.
fn leaves(n: &Value, out: &mut Vec<String>) {
    if is_scan(n) {
        let a = base_alias(n);
        if !out.contains(&a) {
            out.push(a);
        }
        return;
    }
    for c in all_children(n) {
        leaves(c, out);
    }
}

fn flat(t: &Tree, out: &mut Vec<String>) {
    match t {
        Tree::Leaf(s) => out.push(s.clone()),
        Tree::Node(v) => v.iter().for_each(|x| flat(x, out)),
    }
}

/// Is this a name that can stand bare in advice and hints, or must it be quoted?
fn plain(s: &str) -> bool {
    let mut b = s.bytes();
    matches!(b.next(), Some(c) if c.is_ascii_lowercase() || c == b'_')
        && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'$')
}

pub fn ident(s: &str) -> String {
    if plain(s) {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
}

/// `Leading((a b) c)` style rendering of a tree.
fn nested(t: &Tree) -> String {
    match t {
        Tree::Leaf(s) => ident(s),
        Tree::Node(v) => format!("({})", v.iter().map(nested).collect::<Vec<_>>().join(" ")),
    }
}

/// The target of an advice item: one name, or a parenthesised, flat list of names.
fn who(t: &Tree) -> String {
    match t {
        Tree::Leaf(s) => ident(s),
        Tree::Node(_) => {
            let mut l = Vec::new();
            flat(t, &mut l);
            format!("({})", l.iter().map(|s| ident(s)).collect::<Vec<_>>().join(" "))
        }
    }
}

/// Every node under `n`, depth first, init plans and sub plans included.
fn walk<'a>(n: &'a Value, f: &mut impl FnMut(&'a Value)) {
    f(n);
    for c in all_children(n) {
        walk(c, f);
    }
}

/// Planner switches for what neither hints nor advice can name: Material, Memoize, how a
/// GROUP BY is aggregated, and (PostgreSQL 19) eager aggregation.
pub fn switches(plan: &Value, pg19: bool) -> Vec<(String, String)> {
    let (mut material, mut memoize, mut sorted, mut partial) = (false, false, false, false);
    walk(plan, &mut |n| {
        match kind(n) {
            "Materialize" => material = true,
            "Memoize" => memoize = true,
            "Aggregate" => sorted |= text(n, "Strategy") == Some("Sorted"),
            _ => {}
        }
        partial |= matches!(text(n, "Partial Mode"), Some("Partial" | "Finalize"));
    });
    let mut out = Vec::new();
    let mut off = |name: &str| out.push((name.to_string(), "off".to_string()));
    if !material {
        off("enable_material");
    }
    if !memoize {
        off("enable_memoize");
    }
    if sorted {
        off("enable_hashagg");
    }
    if pg19 && !partial {
        off("enable_eager_aggregate");
    }
    out
}

/// `pg_hint_plan` hints, space separated.
pub fn hints(plan: &Value) -> String {
    let mut scans: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut joins: Vec<String> = Vec::new();
    walk(plan, &mut |n| {
        let t = kind(n);
        let alias = base_alias(n);
        if is_scan(n) && !seen.contains(&alias) {
            let a = ident(&alias);
            match t {
                "Seq Scan" => scans.push(format!("SeqScan({a})")),
                "Index Scan" => {
                    if let Some(i) = text(n, "Index Name") {
                        scans.push(format!("IndexScan({a} {})", ident(i)));
                    }
                }
                "Index Only Scan" => {
                    if let Some(i) = text(n, "Index Name") {
                        scans.push(format!("IndexOnlyScan({a} {})", ident(i)));
                    }
                }
                "Bitmap Heap Scan" => {
                    let mut ix = Vec::new();
                    bitmap_indexes(n, &mut ix);
                    let ix: Vec<String> = ix.iter().map(|i| ident(i)).collect();
                    scans.push(format!("BitmapScan({a} {})", ix.join(" ")).replace(" )", ")"));
                }
                "Tid Scan" | "Tid Range Scan" => scans.push(format!("TidScan({a})")),
                _ => {}
            }
        }
        if is_scan(n) {
            seen.push(alias);
        }
        if is_join(n) {
            let name = match t {
                "Nested Loop" => "NestLoop",
                "Hash Join" => "HashJoin",
                _ => "MergeJoin",
            };
            let mut l = Vec::new();
            leaves(n, &mut l);
            joins.push(format!("{name}({})", l.iter().map(|s| ident(s)).collect::<Vec<_>>().join(" ")));
        }
    });
    let mut out = scans;
    out.extend(joins);
    let t = tree(plan);
    if matches!(&t, Tree::Node(v) if !v.is_empty()) {
        out.push(format!("Leading({})", nested(&t)));
    }
    out.join(" ")
}

/// A statement's JOIN_ORDER list, left-deep joins flattened: `((a b) c)` is `a b c`.
fn join_order(t: &Tree) -> Vec<String> {
    match t {
        Tree::Leaf(s) => vec![ident(s)],
        Tree::Node(v) => {
            let mut out = Vec::new();
            for (i, x) in v.iter().enumerate() {
                if i == 0 {
                    out.extend(join_order(x));
                } else {
                    out.push(match x {
                        Tree::Leaf(s) => ident(s),
                        Tree::Node(_) => format!("({})", join_order(x).join(" ")),
                    });
                }
            }
            out
        }
    }
}

/// First node of the given type below `n`, following single-child chains only.
fn under<'a>(mut n: &'a Value, want: &str) -> Option<&'a Value> {
    loop {
        if kind(n) == want {
            return Some(n);
        }
        let k = kids(n);
        if k.len() != 1 {
            return None;
        }
        n = k[0];
    }
}

/// Plan advice (PostgreSQL 19). `qualify` turns an index name into the schema-qualified
/// name the advice needs.
pub fn advice(plan: &Value, qualify: &dyn Fn(&str) -> String) -> String {
    let mut tags: Vec<String> = Vec::new();
    let mut scans: Vec<(String, String)> = Vec::new();

    walk(plan, &mut |n| {
        let t = kind(n);
        if is_scan(n) {
            let alias = base_alias(n);
            if !scans.iter().any(|(a, _)| *a == alias) {
                let a = ident(&alias);
                let item = match t {
                    "Seq Scan" => Some(format!("SEQ_SCAN({a})")),
                    "Index Scan" => text(n, "Index Name").map(|i| format!("INDEX_SCAN({a} {})", qualify(i))),
                    "Index Only Scan" => {
                        text(n, "Index Name").map(|i| format!("INDEX_ONLY_SCAN({a} {})", qualify(i)))
                    }
                    "Bitmap Heap Scan" => Some(format!("BITMAP_HEAP_SCAN({a})")),
                    "Tid Scan" | "Tid Range Scan" => Some(format!("TID_SCAN({a})")),
                    _ => None,
                };
                if let Some(item) = item {
                    scans.push((alias, item));
                }
            }
        }
        if !is_join(n) || kids(n).len() != 2 {
            return;
        }
        let (Some(outer), Some(inner)) = (child(n, "Outer"), child(n, "Inner")) else { return };
        let target = who(&tree(inner));
        let mut probe = inner;
        if kind(probe) == "Hash" {
            if let Some(first) = kids(probe).first() {
                probe = first;
            }
        }
        let method = match t {
            "Hash Join" => "HASH_JOIN",
            "Nested Loop" => match kind(probe) {
                "Materialize" => "NESTED_LOOP_MATERIALIZE",
                "Memoize" => "NESTED_LOOP_MEMOIZE",
                _ => "NESTED_LOOP_PLAIN",
            },
            _ => {
                if under(inner, "Materialize").is_some() {
                    "MERGE_JOIN_MATERIALIZE"
                } else {
                    "MERGE_JOIN_PLAIN"
                }
            }
        };
        tags.push(format!("{method}({target})"));
        match text(n, "Join Type") {
            Some("Semi") => tags.push(format!("SEMIJOIN_NON_UNIQUE({target})")),
            Some("Right Semi") => tags.push(format!("SEMIJOIN_NON_UNIQUE({})", who(&tree(outer)))),
            _ => {
                // an input that was made unique (Unique, or a hashed Aggregate with no partial mode)
                for side in [outer, inner] {
                    let unique = under(side, "Unique").is_some()
                        || under(side, "Aggregate")
                            .is_some_and(|a| text(a, "Strategy") == Some("Hashed") && text(a, "Partial Mode").is_none());
                    if unique {
                        if let t @ Tree::Leaf(_) = tree(side) {
                            tags.push(format!("SEMIJOIN_UNIQUE({})", who(&t)));
                        }
                    }
                }
            }
        }
    });

    let mut out = Vec::new();
    let t = tree(plan);
    if matches!(&t, Tree::Node(v) if !v.is_empty()) {
        out.push(format!("JOIN_ORDER({})", join_order(&t).join(" ")));
    }
    out.extend(tags);
    out.extend(scans.into_iter().map(|(_, s)| s));
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOIN: &str = r#"[{"Plan": {"Node Type": "Hash Join", "Join Type": "Inner", "Plans": [
        {"Node Type": "Seq Scan", "Parent Relationship": "Outer", "Relation Name": "orders", "Alias": "o"},
        {"Node Type": "Hash", "Parent Relationship": "Inner", "Plans": [
            {"Node Type": "Index Scan", "Parent Relationship": "Outer", "Relation Name": "customers",
             "Alias": "customers", "Index Name": "customers_pkey"}]}]}}]"#;

    #[test]
    fn join_translates_to_hints_and_advice() {
        let plan = parse_plan(JOIN).unwrap();
        assert_eq!(hints(&plan), "SeqScan(o) IndexScan(customers customers_pkey) HashJoin(o customers) Leading((o customers))");
        let adv = advice(&plan, &|i| format!("public.{i}"));
        assert_eq!(
            adv,
            "JOIN_ORDER(o customers) HASH_JOIN(customers) SEQ_SCAN(o) INDEX_SCAN(customers public.customers_pkey)"
        );
    }

    #[test]
    fn switches_name_what_the_plan_lacks() {
        let plan = parse_plan(JOIN).unwrap();
        let names: Vec<String> = switches(&plan, false).into_iter().map(|s| s.0).collect();
        assert_eq!(names, ["enable_material", "enable_memoize"]);
        let names: Vec<String> = switches(&plan, true).into_iter().map(|s| s.0).collect();
        assert_eq!(names, ["enable_material", "enable_memoize", "enable_eager_aggregate"]);
        let agg = parse_plan(
            r#"{"Plan": {"Node Type": "Aggregate", "Strategy": "Sorted", "Plans": [
                {"Node Type": "Materialize", "Plans": [{"Node Type": "Seq Scan", "Relation Name": "t", "Alias": "t"}]}]}}"#,
        )
        .unwrap();
        let names: Vec<String> = switches(&agg, false).into_iter().map(|s| s.0).collect();
        assert_eq!(names, ["enable_memoize", "enable_hashagg"]);
    }

    #[test]
    fn names_are_quoted_and_partitions_use_the_parent() {
        let plan = parse_plan(
            r#"{"Plan": {"Node Type": "Seq Scan", "Relation Name": "sales_2024", "Alias": "Sales_1"}}"#,
        )
        .unwrap();
        assert_eq!(hints(&plan), "SeqScan(\"Sales\")");
        let part = parse_plan(
            r#"{"Plan": {"Node Type": "Seq Scan", "Relation Name": "sales_2024", "Alias": "sales_1"}}"#,
        )
        .unwrap();
        assert_eq!(hints(&part), "SeqScan(sales)");
    }

    #[test]
    fn bad_plans_are_rejected() {
        assert!(parse_plan("Seq Scan on t  (cost=0.00..1.00 rows=1 width=4)").is_err());
        assert!(parse_plan("[{\"Other\": 1}]").is_err());
    }
}
