// Saved traces: the API, the filters as the server takes them, and trace files (JSON lines).
import { api, ApiError } from '../api'
import type { EventRow } from './feed'
import { databaseName, userName, type Filters, type Group, type GroupKey, type Names, type TraceRow } from './trace'

export interface SavedTrace {
  id: number
  name: string
  /** buffer: saved at once; recording: collected by the server; client: imported or recorded by the UI. */
  source: 'buffer' | 'recording' | 'client' | string
  state: 'recording' | 'done' | string
  created: string | null
  created_by: string | null
  stopped: string | null
  stop_at: string | null
  max_statements: number | null
  filter: ServerFilter
  server: string | null
  max_query_len: number | null
  max_param_len: number | null
  statements: number
  events: number
  lost: number
  note: string | null
}

export interface TraceStatus {
  available: boolean
  database: string
  archive_database: string
  in_recovery: boolean
  archiver_running: boolean
  max_query_len: number
  max_param_len: number
  capture_params: boolean
  /** The UI has a connection to the primary's archive database (for standbys). */
  archive_configured?: boolean
}

/** The filters as the extension takes them (`pg_profiler_trace_filter`). */
export type ServerFilter = Partial<{
  text: string
  application: string
  user: string
  database: string
  cmd: string
  min_ms: number
  errors_only: boolean
  top_level_only: boolean
}>

/** The live trace's filters in the server's form, with only what is set. */
export function serverFilter(f: Filters): ServerFilter {
  const o: ServerFilter = {}
  if (f.text.trim()) o.text = f.text.trim()
  if (f.app.trim()) o.application = f.app.trim()
  if (f.user.trim()) o.user = f.user.trim()
  if (f.database.trim()) o.database = f.database.trim()
  if (f.cmd) o.cmd = f.cmd
  if (f.minMs > 0) o.min_ms = f.minMs
  if (f.errorsOnly) o.errors_only = true
  if (f.topLevelOnly) o.top_level_only = true
  return o
}

/** A filter as query parameters. */
export function filterQuery(f: ServerFilter): string {
  const p = new URLSearchParams()
  for (const [k, v] of Object.entries(f)) if (v !== undefined && v !== '' && v !== false) p.set(k, String(v))
  return p.toString()
}

/** A filter in words, for the list of traces. */
export function describeFilter(f: ServerFilter | null | undefined): string {
  if (!f) return 'everything'
  const parts: string[] = []
  if (f.text) parts.push(`text “${f.text}”`)
  if (f.application) parts.push(`application “${f.application}”`)
  if (f.user) parts.push(`user “${f.user}”`)
  if (f.database) parts.push(`database “${f.database}”`)
  if (f.cmd) parts.push(f.cmd)
  if (f.min_ms) parts.push(`≥ ${f.min_ms} ms`)
  if (f.errors_only) parts.push('errors only')
  if (f.top_level_only) parts.push('top level only')
  return parts.length ? parts.join(', ') : 'everything'
}

/** What a trace is, in a few words. */
export function sourceText(t: Pick<SavedTrace, 'source' | 'state' | 'server'>): string {
  if (t.source === 'buffer') return 'saved from the buffer'
  if (t.source === 'recording') return t.state === 'recording' ? 'recording' : 'recorded'
  if (t.state === 'recording') return t.server ? `being added from ${t.server}` : 'being added'
  return t.server ? `from ${t.server}` : 'imported'
}

