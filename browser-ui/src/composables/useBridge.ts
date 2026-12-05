import { onBeforeUnmount, onMounted, ref } from 'vue'
import { listen, sendCommand } from '../core/bridge'
import type { StateSnapshot } from '../core/types'

/**
 * 跟 Rust 端同步狀態。Rust 每次都推完整快照，這裡整份取代，不需要合併。
 * 掛載後主動要一次，避免 Rust 在面板載入完成前推的那一份被漏掉。
 */
export function useBridge() {
  const state = ref<StateSnapshot | null>(null)
  let stop: (() => void) | null = null

  onMounted(() => {
    stop = listen((message) => {
      if (message.type === 'state') {
        state.value = message.data
      }
    })
    sendCommand({ cmd: 'get_state' })
  })

  onBeforeUnmount(() => {
    stop?.()
    stop = null
  })

  return { state }
}
