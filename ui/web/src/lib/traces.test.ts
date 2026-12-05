import { describe, expect, it } from 'vitest'
import { emptyFilters, type Names, type TraceRow } from './trace'
import { describeFilter, fileName, filterQuery, parseLines, serverFilter, sourceText, toLines } from './traces'

const names: Names = { roles: new Map([['10', 'alice']]), databases: new Map([['5', 'shop']]) }

function row(seq: number, over: Partial<TraceRow> = {}): TraceRow {
  return {
    seq, start_time: '2026-01-01T00:00:00Z', xact_start: null, userid: '10', dbid: '5', pid: 100,
    application_name: 'web', client_addr: null, xid: null, queryid: '-8886085649470066503', plan_id: '2',
    cmd_type: 'select', nesting: 0, exec_time_ms: 5, plan_time_ms: 0, cpu_user_ms: 0, cpu_sys_ms: 0, rows: 1,
    shared_blks_hit: 0, shared_blks_read: 0, shared_blks_dirtied: 0, shared_blks_written: 0,
    temp_blks_read: 0, temp_blks_written: 0, blk_read_time_ms: 0, blk_write_time_ms: 0,
    wal_records: 0, wal_fpi: 0, wal_bytes: 0, sqlstate: null, query: 'SELECT $1', params: "$1 = '7'",
    ...over,
  }
}

describe('saved traces', () => {
  it('turns the live filters into the server form', () => {
    expect(serverFilter(emptyFilters())).toEqual({})
    const f = { ...emptyFilters(), text: ' orders ', app: 'web', minMs: 5, errorsOnly: true, cmd: 'select' }
    expect(serverFilter(f)).toEqual({ text: 'orders', application: 'web', min_ms: 5, errors_only: true, cmd: 'select' })
    expect(filterQuery({ text: 'a b', min_ms: 5, errors_only: false })).toBe('text=a+b&min_ms=5')
  })
  it('describes filters and sources', () => {
    expect(describeFilter({})).toBe('everything')
    expect(describeFilter({ application: 'web', min_ms: 5, top_level_only: true })).toBe(
      'application “web”, ≥ 5 ms, top level only',
    )
    expect(sourceText({ source: 'recording', state: 'recording', server: null })).toBe('recording')
    expect(sourceText({ source: 'client', state: 'done', server: 'standby1' })).toBe('from standby1')
    expect(sourceText({ source: 'buffer', state: 'done', server: null })).toBe('saved from the buffer')
  })
  it('writes and reads trace files', () => {
    const text = toLines(
      {
        trace: { name: 'night', max_query_len: 2048 },
        statements: [row(2), row(1, { userid: '99' })],
        events: [{ seq: 1, ts: null, kind: 'login', pid: 100, userid: '10', dbid: '5', application_name: null, client_addr: null, sqlstate: null, duration_ms: 0, detail: null }],
      },
      names,
    )
    const lines = text.trim().split('\n').map((l) => JSON.parse(l))
    expect(lines[0]).toMatchObject({ type: 'trace', format: 1, name: 'night' })
    expect(lines[1]).toMatchObject({ type: 'statement', seq: 1, username: '99', datname: 'shop' })
    expect(lines[2]).toMatchObject({ type: 'statement', seq: 2, username: 'alice', queryid: '-8886085649470066503' })
    const back = parseLines(text)
    expect(back.trace.name).toBe('night')
    expect(back.statements.map((r) => r.seq)).toEqual([1, 2])
    expect(back.events).toHaveLength(1)
  })
  it('refuses files that are not traces', () => {
    expect(() => parseLines('')).toThrow('empty')
    expect(() => parseLines('{"type":"statement","seq":1}')).toThrow('not a pg_profiler trace file')
    expect(() => parseLines('{"type":"trace"}\nnope')).toThrow('line 2')
    expect(() => parseLines('{"type":"trace"}\n{"type":"trace"}')).toThrow('more than one')
  })
  it('makes plain file names', () => {
    expect(fileName('night run: "orders"')).toBe('pg_profiler_trace_night_run_orders_.ndjson')
  })
})
