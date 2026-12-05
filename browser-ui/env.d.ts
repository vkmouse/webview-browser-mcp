/// <reference types="vite/client" />

// `window.ipc` 由 wry 提供，面板用它送指令；`__bridgeReceive` 由 core/bridge.ts 設定，
// Rust 用它推狀態（參數是 JSON 字串）。
interface Window {
  ipc?: { postMessage(message: string): void }
  __bridgeReceive?: (json: string) => void
}
