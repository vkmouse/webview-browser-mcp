use serde::Serialize;

/// 顯示在 UI 面板上的程式資訊。
#[derive(Debug, Clone, Serialize)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    /// WebView2 資料夾（登入狀態、cookie 存放處）。
    pub data_dir: String,
}

/// 瀏覽器目前顯示的頁面。
#[derive(Debug, Clone, Default, Serialize)]
pub struct PageInfo {
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityStatus {
    Running,
    Ok,
    Error,
}

/// AI 的一次工具呼叫紀錄。
#[derive(Debug, Clone, Serialize)]
pub struct ActivityEntry {
    pub id: u64,
    pub tool: String,
    /// 參數摘要（不含輸入的文字內容，避免把密碼之類的東西顯示出來）。
    pub summary: String,
    pub status: ActivityStatus,
    pub started_at_ms: u64,
    pub duration_ms: Option<u64>,
    pub message: Option<String>,
}

/// 推給前端的完整狀態。前端每次收到都整份取代，不需要自己合併。
#[derive(Debug, Clone, Serialize)]
pub struct StateSnapshot {
    pub app: AppInfo,
    pub page: PageInfo,
    pub loading: bool,
    /// 瀏覽器能不能回上一頁（用 WebView2 自己的歷程判斷，跨網站也算）。
    /// 這個值要問 WebView 才知道，所以由 `BrowserService` 在推送前填入；
    /// `BrowserCore::state` 只給預設的 `false`。
    pub can_go_back: bool,
    /// 使用者在工具列輸入的網址被拒絕（或載不起來）的原因。下一次載入開始時清掉。
    pub nav_error: Option<String>,
    /// 最新的在最前面。
    pub activity: Vec<ActivityEntry>,
}
