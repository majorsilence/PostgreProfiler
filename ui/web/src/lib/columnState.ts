// The chosen trace columns, shared by the live trace and the saved traces and kept across reloads.
import { computed, ref, watch } from 'vue'
import { columns, defaultColumnIds } from './columns'

function load(): string[] {
  try {
    const saved = JSON.parse(localStorage.getItem('trace.columns') ?? 'null')
    if (Array.isArray(saved) && saved.every((s) => columns.some((c) => c.id === s))) return saved
  } catch {
    // fall through to the defaults
  }
  return defaultColumnIds()
}

export const columnIds = ref<string[]>(load())
watch(columnIds, (v) => {
  try {
    localStorage.setItem('trace.columns', JSON.stringify(v))
  } catch {
    // storage may be unavailable
  }
})
export const activeColumns = computed(() => columns.filter((c) => columnIds.value.includes(c.id)))
