<script setup lang="ts">
// One saved trace (from the server) or a trace file opened in the browser. Server traces are
// filtered and grouped by the database, so large traces work; a file is handled here.
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { session } from '../api'
import ColumnPicker from '../components/ColumnPicker.vue'
import TraceFilters from '../components/TraceFilters.vue'
import TraceGrid from '../components/TraceGrid.vue'
import { activeColumns } from '../lib/columnState'
import type { EventRow } from '../lib/feed'
import { formatDateTime, formatMs } from '../lib/format'
import { loadNames, names } from '../lib/names'
import { openedFile } from '../lib/openedFile'
import { emptyFilters, groupRows, matches, toCsv, type Group, type GroupKey, type TraceRow } from '../lib/trace'
import { describeFilter, download, serverFilter, sourceText, traces, type SavedTrace } from '../lib/traces'

const PAGE = 5000

const route = useRoute()
const router = useRouter()
const local = computed(() => route.params.id === 'file')
const id = computed(() => String(route.params.id))

const meta = ref<Partial<SavedTrace> | null>(null)
const rows = ref<TraceRow[]>([])
const total = ref(0)
const serverGroups = ref<Group[]>([])
const events = ref<EventRow[]>([])
const filters = reactive(emptyFilters())
const groupBy = ref<GroupKey>('none')
const loading = ref(true)
const error = ref('')
const showEvents = ref(false)

const canAdmin = computed(() => session.me?.role === 'admin' && session.me.admin_enabled)

// a file is filtered and grouped here; a server trace by the database
const shownRows = computed(() => (local.value ? rows.value.filter((r) => matches(r, filters, names.value)) : rows.value))
const groups = computed(() => {
  if (groupBy.value === 'none') return []
  return local.value ? groupRows(shownRows.value, groupBy.value, names.value) : serverGroups.value
})
const matching = computed(() => (local.value ? shownRows.value.length : total.value))

async function loadMeta() {
  if (local.value) {
    const f = openedFile.value
    if (!f) {
      router.replace('/traces')
      return
    }
    meta.value = { ...f.trace, note: f.trace.note ?? null, server: f.trace.server ?? f.fileName }
    rows.value = f.statements
    events.value = f.events
    loading.value = false
    return
  }
  try {
    meta.value = await traces.get(id.value)
    events.value = await traces.events(id.value)
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'could not load the trace'
  }
}

let generation = 0
async function loadRows(more = false) {
  if (local.value) return
  const g = ++generation
  loading.value = true
  const f = serverFilter(filters)
  try {
    if (groupBy.value !== 'none') {
      const gr = await traces.groups(id.value, groupBy.value, f)
      if (g !== generation) return
      serverGroups.value = gr
    }
    const after = more && rows.value.length ? rows.value[rows.value.length - 1].seq : -1
    const r = await traces.statements(id.value, f, after, PAGE)
    if (g !== generation) return
    rows.value = more ? rows.value.concat(r.rows) : r.rows
    if (!more) total.value = r.total
    error.value = ''
  } catch (e) {
    if (g === generation) error.value = e instanceof Error ? e.message : 'could not load the statements'
  } finally {
    if (g === generation) loading.value = false
  }
}

let debounce = 0
watch(
  [filters, groupBy],
  () => {
    window.clearTimeout(debounce)
    debounce = window.setTimeout(() => loadRows(), 350)
  },
  { deep: true },
)
watch(
  () => route.params.id,
  async () => {
    rows.value = []
    loadNames()
    await loadMeta()
    await loadRows()
  },
  { immediate: true },
)

// a recording grows: refresh its counters, and the rows while nothing is filtered
const timer = window.setInterval(async () => {
  if (local.value || meta.value?.state !== 'recording') return
  try {
    meta.value = await traces.get(id.value)
  } catch {
    // keep what is shown
  }
}, 5000)
onBeforeUnmount(() => {
  window.clearInterval(timer)
  window.clearTimeout(debounce)
})

function exportCsv() {
  download(
    toCsv(shownRows.value, activeColumns.value, names.value),
    `pg_profiler_trace_${String(meta.value?.name ?? 'trace').replace(/[^A-Za-z0-9_-]+/g, '_')}.csv`,
    'text/csv;charset=utf-8',
  )
}

async function stop() {
  if (!meta.value?.id) return
  try {
    await traces.stop(meta.value.id)
    meta.value = await traces.get(id.value)
    loadRows()
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'failed'
  }
}

