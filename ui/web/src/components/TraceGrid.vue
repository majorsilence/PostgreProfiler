<script setup lang="ts">
// The grid of executions (or of groups) with the detail pane, shared by the live trace and the
// saved traces. Rows arrive filtered and in the order they are shown.
import { computed, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { api } from '../api'
import type { Column } from '../lib/columns'
import { formatBytes, formatDateTime, formatMs } from '../lib/format'
import { databaseName, isError, userName, type Group, type GroupKey, type Names, type TraceRow } from '../lib/trace'

const PAGE = 300

const props = defineProps<{
  rows: TraceRow[]
  groups: Group[]
  groupBy: GroupKey
  columns: Column[]
  names: Names
  /** Shown when there are no rows. */
  emptyText: string
  loading?: boolean
}>()

const shown = ref(PAGE)
const selected = ref<TraceRow | null>(null)
const plan = ref<{ plan: string; format: string; reason: string; ts: string; exec_time_ms: number; has_actuals: boolean } | null>(null)
const planState = ref<'idle' | 'loading' | 'missing'>('idle')

// a new filter or grouping starts at the top again
watch(
  () => [props.groupBy, props.rows.length === 0],
  () => (shown.value = PAGE),
)

const page = computed(() => props.rows.slice(0, shown.value))
const total = computed(() => (props.groupBy === 'none' ? props.rows.length : props.groups.length))

function select(r: TraceRow) {
  selected.value = r
  plan.value = null
  planState.value = 'idle'
}

async function loadPlan(r: TraceRow) {
  planState.value = 'loading'
  try {
    const p = await api.get<typeof plan.value>(
      `/api/plan?queryid=${encodeURIComponent(String(r.queryid))}&plan_id=${encodeURIComponent(String(r.plan_id))}`,
    )
    plan.value = p
    planState.value = p ? 'idle' : 'missing'
  } catch {
    planState.value = 'missing'
  }
}

function prettyPlan(p: { plan: string; format: string }): string {
  if (p.format === 'json') {
    try {
      return JSON.stringify(JSON.parse(p.plan), null, 2)
    } catch {
      return p.plan
    }
  }
  return p.plan
}

const groupLabel: Record<GroupKey, string> = {
  none: '',
  queryid: 'Statement',
  application_name: 'Application',
  user: 'User',
  pid: 'Session',
}

defineExpose({ clearSelection: () => (selected.value = null) })
</script>

<template>
  <div class="split" :class="{ open: selected }">
    <div class="grid-wrap">
      <!-- grouped -->
      <table v-if="groupBy !== 'none'" class="grid">
        <thead>
          <tr>
            <th>{{ groupLabel[groupBy] }}</th>
            <th class="r">Executions</th>
            <th class="r">Total (ms)</th>
            <th class="r">Average (ms)</th>
            <th class="r">Max (ms)</th>
            <th class="r">Rows</th>
            <th class="r">Errors</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="g in groups.slice(0, shown)" :key="g.key">
            <td class="stmt" :title="g.label">{{ g.label }}</td>
            <td class="r">{{ g.count }}</td>
            <td class="r">{{ formatMs(g.total_ms) }}</td>
            <td class="r">{{ formatMs(g.avg_ms) }}</td>
            <td class="r">{{ formatMs(g.max_ms) }}</td>
            <td class="r">{{ g.rows }}</td>
            <td class="r" :class="{ bad: g.errors }">{{ g.errors || '' }}</td>
          </tr>
        </tbody>
      </table>

      <!-- every execution -->
      <table v-else class="grid">
        <thead>
          <tr>
            <th v-for="c in columns" :key="c.id" :class="{ r: c.right }">{{ c.label }}</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="r in page"
            :key="r.seq"
            :class="{ err: isError(r), sel: selected?.seq === r.seq }"
            tabindex="0"
            @click="select(r)"
            @keydown.enter="select(r)"
          >
            <td v-for="c in columns" :key="c.id" :class="[{ r: c.right }, c.id === 'query' ? 'stmt' : '']">
              {{ c.cell(r, names) }}
            </td>
          </tr>
        </tbody>
      </table>
      <p v-if="!loading && !total" class="muted pad">{{ emptyText }}</p>
      <button v-if="total > shown" class="more" @click="shown += PAGE">Show {{ PAGE }} more</button>
      <slot name="after" />
    </div>

    <aside v-if="selected" class="detail card" aria-label="Execution details">
      <header>
        <h2>Execution {{ selected.seq }}</h2>
        <button class="link" @click="selected = null" aria-label="Close details">✕</button>
      </header>
      <dl>
        <dt>Started</dt><dd>{{ formatDateTime(selected.start_time) }}</dd>
        <dt>User / database</dt><dd>{{ userName(selected, names) }} @ {{ databaseName(selected, names) }}</dd>
        <dt>Application</dt><dd>{{ selected.application_name || '–' }} <small v-if="selected.client_addr">from {{ selected.client_addr }}</small></dd>
        <dt>Session</dt><dd>pid {{ selected.pid }}<span v-if="selected.xid"> · xid {{ selected.xid }}</span> · level {{ selected.nesting }}</dd>
        <dt>Duration</dt><dd>{{ formatMs(selected.exec_time_ms) }} ms <small>(planning {{ formatMs(selected.plan_time_ms) }} ms, CPU {{ formatMs(selected.cpu_user_ms + selected.cpu_sys_ms) }} ms)</small></dd>
        <dt>Rows</dt><dd>{{ selected.rows }}</dd>
        <dt>Buffers</dt><dd>{{ selected.shared_blks_hit }} hit · {{ selected.shared_blks_read }} read · {{ selected.shared_blks_dirtied }} dirtied · {{ selected.shared_blks_written }} written<span v-if="selected.temp_blks_written"> · temp {{ selected.temp_blks_read }}/{{ selected.temp_blks_written }}</span></dd>
        <dt>WAL</dt><dd>{{ selected.wal_records }} records · {{ formatBytes(selected.wal_bytes) }}</dd>
        <dt>Query ID</dt><dd>{{ selected.queryid }}</dd>
        <dt>Plan ID</dt><dd>{{ selected.plan_id }}</dd>
        <template v-if="isError(selected)"><dt>Error</dt><dd class="bad">SQLSTATE {{ selected.sqlstate }}</dd></template>
      </dl>
      <h3>Statement</h3>
      <pre class="sql">{{ selected.query }}</pre>
      <template v-if="selected.params">
        <h3>Parameters</h3>
        <pre class="sql">{{ selected.params }}</pre>
      </template>
      <p v-if="String(selected.queryid) !== '0'">
        <RouterLink :to="`/store/query/${selected.dbid}/${selected.queryid}`">Open in Query Store (history, plans, trend) →</RouterLink>
      </p>
      <h3>Plan</h3>
      <button v-if="!plan && planState !== 'loading'" @click="loadPlan(selected)" :disabled="String(selected.plan_id) === '0'">Load plan</button>
      <p v-if="planState === 'loading'" class="muted">Loading…</p>
      <p v-if="planState === 'missing'" class="muted">No stored plan for this statement. Plans are kept in a small buffer and may have been overwritten; the Query Store keeps the plans it archived.</p>
      <template v-if="plan">
        <p class="muted">{{ plan.reason }} · {{ formatDateTime(plan.ts) }}<span v-if="plan.has_actuals"> · with actual rows</span></p>
        <pre class="sql">{{ prettyPlan(plan) }}</pre>
      </template>
    </aside>
  </div>
</template>
