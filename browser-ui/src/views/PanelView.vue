<script setup lang="ts">
import { ref, watch } from 'vue'
import ActivityList from '../components/ActivityList.vue'
import Toolbar from '../components/Toolbar.vue'
import { useBridge } from '../composables/useBridge'
import { sendCommand } from '../core/bridge'
import type { StateSnapshot } from '../core/types'

const { state } = useBridge()

// 預設展開，重新開啟後不記住。immediate 讓面板一載入就把目前狀態告訴 Rust：
// 面板被重新整理（F5）時，Rust 才不會還停在上一次的折疊高度。
const collapsed = ref(false)
watch(collapsed, (value) => sendCommand({ cmd: 'set_collapsed', collapsed: value }), {
  immediate: true,
})

function hintTitle(state: StateSnapshot): string {
  return state.nav_error ?? `登入狀態與 cookie 存放在：${state.app.data_dir}`
}
</script>

<template>
  <main class="panel">
    <template v-if="state">
      <Toolbar
        :state="state"
        :collapsed="collapsed"
        @navigate="(url) => sendCommand({ cmd: 'navigate', url })"
        @go-back="sendCommand({ cmd: 'go_back' })"
        @reload="sendCommand({ cmd: 'reload' })"
        @toggle-collapse="collapsed = !collapsed"
      />
      <template v-if="!collapsed">
        <p class="hint" :class="{ error: !!state.nav_error }" :title="hintTitle(state)">
          <template v-if="state.nav_error">無法前往：{{ state.nav_error }}</template>
          <template v-else>
            <strong>{{ state.app.name }}</strong> v{{ state.app.version }} ·
            登入狀態與 cookie 存放在 {{ state.app.data_dir }}
          </template>
        </p>
        <ActivityList class="list" :entries="state.activity" />
      </template>
    </template>
    <p v-else class="waiting">等待程式回報狀態…</p>
  </main>
</template>

<style scoped>
.panel {
  display: flex;
  flex-direction: column;
  height: 100vh;
}

.list {
  flex: 1;
  min-height: 0;
}

.hint {
  flex: none;
  margin: 0;
  padding: 0 12px;
  height: 22px;
  line-height: 22px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  border-bottom: 1px solid var(--border-faint);
  color: var(--text-dim);
  font-size: 11px;
}

.hint.error {
  color: var(--error);
}

.waiting {
  margin: 0;
  padding: 10px 12px;
  color: var(--text-dim);
}
</style>
