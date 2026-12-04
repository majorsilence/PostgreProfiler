// Plan control: forced plans, query hints and the automatic plan correction.
import { api } from '../api'

type Id = string | number

export interface Features {
  hints: boolean
  forcing: boolean
  corrections: boolean
}

/** A forced plan, as `pg_profiler_forced()` lists it. */
export interface Forced {
  dbid: Id
  database: string | null
  queryid: Id
  plan_id: Id
  backend: string
  status: 'pending' | 'ok' | 'mismatch' | 'failed' | string
  directions: string
  switches: string
  created: string | null
  applied: number
  matched: number
  missed: number
  observed_plan_id: Id | null
  checked: string | null
  reason: string | null
  query?: string | null
}

/** A query hint, as `pg_profiler_hints()` lists it. */
export interface Hint {
  dbid: Id
  database: string | null
  queryid: Id
  hints: string
  created: string | null
  applied: number
  query?: string | null
}

/** An attempt of the automatic plan correction (`pg_profiler_corrections`). */
export interface Correction {
  id: number
  dbid: Id
  database?: string | null
  queryid: Id
  query: string | null
  state: 'proposed' | 'forced' | 'kept' | 'reverted' | 'failed' | 'cancelled' | string
  created: string
  forced_at: string | null
  decided_at: string | null
  good_plan_id: Id
  bad_plan_ids: Id[]
  good_calls: number
  good_avg_ms: number | null
  bad_calls: number
  bad_avg_ms: number | null
  after_calls: number | null
  after_avg_ms: number | null
  reason: string | null
}

export interface Setting {
  name: string
  setting: string
  unit: string | null
  short_desc: string
}

export interface Backend {
  pg19: boolean
  plan_advice: boolean
  pg_hint_plan: boolean
}

export interface Overview {
  features: Features
  forced: Forced[] | null
  hints: Hint[] | null
  corrections: Correction[] | null
  settings: Setting[]
  backend: Backend
}

export interface QueryControl {
  features: Features
  forced: Forced | null
  hint: Hint | null
  corrections: Correction[]
}

export interface CorrectionAction {
  dbid: Id
  queryid: Id
  action: string
  detail: string
}

const q = (params: Record<string, string>): string =>
  Object.entries(params)
    .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(v)}`)
    .join('&')

export const control = {
  overview: () => api.get<Overview>('/api/control'),
  query: (dbid: string, queryid: string) =>
    api.get<QueryControl>(`/api/qs/query/control?${q({ dbid, queryid })}`),
  force: (dbid: Id, queryid: Id, planId: Id) =>
    api.post<{ directions: string; database: string }>('/api/control/force', {
      dbid: Number(dbid),
      queryid: String(queryid),
      plan_id: String(planId),
    }),
  unforce: (dbid: Id, queryid: Id) =>
    api.post<{ removed: boolean }>('/api/control/unforce', { dbid: Number(dbid), queryid: String(queryid) }),
  setHint: (dbid: Id, queryid: Id, hints: string) =>
    api.post<{ hints: string }>('/api/control/hint', { dbid: Number(dbid), queryid: String(queryid), hints }),
  removeHint: (dbid: Id, queryid: Id) =>
    api.post<{ removed: boolean }>('/api/control/unhint', { dbid: Number(dbid), queryid: String(queryid) }),
  correct: (dryRun: boolean) =>
    api.post<{ dry_run: boolean; actions: CorrectionAction[] }>('/api/control/correct', { dry_run: dryRun }),
}

/** The last six digits of an id, as the plan lists show it. */
export const short = (id: Id | null | undefined): string => (id === null || id === undefined ? '' : String(id).slice(-6))

/** What the status of a forced plan means, in a few words. */
export function forcedStatusText(f: Pick<Forced, 'status' | 'reason'>): string {
  switch (f.status) {
    case 'pending':
      return 'waiting for the query to run'
    case 'ok':
      return 'the planner follows it'
    case 'mismatch':
      return f.reason ?? 'the last run had another plan'
    case 'failed':
      return f.reason ?? 'given up: the planner did not produce this plan'
    default:
      return f.status
  }
}

/** Badge class of a forced plan's status or a correction's state. */
export function tone(state: string): 'good' | 'bad' | 'warn' | 'neutral' {
  if (state === 'ok' || state === 'kept') return 'good'
  if (state === 'failed' || state === 'reverted') return 'bad'
  if (state === 'mismatch' || state === 'forced' || state === 'pending' || state === 'proposed') return 'warn'
  return 'neutral'
}

/** The forcing back end of this server, and what is missing if it is not loaded. */
export function backendStatus(b: Backend): { name: string; ready: boolean; missing: string } {
  if (b.pg19) {
    return {
      name: 'plan advice (pg_plan_advice)',
      ready: b.plan_advice,
      missing: "add pg_plan_advice to shared_preload_libraries (for example 'pg_profiler,pg_plan_advice') and restart",
    }
  }
  return {
    name: 'pg_hint_plan',
    ready: b.pg_hint_plan,
    missing:
      "install pg_hint_plan, add it to shared_preload_libraries before pg_profiler ('pg_hint_plan,pg_profiler'), " +
      'restart, and run CREATE EXTENSION pg_hint_plan in each database whose queries are forced',
  }
}

/** How much faster (or slower) the forced plan ran than the regressed plans. */
export function gain(c: Pick<Correction, 'bad_avg_ms' | 'after_avg_ms'>): number | null {
  if (!c.bad_avg_ms || !c.after_avg_ms) return null
  return c.bad_avg_ms / c.after_avg_ms
}

/** Settings shown as `name = value unit`, without the `pg_profiler.` prefix. */
export function settingText(s: Setting): string {
  const name = s.name.replace(/^pg_profiler\./, '')
  return `${name} = ${s.setting}${s.unit ? ' ' + s.unit : ''}`
}
