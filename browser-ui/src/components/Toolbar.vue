<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import type { StateSnapshot } from '../core/types'

const props = defineProps<{ state: StateSnapshot; collapsed: boolean }>()
const emit = defineEmits<{
  navigate: [url: string]
  'go-back': []
  reload: []
  'toggle-collapse': []
}>()

const hasPage = computed(() => {
  const url = props.state.page.url
  return url !== '' && url !== 'about:blank'
})

/** 輸入框應該顯示的網址：還沒開過頁面就是空的。 */
const pageUrl = computed(() => (hasPage.value ? props.state.page.url : ''))

const input = ref<HTMLInputElement | null>(null)
const draft = ref(pageUrl.value)
/** 使用者在這個輸入框裡改過字、還沒送出。這時網址再怎麼變都不能蓋掉他打的字。 */
const dirty = ref(false)

// 頁面網址變了（包含 Claude 導航造成的）就同步到輸入框，但使用者正在輸入時不覆蓋。
watch(pageUrl, (url) => {
  if (!dirty.value) draft.value = url
})

function onInput() {
  dirty.value = true
}

function submit() {
  const url = draft.value.trim()
  if (url === '') return
  // 送出之後就不算「正在輸入」：Rust 開始載入後推來的網址會接手顯示。
  dirty.value = false
  emit('navigate', url)
}

/** 放棄還沒送出的輸入，回到目前頁面的網址。 */
function revert() {
  dirty.value = false
  draft.value = pageUrl.value
}

function onEscape() {
  revert()
  input.value?.blur()
}

function onBlur() {
  // 離開輸入框就放棄沒送出的字；網址有被拒絕時保留，讓使用者看著錯誤修改。
  if (dirty.value && !props.state.nav_error) revert()
}

const errorText = computed(() => props.state.nav_error)
</script>

<template>
  <header class="toolbar">
    <button
      class="icon-button"
      type="button"
      aria-label="上一頁"
      title="上一頁"
      :disabled="!state.can_go_back"
      @click="emit('go-back')"
    >
      <span aria-hidden="true">←</span>
    </button>

    <button
      class="icon-button"
      :class="{ loading: state.loading }"
      type="button"
      :aria-label="state.loading ? '重新整理（載入中）' : '重新整理'"
      :title="state.loading ? '載入中…，再按一次重新整理' : '重新整理'"
      :disabled="!hasPage"
      @click="emit('reload')"
    >
      <span class="reload-glyph" aria-hidden="true">↻</span>
    </button>

    <input
      ref="input"
      v-model="draft"
      class="address"
      :class="{ invalid: !!errorText }"
      type="text"
      spellcheck="false"
      autocomplete="off"
      aria-label="網址"
      :title="errorText ?? state.page.title"
      :placeholder="hasPage ? '' : '輸入網址後按 Enter，或等待 Claude 呼叫 browser_navigate'"
      @input="onInput"
      @focus="input?.select()"
      @blur="onBlur"
      @keydown.enter.prevent="submit"
      @keydown.esc.prevent="onEscape"
    />

    <button
      class="collapse-button"
      type="button"
      :aria-label="collapsed ? '展開操作紀錄' : '折疊操作紀錄'"
      :title="collapsed ? '展開操作紀錄' : '折疊操作紀錄'"
      @click="emit('toggle-collapse')"
    >
      <span aria-hidden="true">{{ collapsed ? '⌄' : '⌃' }}</span>
      {{ collapsed ? '展開' : '折疊' }}
    </button>
  </header>
</template>

<style scoped>
/* 高度要跟 Rust 端 domain/layout.rs 的 COLLAPSED_HEIGHT（折疊時面板的高度）一致。 */
.toolbar {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
  height: 40px;
  padding: 0 8px;
  border-bottom: 1px solid var(--border);
  background: var(--bg-raised);
}

button {
  flex: none;
  height: 28px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: transparent;
  color: var(--text-dim);
  font: inherit;
  cursor: pointer;
}

button:hover:not(:disabled) {
  border-color: var(--accent);
  color: var(--text);
}

button:focus-visible,
.address:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}

button:disabled {
  opacity: 0.4;
  cursor: default;
}

.icon-button {
  width: 28px;
  padding: 0;
  font-size: 15px;
  line-height: 1;
}

.icon-button.loading {
  border-color: var(--busy);
  color: var(--busy);
}

.icon-button.loading .reload-glyph {
  display: inline-block;
  animation: spin 0.9s linear infinite;
}

.collapse-button {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 0 8px;
}

.address {
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 0 10px;
  border: 1px solid var(--border);
  border-radius: 14px;
  background: var(--bg);
  color: var(--text);
  font: inherit;
}

.address::placeholder {
  color: var(--text-dim);
}

.address.invalid {
  border-color: var(--error);
}

@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