export const traces = {
  list: () => api.get<{ status: TraceStatus; traces: SavedTrace[] }>('/api/traces'),
  get: (id: number | string) => api.get<SavedTrace>(`/api/traces/${id}`),
  statements: (id: number | string, f: ServerFilter, after = -1, limit = 5000) =>
    api.get<{ total: number; rows: TraceRow[] }>(
      `/api/traces/${id}/statements?${filterQuery(f)}&after=${after}&limit=${limit}`,
    ),
  groups: (id: number | string, by: Exclude<GroupKey, 'none'>, f: ServerFilter) =>
    api.get<Group[]>(`/api/traces/${id}/groups?by=${by}&${filterQuery(f)}`),
  events: (id: number | string) => api.get<EventRow[]>(`/api/traces/${id}/events`),
  save: (name: string, filter: ServerFilter) => api.post<{ id: number }>('/api/traces/save', { name, filter }),
  start: (name: string, filter: ServerFilter, maxStatements: number | null, durationS: number | null) =>
    api.post<{ id: number }>('/api/traces/start', {
      name,
      filter,
      max_statements: maxStatements,
      duration_s: durationS,
    }),
  stop: (id: number) => api.post<{ stopped: boolean }>(`/api/traces/${id}/stop`),
  remove: (id: number) => api.del<{ deleted: boolean }>(`/api/traces/${id}`),
  exportUrl: (id: number | string) => `/api/traces/${id}/export`,
  /** Upload a trace file; the server adds it as a new trace. */
  async upload(file: Blob, name: string): Promise<{ id: number; statements: number }> {
    const res = await fetch(`/api/traces/import?name=${encodeURIComponent(name)}`, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/x-ndjson', 'X-Profiler-UI': '1' },
      body: file,
    })
    const data = await res.json().catch(() => null)
    if (!res.ok) throw new ApiError(res.status, (data as { error?: string } | null)?.error ?? `${res.status} ${res.statusText}`)
    return data as { id: number; statements: number }
  },
}

// ------------------------------------------------------------------ trace files

/** A trace read from a file, or about to be written to one. */
export interface TraceFile {
  trace: Partial<SavedTrace> & { name: string }
  statements: TraceRow[]
  events: EventRow[]
}

/**
 * A trace file: a `trace` line, then one line per statement and per event (oldest first), as
 * the server exports saved traces. Statements carry user and database names, because OIDs mean
 * nothing on another server.
 */
export function toLines(file: TraceFile, names: Names): string {
  const out = [JSON.stringify({ type: 'trace', format: 1, ...file.trace })]
  const rows = file.statements.slice().sort((a, b) => a.seq - b.seq)
  for (const r of rows) {
    out.push(JSON.stringify({ type: 'statement', ...r, username: userName(r, names), datname: databaseName(r, names) }))
  }
  for (const e of file.events.slice().sort((a, b) => a.seq - b.seq)) out.push(JSON.stringify({ type: 'event', ...e }))
  return out.join('\n') + '\n'
}

/** Read a trace file. Throws an Error that says what is wrong. */
export function parseLines(text: string): TraceFile {
  let file: TraceFile | null = null
  const lines = text.split(/\r?\n/)
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trim()
    if (!line) continue
    let v: Record<string, unknown>
    try {
      v = JSON.parse(line)
    } catch {
      throw new Error(`line ${i + 1} is not JSON`)
    }
    const { type, ...row } = v
    if (!file) {
      if (type !== 'trace') throw new Error('this is not a pg_profiler trace file (the first line must be the trace)')
      file = { trace: { ...(row as Partial<SavedTrace>), name: String(row.name ?? 'trace') }, statements: [], events: [] }
    } else if (type === 'statement') {
      file.statements.push(row as unknown as TraceRow)
    } else if (type === 'event') {
      file.events.push(row as unknown as EventRow)
    } else if (type === 'trace') {
      throw new Error('the file holds more than one trace')
    } else {
      throw new Error(`line ${i + 1} has an unknown type`)
    }
  }
  if (!file) throw new Error('the file is empty')
  file.statements.sort((a, b) => a.seq - b.seq)
  return file
}

/** Offer text as a file download. */
export function download(text: string, fileName: string, type: string) {
  const url = URL.createObjectURL(new Blob([text], { type }))
  const a = document.createElement('a')
  a.href = url
  a.download = fileName
  a.click()
  URL.revokeObjectURL(url)
}

/** A file name for a trace: its name without characters that need quoting. */
export function fileName(name: string): string {
  return `pg_profiler_trace_${name.replace(/[^A-Za-z0-9_-]+/g, '_').slice(0, 60)}.ndjson`
}
