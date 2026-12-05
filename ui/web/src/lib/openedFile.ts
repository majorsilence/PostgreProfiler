// A trace file opened in the browser (Saved traces → Open a file). It is only kept in memory.
import { shallowRef } from 'vue'
import type { TraceFile } from './traces'

export const openedFile = shallowRef<(TraceFile & { fileName: string }) | null>(null)
