import { describe, expect, it } from 'vitest'
import { backendStatus, forcedStatusText, gain, settingText, short, tone } from './control'

describe('plan control', () => {
  it('shortens ids like the plan lists', () => {
    expect(short('-8886085649470066503')).toBe('066503')
    expect(short(42)).toBe('42')
    expect(short(null)).toBe('')
  })
  it('explains the status of a forced plan', () => {
    expect(forcedStatusText({ status: 'ok', reason: null })).toBe('the planner follows it')
    expect(forcedStatusText({ status: 'pending', reason: null })).toBe('waiting for the query to run')
    expect(forcedStatusText({ status: 'failed', reason: 'the planner produced plan 7 instead of 5' })).toBe(
      'the planner produced plan 7 instead of 5',
    )
  })
  it('colours states', () => {
    expect(tone('ok')).toBe('good')
    expect(tone('kept')).toBe('good')
    expect(tone('reverted')).toBe('bad')
    expect(tone('forced')).toBe('warn')
    expect(tone('cancelled')).toBe('neutral')
  })
  it('says which back end forcing needs', () => {
    expect(backendStatus({ pg19: true, plan_advice: true, pg_hint_plan: false })).toMatchObject({ ready: true })
    const b = backendStatus({ pg19: false, plan_advice: false, pg_hint_plan: false })
    expect(b.ready).toBe(false)
    expect(b.name).toBe('pg_hint_plan')
    expect(b.missing).toContain('shared_preload_libraries')
  })
  it('computes the gain of a correction', () => {
    expect(gain({ bad_avg_ms: 30, after_avg_ms: 10 })).toBe(3)
    expect(gain({ bad_avg_ms: 30, after_avg_ms: null })).toBeNull()
  })
  it('shows settings without the prefix', () => {
    expect(settingText({ name: 'pg_profiler.correction_window', setting: '1800', unit: 's', short_desc: '' })).toBe(
      'correction_window = 1800 s',
    )
  })
})
