<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import { session } from '../api'
import { formatDateTime } from '../lib/format'
import { openedFile } from '../lib/openedFile'
import { describeFilter, parseLines, sourceText, traces, type SavedTrace, type TraceStatus } from '../lib/traces'

const router = useRouter()
const list = ref<SavedTrace[]>([])
const status = ref<TraceStatus | null>(null)
const error = ref('')
const message = ref('')
const busy = ref(false)
const loaded = ref(false)

const canAdmin = computed(() => session.me?.role === 'admin' && session.me.admin_enabled)
const recording = computed(() => list.value.some((t) => t.state === 'recording'))

async function load() {
  try {
    const r = await traces.list()
    list.value = r.traces
    status.value = r.status
    error.value = ''
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'could not load the traces'
  } finally {
    loaded.value = true
  }
}
onMounted(load)
// keep the counters of running recordings moving
const timer = window.setInterval(() => {
  if (recording.value) load()
}, 5000)
onBeforeUnmount(() => window.clearInterval(timer))

async function act(label: string, fn: () => Promise<unknown>) {
  busy.value = true
  message.value = ''
  error.value = ''
  try {
    await fn()
    message.value = label
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'failed'
  } finally {
    busy.value = false
    await load()
  }
}

const stop = (t: SavedTrace) => act(`“${t.name}” was stopped.`, () => traces.stop(t.id))
function remove(t: SavedTrace) {
  if (window.confirm(`Delete the trace “${t.name}” and its ${t.statements} statements? This cannot be undone.`)) {
    act(`“${t.name}” was deleted.`, () => traces.remove(t.id))
  }
}

// files: open one to look at it here, or (admins) add it to the saved traces
const fileInput = ref<HTMLInputElement | null>(null)
const uploadInput = ref<HTMLInputElement | null>(null)

async function openFile(ev: Event) {
  const f = (ev.target as HTMLInputElement).files?.[0]
  if (!f) return
  error.value = ''
  try {
    openedFile.value = { ...parseLines(await f.text()), fileName: f.name }
    router.push('/traces/file')
  } catch (e) {
    error.value = `${f.name}: ${e instanceof Error ? e.message : 'could not be read'}`
  } finally {
    ;(ev.target as HTMLInputElement).value = ''
  }
}

async function uploadFile(ev: Event) {
  const f = (ev.target as HTMLInputElement).files?.[0]
  ;(ev.target as HTMLInputElement).value = ''
  if (!f) return
  const name = window.prompt('Name of the new trace', f.name.replace(/\.ndjson$|\.jsonl$/i, ''))
  if (!name) return
  await act(`${f.name} was added.`, async () => {
    const r = await traces.upload(f, name)
    message.value = `${r.statements} statements added.`
  })
}

const warning = computed(() => {
  const s = status.value
  if (!s) return ''
  if (!s.available) return 'Saved traces need version 0.6.0 of the extension in this database (ALTER EXTENSION pg_profiler UPDATE).'
  if (s.in_recovery)
    return s.archive_configured
      ? 'This server is a standby. Its traces are saved and recorded into the primary’s archive database (recordings by the web UI, while it runs); the list shows the primary’s traces as replicated here.'
      : 'This server is a standby: it is read-only, so it cannot save or record traces (set PROFILER_ARCHIVE_DB_URL to the primary’s archive database). The traces listed are the primary’s.'
  if (s.database !== s.archive_database)
    return `The UI is connected to “${s.database}”, but recordings are collected in the archive database “${s.archive_database}”. Point PROFILER_DB_URL and PROFILER_ADMIN_DB_URL there.`
  return ''
})
</script>

<template>
  <section>
    <h1>Saved traces</h1>
    <p class="muted">
      Traces kept in tables: saved from the server’s buffer or recorded over time (use <b>Save buffer</b> or <b>Record</b>
      on the Live Trace), or imported from a file. Open one to filter, group and export it, or replay it with
      <code>pg_profiler_replay</code>.
    </p>
    <p v-if="warning" class="notice">{{ warning }}</p>
    <p v-if="status && status.available && !status.capture_params" class="muted">
      Bind parameters are not being captured (<code>pg_profiler.capture_params</code>), so statements with parameters
      cannot be replayed.
    </p>
    <p v-if="error" class="error" role="alert">{{ error }}</p>
    <p v-if="message" class="notice" role="status">{{ message }}</p>

    <div class="toolbar">
      <button @click="fileInput?.click()">Open a file…</button>
      <input ref="fileInput" type="file" accept=".ndjson,.jsonl,.json,application/x-ndjson" hidden @change="openFile" />
      <template v-if="canAdmin && status?.available && (!status.in_recovery || status.archive_configured)">
        <button :disabled="busy" @click="uploadInput?.click()">Import a file…</button>
        <input ref="uploadInput" type="file" accept=".ndjson,.jsonl,.json,application/x-ndjson" hidden @change="uploadFile" />
      </template>
      <div class="spacer"></div>
      <RouterLink to="/trace">Live Trace →</RouterLink>
    </div>

    <div class="grid-wrap" v-if="list.length">
      <table class="grid compact">
        <thead>
          <tr>
            <th>Name</th><th>What</th><th>Filter</th><th>Created</th><th>Ended</th>
            <th class="r">Statements</th><th class="r">Events</th>
            <th class="r" title="statements overwritten in the buffer before the recording read them">Lost</th>
            <th>Note</th><th></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="t in list" :key="t.id">
            <td><RouterLink :to="`/traces/${t.id}`">{{ t.name }}</RouterLink></td>
            <td>
              <span v-if="t.state === 'recording'" class="state warn">{{ sourceText(t) }}</span>
              <span v-else>{{ sourceText(t) }}</span>
            </td>
            <td class="wrap">{{ describeFilter(t.filter) }}</td>
            <td>{{ formatDateTime(t.created) }} <small v-if="t.created_by">by {{ t.created_by }}</small></td>
            <td>
              <template v-if="t.stopped">{{ formatDateTime(t.stopped) }}</template>
              <small v-else-if="t.stop_at" class="muted">until {{ formatDateTime(t.stop_at) }}</small>
            </td>
            <td class="r">{{ t.statements }}<small v-if="t.max_statements && t.state === 'recording'" class="muted"> / {{ t.max_statements }}</small></td>
            <td class="r">{{ t.events }}</td>
            <td class="r" :class="{ bad: t.lost }">{{ t.lost || '' }}</td>
            <td class="wrap muted">{{ t.note }}</td>
            <td class="actions">
              <a class="button" :href="traces.exportUrl(t.id)" download>Export</a>
              <button v-if="canAdmin && t.state === 'recording'" :disabled="busy" @click="stop(t)">Stop</button>
              <button v-if="canAdmin" class="danger" :disabled="busy" @click="remove(t)">Delete</button>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <p v-else-if="loaded && status?.available" class="muted">No saved traces yet.</p>
  </section>
</template>
