//! OTLP trace export, the pure part: turning statement records into an
//! `ExportTraceServiceRequest` (protobuf), written by hand for the handful of messages needed
//! (no `prost`, no generated code). The exporter worker (`exporter.rs`) sends the bytes.
//!
//! Field numbers follow `opentelemetry/proto/collector/trace/v1/trace_service.proto` and
//! `trace/v1/trace.proto`, `common/v1/common.proto`, `resource/v1/resource.proto`.

use crate::record::{c_bytes, cmd, TraceRecord};
use std::collections::HashMap;

// ------------------------------------------------------------------ wire format

#[derive(Default)]
pub struct Buf(Vec<u8>);

impl Buf {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    fn tag(&mut self, field: u32, wire: u8) {
        self.varint(((field as u64) << 3) | wire as u64);
    }
    /// A length-delimited field (bytes, string or embedded message).
    fn bytes(&mut self, field: u32, data: &[u8]) {
        self.tag(field, 2);
        self.varint(data.len() as u64);
        self.0.extend_from_slice(data);
    }
    fn message(&mut self, field: u32, m: &Buf) {
        self.bytes(field, &m.0);
    }
    fn string(&mut self, field: u32, s: &str) {
        self.bytes(field, s.as_bytes());
    }
    fn fixed64(&mut self, field: u32, v: u64) {
        self.tag(field, 1);
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn uint(&mut self, field: u32, v: u64) {
        self.tag(field, 0);
        self.varint(v);
    }
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

/// `KeyValue { key, value: AnyValue }`
fn key_value(key: &str, value: &Buf) -> Buf {
    let mut kv = Buf::default();
    kv.string(1, key);
    kv.message(2, value);
    kv
}

fn str_value(s: &str) -> Buf {
    let mut v = Buf::default();
    v.string(1, s);
    v
}

fn int_value(i: i64) -> Buf {
    let mut v = Buf::default();
    v.uint(3, i as u64); // int64 is a plain varint (two's complement for negatives)
    v
}

fn double_value(d: f64) -> Buf {
    let mut v = Buf::default();
    v.fixed64(4, d.to_bits());
    v
}

/// Attributes of a span, collected before they are written.
#[derive(Default)]
struct Attrs(Vec<Buf>);

impl Attrs {
    fn str(&mut self, k: &str, v: &str) {
        self.0.push(key_value(k, &str_value(v)));
    }
    fn int(&mut self, k: &str, v: i64) {
        self.0.push(key_value(k, &int_value(v)));
    }
    fn double(&mut self, k: &str, v: f64) {
        self.0.push(key_value(k, &double_value(v)));
    }
}

// ------------------------------------------------------------------ mapping

/// What the exporter knows besides the records.
pub struct Options<'a> {
    pub service_name: &'a str,
    pub host_name: &'a str,
    pub include_query_text: bool,
}

/// Role and database names by OID, refreshed by the exporter.
#[derive(Default)]
pub struct Names {
    pub roles: HashMap<u32, String>,
    pub databases: HashMap<u32, String>,
}

/// Microseconds since 2000-01-01 (`TimestampTz`) to nanoseconds since the Unix epoch.
pub fn unix_nanos(ts_us: i64) -> u64 {
    const PG_EPOCH_OFFSET_US: i64 = 946_684_800_000_000;
    ((ts_us + PG_EPOCH_OFFSET_US).max(0) as u64).saturating_mul(1000)
}

/// The id of the planning span of a statement: derived from its own id, so that it is stable
/// and cannot clash with another statement's.
pub fn plan_span_id(span_id: &[u8; 8]) -> [u8; 8] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in span_id.iter().chain(b"plan") {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    if h == 0 {
        h = 1;
    }
    h.to_le_bytes()
}

/// The first word of a statement in upper case, for utility statements ("CREATE", "BEGIN").
fn first_word(text: &str) -> String {
    text.trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase()
}

fn operation(r: &TraceRecord, text: &str) -> String {
    match r.cmd_type {
        cmd::SELECT => "SELECT".into(),
        cmd::INSERT => "INSERT".into(),
        cmd::UPDATE => "UPDATE".into(),
        cmd::DELETE => "DELETE".into(),
        cmd::MERGE => "MERGE".into(),
        _ => {
            let w = first_word(text);
            if w.is_empty() {
                "UTILITY".into()
            } else {
                w
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn span(
    trace_id: &[u8; 16],
    span_id: &[u8; 8],
    parent: &[u8; 8],
    name: &str,
    start_ns: u64,
    end_ns: u64,
    attrs: &Attrs,
    error: Option<&str>,
) -> Buf {
    let mut s = Buf::default();
    s.bytes(1, trace_id);
    s.bytes(2, span_id);
    if parent != &[0u8; 8] {
        s.bytes(4, parent);
    }
    s.string(5, name);
    s.uint(6, 2); // SPAN_KIND_SERVER: the database serves the statement
    s.fixed64(7, start_ns);
    s.fixed64(8, end_ns.max(start_ns));
    for a in &attrs.0 {
        s.message(9, a);
    }
    if let Some(msg) = error {
        let mut st = Buf::default();
        st.string(2, msg);
        st.uint(3, 2); // STATUS_CODE_ERROR
        s.message(15, &st);
    }
    s
}

/// The span(s) of one statement: its own, and a child span for planning when it took time.
fn statement_spans(r: &TraceRecord, text: &str, names: &Names, o: &Options) -> Vec<Buf> {
    let database = names.databases.get(&r.dbid).cloned().unwrap_or_else(|| r.dbid.to_string());
    let op = operation(r, text);
    let start_ns = unix_nanos(r.start_ts);
    let end_ns = start_ns + (r.exec_time_us.max(0.0) * 1000.0) as u64;

    let mut a = Attrs::default();
    a.str("db.system.name", "postgresql");
    a.str("db.namespace", &database);
    a.str("db.operation.name", &op);
    if o.include_query_text && !text.is_empty() {
        a.str("db.query.text", text);
    }
    let sqlstate = String::from_utf8_lossy(&r.sqlstate).into_owned();
    if r.is_error {
        a.str("db.response.status_code", &sqlstate);
        a.str("error.type", &sqlstate);
    }
    a.int("pg_profiler.queryid", r.queryid);
    if r.plan_id != 0 {
        a.int("pg_profiler.plan_id", r.plan_id);
    }
    a.int("db.response.returned_rows", r.rows as i64);
    a.double("pg_profiler.plan_time_ms", r.plan_time_us / 1000.0);
    a.double("pg_profiler.cpu_user_ms", r.cpu_user_us as f64 / 1000.0);
    a.double("pg_profiler.cpu_sys_ms", r.cpu_sys_us as f64 / 1000.0);
    a.int("pg_profiler.shared_blks_hit", r.shared_blks_hit);
    a.int("pg_profiler.shared_blks_read", r.shared_blks_read);
    a.int("pg_profiler.shared_blks_dirtied", r.shared_blks_dirtied);
    a.int("pg_profiler.shared_blks_written", r.shared_blks_written);
    a.int("pg_profiler.temp_blks_read", r.temp_blks_read);
    a.int("pg_profiler.temp_blks_written", r.temp_blks_written);
    a.int("pg_profiler.wal_records", r.wal_records);
    a.int("pg_profiler.wal_bytes", r.wal_bytes as i64);
    a.int("pg_profiler.nesting", r.nesting as i64);
    a.int("pg_profiler.pid", r.pid as i64);
    let user = names.roles.get(&r.userid).cloned().unwrap_or_else(|| r.userid.to_string());
    a.str("pg_profiler.user", &user);
    let app = String::from_utf8_lossy(c_bytes(&r.application_name)).into_owned();
    if !app.is_empty() {
        a.str("pg_profiler.application_name", &app);
    }
    let client = String::from_utf8_lossy(c_bytes(&r.client_addr)).into_owned();
    if !client.is_empty() && client != "[local]" {
        a.str("client.address", &client);
    }

    let name = format!("{op} {database}");
    let error = r.is_error.then_some(sqlstate.as_str());
    let mut out = vec![span(&r.trace_id, &r.span_id, &r.parent_span_id, &name, start_ns, end_ns, &a, error)];

    // planning ran just before the statement started
    if r.plan_time_us >= 1.0 {
        let plan_ns = (r.plan_time_us * 1000.0) as u64;
        let mut pa = Attrs::default();
        pa.str("db.system.name", "postgresql");
        pa.str("db.namespace", &database);
        pa.str("db.operation.name", "PLAN");
        pa.int("pg_profiler.queryid", r.queryid);
        out.push(span(
            &r.trace_id,
            &plan_span_id(&r.span_id),
            &r.span_id,
            &format!("PLAN {database}"),
            start_ns.saturating_sub(plan_ns),
            start_ns,
            &pa,
            None,
        ));
    }
    out
}

/// An `ExportTraceServiceRequest` with the spans of `records` (each with its text). Records
/// without a trace id (recorded before spans existed) are left out. Returns the request and the
/// number of records that went in.
pub fn export_request(records: &[(TraceRecord, Vec<u8>)], names: &Names, o: &Options) -> (Vec<u8>, usize) {
    let mut scope_spans = Buf::default();
    let mut scope = Buf::default();
    scope.string(1, "pg_profiler");
    scope.string(2, env!("CARGO_PKG_VERSION"));
    scope_spans.message(1, &scope);
    let mut n = 0;
    for (r, payload) in records {
        if r.trace_id == [0u8; 16] {
            continue;
        }
        let text_len = (r.query_len as usize).min(payload.len());
        let text = String::from_utf8_lossy(&payload[..text_len]);
        for s in statement_spans(r, &text, names, o) {
            scope_spans.message(2, &s);
        }
        n += 1;
    }

    let mut resource = Buf::default();
    resource.message(1, &key_value("service.name", &str_value(o.service_name)));
    resource.message(1, &key_value("host.name", &str_value(o.host_name)));
    resource.message(1, &key_value("telemetry.sdk.name", &str_value("pg_profiler")));

    let mut resource_spans = Buf::default();
    resource_spans.message(1, &resource);
    resource_spans.message(2, &scope_spans);
    let mut req = Buf::default();
    req.message(1, &resource_spans);
    (req.into_vec(), n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal protobuf reader, enough to check what we wrote.
    #[derive(Debug, Clone, PartialEq)]
    enum Field {
        Varint(u64),
        Fixed64(u64),
        Bytes(Vec<u8>),
    }

    fn read_varint(b: &[u8], i: &mut usize) -> u64 {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let byte = b[*i];
            *i += 1;
            v |= ((byte & 0x7f) as u64) << shift;
            if byte & 0x80 == 0 {
                return v;
            }
            shift += 7;
        }
    }

    fn parse(b: &[u8]) -> Vec<(u32, Field)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let t = read_varint(b, &mut i);
            let (field, wire) = ((t >> 3) as u32, (t & 7) as u8);
            out.push((
                field,
                match wire {
                    0 => Field::Varint(read_varint(b, &mut i)),
                    1 => {
                        let v = u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
                        i += 8;
                        Field::Fixed64(v)
                    }
                    2 => {
                        let n = read_varint(b, &mut i) as usize;
                        let v = b[i..i + n].to_vec();
                        i += n;
                        Field::Bytes(v)
                    }
                    w => panic!("wire type {w}"),
                },
            ));
        }
        out
    }

    fn sub(fields: &[(u32, Field)], n: u32) -> Vec<Vec<u8>> {
        fields.iter().filter(|(f, _)| *f == n).filter_map(|(_, v)| if let Field::Bytes(b) = v { Some(b.clone()) } else { None }).collect()
    }

    fn string_attr(span: &[(u32, Field)], key: &str) -> Option<String> {
        for kv in sub(span, 9) {
            let kv = parse(&kv);
            if sub(&kv, 1).first().map(|k| k.as_slice()) == Some(key.as_bytes()) {
                let v = parse(&sub(&kv, 2)[0]);
                return sub(&v, 1).first().map(|s| String::from_utf8(s.clone()).unwrap());
            }
        }
        None
    }

    fn int_attr(span: &[(u32, Field)], key: &str) -> Option<i64> {
        for kv in sub(span, 9) {
            let kv = parse(&kv);
            if sub(&kv, 1).first().map(|k| k.as_slice()) == Some(key.as_bytes()) {
                let v = parse(&sub(&kv, 2)[0]);
                if let Some((_, Field::Varint(i))) = v.iter().find(|(f, _)| *f == 3) {
                    return Some(*i as i64);
                }
            }
        }
        None
    }

    fn rec(span: u8, parent: u8) -> TraceRecord {
        TraceRecord {
            trace_id: [7; 16],
            span_id: [span; 8],
            parent_span_id: if parent == 0 { [0; 8] } else { [parent; 8] },
            start_ts: 1_000_000, // 2000-01-01 00:00:01
            exec_time_us: 2500.0,
            cmd_type: cmd::SELECT,
            dbid: 5,
            userid: 10,
            queryid: -42,
            rows: 3,
            nesting: 0,
            ..TraceRecord::default()
        }
    }

    /// A record with its text, as the ring hands them out.
    fn row(mut r: TraceRecord, text: &str) -> (TraceRecord, Vec<u8>) {
        r.query_len = text.len() as u32;
        (r, text.as_bytes().to_vec())
    }

    fn opts() -> Options<'static> {
        Options { service_name: "pg-test", host_name: "host1", include_query_text: true }
    }

    fn names() -> Names {
        Names { roles: HashMap::from([(10, "alice".to_string())]), databases: HashMap::from([(5, "shop".to_string())]) }
    }

    #[test]
    fn varints_and_tags() {
        let mut b = Buf::default();
        b.varint(300);
        assert_eq!(b.0, vec![0xac, 0x02]);
        let mut b = Buf::default();
        b.tag(2, 2);
        assert_eq!(b.0, vec![0x12]);
        let mut b = Buf::default();
        b.uint(3, (-1i64) as u64);
        assert_eq!(b.0.len(), 1 + 10, "negative int64 takes ten bytes");
    }

    #[test]
    fn timestamps_are_unix_nanos() {
        assert_eq!(unix_nanos(0), 946_684_800_000_000_000);
        assert_eq!(unix_nanos(1_500_000), 946_684_801_500_000_000);
    }

    #[test]
    fn one_statement_becomes_a_span() {
        let (bytes, n) = export_request(&[row(rec(1, 0), "SELECT 1")], &names(), &opts());
        assert_eq!(n, 1);
        let req = parse(&bytes);
        let rs = parse(&sub(&req, 1)[0]);
        let res = parse(&sub(&rs, 1)[0]);
        let service = sub(&res, 1).into_iter().map(|kv| parse(&kv)).find(|kv| sub(kv, 1)[0] == b"service.name").unwrap();
        assert_eq!(sub(&parse(&sub(&service, 2)[0]), 1)[0], b"pg-test");
        let ss = parse(&sub(&rs, 2)[0]);
        let scope = parse(&sub(&ss, 1)[0]);
        assert_eq!(sub(&scope, 1)[0], b"pg_profiler");
        let spans = sub(&ss, 2);
        assert_eq!(spans.len(), 1);
        let s = parse(&spans[0]);
        assert_eq!(sub(&s, 1)[0], vec![7; 16]);
        assert_eq!(sub(&s, 2)[0], vec![1; 8]);
        assert!(sub(&s, 4).is_empty(), "a top-level statement has no parent");
        assert_eq!(sub(&s, 5)[0], b"SELECT shop");
        assert_eq!(s.iter().find(|(f, _)| *f == 7).unwrap().1, Field::Fixed64(946_684_801_000_000_000));
        assert_eq!(s.iter().find(|(f, _)| *f == 8).unwrap().1, Field::Fixed64(946_684_801_002_500_000));
        assert!(sub(&s, 15).is_empty(), "no status for a success");
        assert_eq!(string_attr(&s, "db.system.name").as_deref(), Some("postgresql"));
        assert_eq!(string_attr(&s, "db.namespace").as_deref(), Some("shop"));
        assert_eq!(string_attr(&s, "db.query.text").as_deref(), Some("SELECT 1"));
        assert_eq!(string_attr(&s, "pg_profiler.user").as_deref(), Some("alice"));
        assert_eq!(int_attr(&s, "pg_profiler.queryid"), Some(-42));
        assert_eq!(int_attr(&s, "db.response.returned_rows"), Some(3));
    }

    #[test]
    fn parent_links_errors_and_planning() {
        let mut inner = rec(2, 1);
        inner.is_error = true;
        inner.sqlstate = *b"22012";
        inner.plan_time_us = 400.0;
        inner.nesting = 1;
        let (bytes, n) = export_request(&[row(inner, "SELECT 1/0")], &names(), &opts());
        assert_eq!(n, 1);
        let ss = parse(&sub(&parse(&sub(&parse(&bytes), 1)[0]), 2)[0]);
        let spans: Vec<_> = sub(&ss, 2).iter().map(|s| parse(s)).collect();
        assert_eq!(spans.len(), 2, "the statement and its planning");
        let (stmt, plan) = (&spans[0], &spans[1]);
        assert_eq!(sub(stmt, 4)[0], vec![1; 8], "the parent span");
        let status = parse(&sub(stmt, 15)[0]);
        assert_eq!(status.iter().find(|(f, _)| *f == 3).unwrap().1, Field::Varint(2));
        assert_eq!(string_attr(stmt, "db.response.status_code").as_deref(), Some("22012"));
        assert_eq!(sub(plan, 4)[0], vec![2; 8], "planning is a child of the statement");
        assert_eq!(sub(plan, 2)[0], plan_span_id(&[2; 8]).to_vec());
        assert_ne!(sub(plan, 2)[0], vec![2; 8]);
        // planning ends where the statement starts
        assert_eq!(plan.iter().find(|(f, _)| *f == 8).unwrap().1, stmt.iter().find(|(f, _)| *f == 7).unwrap().1);
    }

    #[test]
    fn text_is_optional_and_old_records_are_skipped() {
        let o = Options { include_query_text: false, ..opts() };
        let mut old = rec(3, 0);
        old.trace_id = [0; 16];
        let (bytes, n) = export_request(&[row(rec(1, 0), "SELECT 1"), row(old, "SELECT 2")], &names(), &o);
        assert_eq!(n, 1);
        let ss = parse(&sub(&parse(&sub(&parse(&bytes), 1)[0]), 2)[0]);
        let s = parse(&sub(&ss, 2)[0]);
        assert_eq!(string_attr(&s, "db.query.text"), None);
    }

    #[test]
    fn utility_statements_are_named_by_their_first_word() {
        let mut r = rec(1, 0);
        r.cmd_type = cmd::UTILITY;
        let (bytes, _) = export_request(&[row(r, "  create table t (a int)")], &Names::default(), &opts());
        let ss = parse(&sub(&parse(&sub(&parse(&bytes), 1)[0]), 2)[0]);
        let s = parse(&sub(&ss, 2)[0]);
        assert_eq!(string_attr(&s, "db.operation.name").as_deref(), Some("CREATE"));
        assert_eq!(string_attr(&s, "db.namespace").as_deref(), Some("5"), "an unknown database shows its OID");
    }
}
