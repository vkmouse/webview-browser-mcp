// 對應 Rust 端 domain/models.rs 的 StateSnapshot（欄位名稱與 serde 輸出一致）。

export type ActivityStatus = 'running' | 'ok' | 'error'

export interface AppInfo {
  name: string
  version: string
  /** WebView2 資料夾（登入狀態、cookie 存放處） */
  data_dir: string
}

export interface PageInfo {
  url: string
  title: string
}

export interface ActivityEntry {
  id: number
  tool: string
  summary: string
  status: ActivityStatus
  started_at_ms: number
  duration_ms: number | null
  message: string | null
}

export interface StateSnapshot {
  app: AppInfo
  page: PageInfo
  loading: boolean
  /** 瀏覽器能不能回上一頁（由 WebView2 自己的歷程判斷，跨網站也算） */
  can_go_back: boolean
  /** 使用者輸入的網址被拒絕（或載不起來）的原因；下一次載入開始時會清掉 */
  nav_error: string | null
  /** 最新的在最前面 */
  activity: ActivityEntry[]
}

/** Rust 推給面板的訊息 */
export interface BridgeMessage {
  type: 'state'
  data: StateSnapshot
}

/** 面板送給 Rust 的指令（對應 ui_bridge.rs 的 IpcCommand） */
export type BridgeCommand =
  | { cmd: 'get_state' }
  /** 前往網址；補協定與 http / https 白名單由 Rust 端處理，這裡不檢查 */
  | { cmd: 'navigate'; url: string }
  | { cmd: 'go_back' }
  | { cmd: 'reload' }
  | { cmd: 'set_collapsed'; collapsed: boolean }
