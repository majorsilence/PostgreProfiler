<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { RouterLink } from 'vue-router'
import { session } from '../api'
import {
  backendStatus,
  control,
  forcedStatusText,
  gain,
  settingText,
  short,
  tone,
  type CorrectionAction,
  type Forced,
  type Hint,
  type Overview,
} from '../lib/control'
import { formatDateTime, formatMs, oneLine } from '../lib/format'
import { queryPath } from '../lib/storeCommon'

const data = ref<Overview | null>(null)
const error = ref('')
const message = ref('')
const busy = ref(false)
const round = ref<{ dryRun: boolean; actions: CorrectionAction[] } | null>(null)

const canAdmin = computed(() => session.me?.role === 'admin' && session.me.admin_enabled)

async function load() {
  try {
    data.value = await control.overview()
    error.value = ''
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'could not load'
  }
}
onMounted(load)
const timer = window.setInterval(load, 15000)
onBeforeUnmount(() => window.clearInterval(timer))

async function act(label: string, fn: () => Promise<unknown>) {
  message.value = ''
  busy.value = true
  try {
    await fn()
    message.value = label
  } catch (e) {
    message.value = e instanceof Error ? e.message : 'failed'
  } finally {
    busy.value = false
    await load()
  }
}

const unforce = (f: Forced) => {
  if (window.confirm(`Stop forcing plan …${short(f.plan_id)} of query ${f.queryid}? The planner chooses freely again.`)) {
    act('The plan is no longer forced.', () => control.unforce(f.dbid, f.queryid))
  }
}
const removeHint = (h: Hint) => {
  if (window.confirm(`Remove the hint "${h.hints}" of query ${h.queryid}?`)) {
    act('The hint was removed.', () => control.removeHint(h.dbid, h.queryid))
  }
}
const runRound = (dryRun: boolean) => {
  if (!dryRun && !window.confirm('Run a round of automatic plan correction now? It may force plans of regressed queries.')) return
  act(dryRun ? 'Checked for regressions (nothing was changed).' : 'Ran a round of plan correction.', async () => {
    const r = await control.correct(dryRun)
    round.value = { dryRun: r.dry_run, actions: r.actions }
  })
}

const backend = computed(() => (data.value ? backendStatus(data.value.backend) : null))
const mode = computed(() => data.value?.settings.find((s) => s.name === 'pg_profiler.auto_correction')?.setting ?? null)
const modeText: Record<string, string> = {
  off: 'off: nothing is corrected (forced plans that are being watched are still settled)',
  report: 'report: regressions are recorded as proposals, nothing is forced',
  on: 'on: regressed queries get their best earlier plan forced, which is kept only if it helps',
}
const thresholds = computed(() => (data.value?.settings ?? []).filter((s) => s.name !== 'pg_profiler.auto_correction'))
const dbName = (database: string | null | undefined, dbid: string | number) => database ?? `OID ${dbid}`
</script>

