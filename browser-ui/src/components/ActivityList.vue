<script setup lang="ts">
import type { ActivityEntry } from '../core/types'

defineProps<{ entries: ActivityEntry[] }>()

function formatDuration(ms: number | null): string {
  if (ms === null) return '執行中…'
  return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} s`
}
</script>

<template>
  <div class="activity">
    <p v-if="entries.length === 0" class="empty">還沒有 AI 的操作紀錄</p>
    <ul v-else>
      <li
        v-for="entry in entries"
        :key="entry.id"
        :class="entry.status"
        :title="entry.message ?? ''"
      >
        <span class="dot" />
        <span class="tool">{{ entry.tool }}</span>
        <span class="summary">{{ entry.summary }}</span>
        <span class="message">{{ entry.message }}</span>
        <span class="duration">{{ formatDuration(entry.duration_ms) }}</span>
      </li>
    </ul>
  </div>
</template>

<style scoped>
.activity {
  height: 100%;
  overflow-y: auto;
}

.empty {
  margin: 0;
  padding: 10px 12px;
  color: var(--text-dim);
}

ul {
  margin: 0;
  padding: 0;
  list-style: none;
}

li {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 24px;
  padding: 0 12px;
  border-bottom: 1px solid var(--border-faint);
}

.dot {
  flex: none;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--busy);
}

li.ok .dot {
  background: var(--ok);
}

li.error .dot {
  background: var(--error);
}

li.running .dot {
  animation: pulse 0.9s ease-in-out infinite;
}

.tool {
  flex: none;
  min-width: 74px;
  font-family: var(--mono);
  color: var(--accent);
}

.summary {
  flex: none;
  max-width: 34%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.message {
  min-width: 0;
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-dim);
}

li.error .message {
  color: var(--error);
}

.duration {
  flex: none;
  color: var(--text-dim);
  font-variant-numeric: tabular-nums;
}

@keyframes pulse {
  50% {
    opacity: 0.25;
  }
}
</style>