async function remove() {
  const t = meta.value
  if (!t?.id || !window.confirm(`Delete the trace “${t.name}” and its ${t.statements} statements? This cannot be undone.`)) return
  try {
    await traces.remove(t.id)
    router.push('/traces')
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'failed'
  }
}

const replayCommand = computed(() =>
  local.value
    ? `pg_profiler_replay --file ${openedFile.value?.fileName ?? 'trace.ndjson'} --target postgres://USER@HOST/DB`
    : `pg_profiler_replay --source postgres://USER@HOST/DB --trace ${meta.value?.id ?? id.value} --target postgres://USER@TEST-HOST/DB`,
)
</script>

<template>
  <section class="trace">
    <p><RouterLink to="/traces">← Saved traces</RouterLink></p>
    <h1>{{ meta?.name ?? 'Trace' }}</h1>
    <p v-if="meta" class="muted">
      <span v-if="meta.state === 'recording'" class="state warn">recording</span>
      {{ local ? `file ${openedFile?.fileName}` : sourceText(meta as SavedTrace) }}
      <template v-if="meta.created"> · created {{ formatDateTime(meta.created) }}<template v-if="meta.created_by"> by {{ meta.created_by }}</template></template>
      <template v-if="meta.stopped"> · ended {{ formatDateTime(meta.stopped) }}</template>
      · {{ local ? rows.length : meta.statements }} statements, {{ local ? events.length : meta.events }} events
      <template v-if="meta.lost"> · <span class="bad">{{ meta.lost }} lost</span> (the buffer wrapped before they were read)</template>
      · filter: {{ describeFilter(meta.filter) }}
      <template v-if="meta.note"><br />{{ meta.note }}</template>
    </p>
    <p v-if="error" class="error" role="alert">{{ error }}</p>

    <div class="toolbar">
      <a v-if="!local" class="button" :href="traces.exportUrl(id)" download>Export file</a>
      <button @click="exportCsv" :disabled="!shownRows.length">Export CSV</button>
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
      <button v-if="!local && canAdmin && meta?.state === 'recording'" @click="stop">Stop recording</button>
      <button v-if="!local && canAdmin" class="danger" @click="remove">Delete</button>
      <div class="spacer"></div>
      <span class="muted">
        <template v-if="groupBy === 'none'">{{ shownRows.length }} of {{ matching }} matching statements</template>
        <template v-else>{{ groups.length }} groups</template>
        <template v-if="loading"> · loading…</template>
      </span>
    </div>

    <TraceFilters :filters="filters" />

    <TraceGrid
      :rows="shownRows"
      :groups="groups"
      :group-by="groupBy"
      :columns="activeColumns"
      :names="names"
      :loading="loading"
      :empty-text="local || total || rows.length ? 'No statements match the filters.' : 'This trace has no statements.'"
    >
      <template #after>
        <button v-if="!local && groupBy === 'none' && rows.length < total" class="more" :disabled="loading" @click="loadRows(true)">
          Load {{ Math.min(PAGE, total - rows.length) }} more from the server
        </button>
      </template>
    </TraceGrid>

    <h2>
      <button class="link" @click="showEvents = !showEvents" :aria-expanded="showEvents">{{ showEvents ? '▾' : '▸' }} Events ({{ events.length }})</button>
    </h2>
    <div v-if="showEvents && events.length" class="grid-wrap">
      <table class="grid compact">
        <thead><tr><th>Time</th><th>Kind</th><th class="r">PID</th><th>Application</th><th class="r">Duration (ms)</th><th>Detail</th></tr></thead>
        <tbody>
          <tr v-for="e in events" :key="e.seq">
            <td>{{ formatDateTime(e.ts) }}</td>
            <td><span class="kind" :class="e.kind">{{ e.kind }}</span></td>
            <td class="r">{{ e.pid }}</td>
            <td>{{ e.application_name }}</td>
            <td class="r">{{ e.duration_ms ? formatMs(e.duration_ms) : '' }}</td>
            <td class="wrap">{{ e.detail }}</td>
          </tr>
        </tbody>
      </table>
    </div>

    <h2>Replay</h2>
    <p class="muted">
      <code>pg_profiler_replay</code> (in the UI image) runs the trace's sessions again on a test server, in their order
      and at their pace (<code>--speed</code> changes it). Without <code>--execute</code> it only reports what it would do.
    </p>
    <pre class="sql">{{ replayCommand }} --execute</pre>
  </section>
</template>
