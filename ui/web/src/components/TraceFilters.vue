<script setup lang="ts">
// The filter row of the live trace and the saved traces. The filters object is edited in place.
import { computed } from 'vue'
import { emptyFilters, type Filters } from '../lib/trace'

const props = defineProps<{ filters: Filters }>()

const cmdTypes = ['select', 'insert', 'update', 'delete', 'merge', 'utility']
const hasFilters = computed(() => JSON.stringify(props.filters) !== JSON.stringify(emptyFilters()))
function reset() {
  Object.assign(props.filters, emptyFilters())
}
</script>

<template>
  <div class="filters">
    <input v-model="filters.text" type="search" placeholder="Find in statements and parameters…" aria-label="Find" />
    <input v-model="filters.app" placeholder="Application" aria-label="Application filter" />
    <input v-model="filters.user" placeholder="User" aria-label="User filter" />
    <input v-model="filters.database" placeholder="Database" aria-label="Database filter" />
    <select v-model="filters.cmd" aria-label="Type filter">
      <option value="">Any type</option>
      <option v-for="c in cmdTypes" :key="c" :value="c">{{ c }}</option>
    </select>
    <label class="inline">≥ <input v-model.number="filters.minMs" type="number" min="0" step="1" class="narrow" aria-label="Minimum duration in ms" /> ms</label>
    <label class="check"><input v-model="filters.errorsOnly" type="checkbox" /> errors only</label>
    <label class="check"><input v-model="filters.topLevelOnly" type="checkbox" /> top level only</label>
    <button v-if="hasFilters" class="link" @click="reset">Reset filters</button>
  </div>
</template>
