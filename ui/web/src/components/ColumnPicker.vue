<script setup lang="ts">
import { ref } from 'vue'
import { columns, defaultColumnIds } from '../lib/columns'
import { columnIds } from '../lib/columnState'

const open = ref(false)
</script>

<template>
  <div class="dropdown">
    <button @click="open = !open" :aria-expanded="open">Columns ▾</button>
    <div v-if="open" class="menu card" @mouseleave="open = false">
      <label v-for="c in columns" :key="c.id" class="check">
        <input type="checkbox" :value="c.id" v-model="columnIds" /> {{ c.label }}
      </label>
      <button class="link" @click="columnIds = defaultColumnIds()">Defaults</button>
    </div>
  </div>
</template>
