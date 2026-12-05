import type { BridgeCommand, BridgeMessage } from './types'

/** 送指令給 Rust。在一般瀏覽器裡開發（沒有 window.ipc）時什麼都不做。 */
export function sendCommand(command: BridgeCommand): void {
  window.ipc?.postMessage(JSON.stringify(command))
}

/** 註冊接收 Rust 推送的 handler；回傳取消註冊的函式。 */
export function listen(handler: (message: BridgeMessage) => void): () => void {
  const receive = (json: string) => {
    try {
      handler(JSON.parse(json) as BridgeMessage)
    } catch (e) {
      console.error('[bridge] cannot parse message', e)
    }
  }
  window.__bridgeReceive = receive
  return () => {
    if (window.__bridgeReceive === receive) {
      window.__bridgeReceive = undefined
    }
  }
}