<template>
  <section>
    <h1>Plan control</h1>
    <p class="muted">
      Plans that are forced, planner settings given to single queries (hints), and what the automatic plan correction did.
      Plans are forced from a query's page: open it from any list and use <b>Force</b> next to the plan you want.
    </p>
    <p v-if="error" class="error" role="alert">{{ error }}</p>
    <p v-if="message" class="notice" role="status">{{ message }}</p>

    <div class="cards" v-if="data">
      <div class="card stat" v-if="backend">
        <h3>Forcing</h3>
        <p>
          {{ backend.name }}:
          <b :class="backend.ready ? 'good' : 'bad'">{{ backend.ready ? 'loaded' : 'not loaded' }}</b>
          <br /><small v-if="!backend.ready" class="muted">To force plans, {{ backend.missing }}.</small>
          <small v-else class="muted">{{ data.forced?.length ?? 0 }} plans forced · hints for {{ data.hints?.length ?? 0 }} queries</small>
        </p>
      </div>
      <div class="card stat">
        <h3>Automatic correction</h3>
        <p v-if="mode">
          <b>{{ mode }}</b>
          <br /><small class="muted">{{ modeText[mode] ?? '' }}</small>
        </p>
        <p v-else class="muted">Not available in this version of the extension (needs 0.5.0).</p>
        <p v-if="canAdmin && data.features.corrections" class="buttons">
          <button :disabled="busy" @click="runRound(true)">Check now</button>
          <button :disabled="busy" @click="runRound(false)">Run a round now…</button>
        </p>
      </div>
    </div>

    <div v-if="round" class="card">
      <h3>{{ round.dryRun ? 'Check' : 'Round' }}: {{ round.actions.length }} {{ round.actions.length === 1 ? 'action' : 'actions' }}</h3>
      <table class="grid compact" v-if="round.actions.length">
        <thead><tr><th>Query</th><th>Action</th><th>Detail</th></tr></thead>
        <tbody>
          <tr v-for="(a, i) in round.actions" :key="i">
            <td><RouterLink :to="queryPath(a.dbid, a.queryid)">{{ a.queryid }}</RouterLink></td>
            <td><span class="state" :class="tone(a.action)">{{ a.action }}</span></td>
            <td class="wrap">{{ a.detail }}</td>
          </tr>
        </tbody>
      </table>
      <p v-else class="muted">No forced plan needed settling and no query regressed.</p>
    </div>

    <h2>Forced plans</h2>
    <p v-if="data && !data.features.forcing" class="muted">Not available in this version of the extension (needs 0.4.0).</p>
    <div class="grid-wrap" v-else-if="data?.forced?.length">
      <table class="grid compact">
        <thead>
          <tr>
            <th>Database</th><th>Statement</th><th>Plan</th><th>Status</th><th>Since</th>
            <th class="r" title="times the planner was given the directions">Applied</th>
            <th class="r" title="runs that had the forced plan / another plan">Matched / missed</th>
            <th v-if="canAdmin"></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="f in data.forced" :key="f.dbid + ':' + f.queryid">
            <td>{{ dbName(f.database, f.dbid) }}</td>
            <td class="stmt narrow" :title="f.query ?? ''">
              <RouterLink :to="queryPath(f.dbid, f.queryid)">{{ oneLine(f.query, 100) || f.queryid }}</RouterLink>
            </td>
            <td><code :title="f.directions + (f.switches ? ' [' + f.switches + ']' : '')">…{{ short(f.plan_id) }}</code></td>
            <td class="wrap"><span class="state" :class="tone(f.status)">{{ f.status }}</span> <small class="muted">{{ forcedStatusText(f) }}</small></td>
            <td>{{ formatDateTime(f.created) }}</td>
            <td class="r">{{ f.applied }}</td>
            <td class="r">{{ f.matched }} / <span :class="{ bad: f.missed }">{{ f.missed }}</span></td>
            <td v-if="canAdmin" class="actions"><button :disabled="busy" @click="unforce(f)">Un-force</button></td>
          </tr>
        </tbody>
      </table>
    </div>
    <p v-else-if="data" class="muted">No plan is forced.</p>

    <h2>Hints</h2>
    <p v-if="data && !data.features.hints" class="muted">Not available in this version of the extension (needs 0.3.0).</p>
    <div class="grid-wrap" v-else-if="data?.hints?.length">
      <table class="grid compact">
        <thead>
          <tr><th>Database</th><th>Statement</th><th>Settings</th><th>Since</th><th class="r" title="times the planner used them">Applied</th><th v-if="canAdmin"></th></tr>
        </thead>
        <tbody>
          <tr v-for="h in data.hints" :key="h.dbid + ':' + h.queryid">
            <td>{{ dbName(h.database, h.dbid) }}</td>
            <td class="stmt narrow" :title="h.query ?? ''">
              <RouterLink :to="queryPath(h.dbid, h.queryid)">{{ oneLine(h.query, 100) || h.queryid }}</RouterLink>
            </td>
            <td><code>{{ h.hints }}</code></td>
            <td>{{ formatDateTime(h.created) }}</td>
            <td class="r">{{ h.applied }}</td>
            <td v-if="canAdmin" class="actions"><button :disabled="busy" @click="removeHint(h)">Remove</button></td>
          </tr>
        </tbody>
      </table>
    </div>
    <p v-else-if="data" class="muted">No query has a hint. Hints are set on a query's page.</p>

    <h2>Correction attempts</h2>
    <p v-if="data && !data.features.corrections" class="muted">Not available in this version of the extension (needs 0.5.0).</p>
    <div class="grid-wrap" v-else-if="data?.corrections?.length">
      <table class="grid compact">
        <thead>
          <tr>
            <th>When</th><th>Database</th><th>Statement</th><th>State</th><th>Plan forced</th>
            <th class="r" title="average of the good plan before the regression">Before (ms)</th>
            <th class="r" title="average of the regressed plans">Regressed (ms)</th>
            <th class="r" title="average with the forced plan">With forced plan (ms)</th>
            <th>Why</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="c in data.corrections" :key="c.id">
            <td>{{ formatDateTime(c.created) }}</td>
            <td>{{ dbName(c.database, c.dbid) }}</td>
            <td class="stmt narrow" :title="c.query ?? ''">
              <RouterLink :to="queryPath(c.dbid, c.queryid)">{{ oneLine(c.query, 80) || c.queryid }}</RouterLink>
            </td>
            <td><span class="state" :class="tone(c.state)">{{ c.state }}</span></td>
            <td><code :title="'instead of ' + c.bad_plan_ids.map(short).join(', ')">…{{ short(c.good_plan_id) }}</code></td>
            <td class="r">{{ formatMs(c.good_avg_ms) }}</td>
            <td class="r">{{ formatMs(c.bad_avg_ms) }}</td>
            <td class="r">
              {{ formatMs(c.after_avg_ms) }}
              <small v-if="gain(c)" class="muted">({{ gain(c)!.toFixed(1) }}×)</small>
            </td>
            <td class="wrap muted">{{ c.reason }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <p v-else-if="data" class="muted">
      No attempts yet. The automatic correction is switched on with <code>pg_profiler.auto_correction</code>
      (<code>report</code> only records proposals).
    </p>

    <template v-if="thresholds.length">
      <h2>Correction settings</h2>
      <table class="grid compact">
        <tbody>
          <tr v-for="s in thresholds" :key="s.name">
            <td><code>{{ settingText(s) }}</code></td>
            <td class="muted wrap">{{ s.short_desc }}</td>
          </tr>
        </tbody>
      </table>
      <p class="muted">Change them in <code>postgresql.conf</code> or with <code>ALTER SYSTEM</code> (a reload is enough).</p>
    </template>

    <p v-if="session.me && !canAdmin" class="muted">
      Forcing, hints and running a correction round need the admin role<span v-if="session.me.role === 'admin'"> and an admin
      database connection (<code>PROFILER_ADMIN_DB_URL</code>)</span>.
    </p>
  </section>
</template>
