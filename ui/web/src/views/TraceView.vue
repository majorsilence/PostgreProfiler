<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { api, session } from '../api'
import ColumnPicker from '../components/ColumnPicker.vue'
import TraceFilters from '../components/TraceFilters.vue'
import TraceGrid from '../components/TraceGrid.vue'
import { activeColumns } from '../lib/columnState'
import { subscribe, type EventRow } from '../lib/feed'
import { loadNames, names } from '../lib/names'
import { emptyFilters, groupRows, matches, mergeNewest, toCsv, type GroupKey, type TraceRow } from '../lib/trace'
import { describeFilter, download, fileName, serverFilter, toLines, traces, type TraceStatus } from '../lib/traces'

const MAX_ROWS = 5000

const rows = ref<TraceRow[]>([])
const events = ref<EventRow[]>([])
const pending = ref<TraceRow[]>([]) // rows that arrived while paused, oldest first
const paused = ref(false)
const lapped = ref(false)
const loading = ref(true)
const error = ref('')
const filters = reactive(emptyFilters())
const groupBy = ref<GroupKey>('none')
const showExport = ref(false)

const visible = computed(() => rows.value.filter((r) => matches(r, filters, names.value)))
const groups = computed(() => (groupBy.value === 'none' ? [] : groupRows(visible.value, groupBy.value, names.value)))

let stop: (() => void) | null = null

onMounted(async () => {
  loadNames()
  try {
    rows.value = await api.get<TraceRow[]>('/api/trace?limit=500')
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'could not load the trace'
  } finally {
    loading.value = false
  }
  stop = subscribe((batch) => {
    if (batch.lapped) lapped.value = true
    if (batch.events.length) events.value = events.value.concat(batch.events).slice(-1000)
    if (batch.trace.length === 0) return
    if (paused.value) {
      pending.value = pending.value.concat(batch.trace).slice(-MAX_ROWS)
    } else {
      rows.value = mergeNewest(rows.value, batch.trace.slice(), MAX_ROWS)
    }
  })
})

onBeforeUnmount(() => stop?.())

function resume() {
  paused.value = false
  if (pending.value.length) rows.value = mergeNewest(rows.value, pending.value.slice(), MAX_ROWS)
  pending.value = []
}

const grid = ref<InstanceType<typeof TraceGrid> | null>(null)
function clearView() {
  rows.value = []
  pending.value = []
  events.value = []
  grid.value?.clearSelection()
  lapped.value = false
}

const stamp = () => new Date().toISOString().replace(/[:.]/g, '-')

function exportCsv() {
  showExport.value = false
  download(toCsv(visible.value, activeColumns.value, names.value), `pg_profiler_trace_${stamp()}.csv`, 'text/csv;charset=utf-8')
}

/** The rows shown, as a trace file that the saved traces page and the replay tool read. */
function exportFile() {
  showExport.value = false
  const name = `live trace ${new Date().toLocaleString()}`
  const text = toLines(
    { trace: { name, filter: serverFilter(filters), server: location.host, source: 'client' }, statements: visible.value, events: events.value },
    names.value,
  )
  download(text, fileName(`live_${stamp()}`), 'application/x-ndjson')
}

// ------------------------------------------------------- saving on the server (admin)

const canAdmin = computed(() => session.me?.role === 'admin' && session.me.admin_enabled)
const panel = ref<'none' | 'save' | 'record'>('none')
const status = ref<TraceStatus | null>(null)
const busy = ref(false)
const form = reactive({ name: '', useFilters: true, minutes: 10, maxStatements: 100000 })
const saved = ref<{ id: number; text: string } | null>(null)

watch(panel, async (p) => {
  if (p === 'none') return
  form.name = `${p === 'save' ? 'trace' : 'recording'} ${new Date().toLocaleString()}`
  saved.value = null
  try {
    status.value = (await traces.list()).status
  } catch {
    status.value = null
  }
})

const filterText = computed(() => describeFilter(form.useFilters ? serverFilter(filters) : {}))
const recordWarning = computed(() => {
  const s = status.value
  if (!s) return ''
  if (!s.available) return 'Saved traces need version 0.6.0 of the extension (ALTER EXTENSION pg_profiler UPDATE).'
  if (s.in_recovery)
    return s.archive_configured
      ? 'This server is a standby: the web UI records it into the primary’s archive database, as long as the UI runs.'
      : 'This server is a standby and cannot record. Set PROFILER_ARCHIVE_DB_URL to the primary’s archive database, or export the trace to a file.'
  if (s.database !== s.archive_database)
    return `Recordings are collected in the archive database “${s.archive_database}”, but the UI is connected to “${s.database}”: nothing would be collected.`
  if (!s.archiver_running) return 'The archiver is not running, so the recording would not be collected.'
  return ''
})

async function submit() {
  busy.value = true
  error.value = ''
  const f = form.useFilters ? serverFilter(filters) : {}
  try {
    if (panel.value === 'save') {
      const r = await traces.save(form.name, f)
      saved.value = { id: r.id, text: 'The buffer was saved.' }
    } else {
      const r = await traces.start(form.name, f, form.maxStatements > 0 ? form.maxStatements : null, form.minutes > 0 ? form.minutes * 60 : null)
      saved.value = { id: r.id, text: 'Recording started. The server keeps recording when you leave this page.' }
    }
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'failed'
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <section class="trace">
    <div class="toolbar">
      <button v-if="!paused" @click="paused = true" title="Stop adding new rows (they are kept)">⏸ Pause</button>
      <button v-else class="primary" @click="resume">▶ Resume<span v-if="pending.length"> ({{ pending.length }} new)</span></button>
      <button @click="clearView" title="Empty this view (the server's buffer is not touched)">Clear view</button>
      <div class="dropdown">
        <button @click="showExport = !showExport" :disabled="!visible.length" :aria-expanded="showExport">Export ▾</button>
        <div v-if="showExport" class="menu card" @mouseleave="showExport = false">
          <button class="link" @click="exportCsv">CSV (the columns shown)</button>
          <button class="link" @click="exportFile">Trace file (for Saved Traces and replay)</button>
        </div>
      </div>
      <ColumnPicker />
      <label class="inline">
        Group by
        <select v-model="groupBy">
          <option value="none">Nothing (every execution)</option>
          <option value="queryid">Statement</option>
          <option value="application_name">Application</option>
          <option value="user">User</option>
          <option value="pid">Session (backend)</option>
        </select>
      </label>
      <template v-if="canAdmin">
        <button @click="panel = panel === 'save' ? 'none' : 'save'" :aria-expanded="panel === 'save'" title="Copy what the server's buffer holds into a saved trace">Save buffer…</button>
        <button @click="panel = panel === 'record' ? 'none' : 'record'" :aria-expanded="panel === 'record'" title="Let the server record into a saved trace">● Record…</button>
      </template>
      <div class="spacer"></div>
      <span class="muted">{{ visible.length }} of {{ rows.length }} rows<span v-if="paused"> · paused</span></span>
    </div>

    <form v-if="panel !== 'none'" class="card save-form" @submit.prevent="submit">
      <h3>{{ panel === 'save' ? 'Save the server’s buffer as a trace' : 'Record a trace on the server' }}</h3>
      <p class="muted" v-if="panel === 'save'">
        Copies every statement and event the server’s buffer still holds (not only the rows shown here) into a saved trace.
      </p>
      <p class="muted" v-else>
        The server copies new statements and events into the trace every second until it is stopped, the time is up or it is full.
      </p>
      <div class="filters">
        <label class="inline">Name <input v-model="form.name" required maxlength="200" class="wide" /></label>
        <label class="check"><input type="checkbox" v-model="form.useFilters" /> only what the filters show: {{ filterText }}</label>
        <template v-if="panel === 'record'">
          <label class="inline">for <input v-model.number="form.minutes" type="number" min="0" class="narrow" /> minutes</label>
          <label class="inline">at most <input v-model.number="form.maxStatements" type="number" min="0" step="1000" /> statements</label>
        </template>
      </div>
      <p v-if="panel === 'record' && recordWarning" class="notice">{{ recordWarning }}</p>
      <p v-if="saved" class="notice" role="status">
        {{ saved.text }} <RouterLink :to="`/traces/${saved.id}`">Open the trace →</RouterLink>
      </p>
      <p class="buttons">
        <button class="primary" :disabled="busy || !form.name.trim()">{{ panel === 'save' ? 'Save' : 'Start recording' }}</button>
        <button type="button" @click="panel = 'none'">Close</button>
      </p>
    </form>

    <TraceFilters :filters="filters" />

    <p v-if="lapped" class="notice">
      Some rows were overwritten before they could be read (the server's buffer wrapped). Raise
      <code>pg_profiler.buffer_size</code> or filter at the source with capture rules.
      <button class="link" @click="lapped = false">Dismiss</button>
    </p>
    <p v-if="error" class="error" role="alert">{{ error }}</p>
    <p v-if="loading" class="muted">Loading…</p>

    <TraceGrid
      ref="grid"
      :rows="visible"
      :groups="groups"
      :group-by="groupBy"
      :columns="activeColumns"
      :names="names"
      :loading="loading"
      :empty-text="rows.length ? 'No rows match the filters.' : 'Nothing recorded yet. Run some statements.'"
    />
  </section>
</template>
