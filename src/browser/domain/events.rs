use serde_json::Value;

/// 丟給視窗主迴圈處理的事件（WebView 只能在主執行緒操作）。
pub enum UserEvent {
    /// 有 client 呼叫了一個瀏覽器工具。
    ///
    /// `rpc_id` 是 `bridge` 發的內部呼叫編號（不是 client 的 JSON-RPC id，
    /// 不同 session 的 id 會撞），結果要用同一個編號交回去。
    /// `name` 已經去掉 `browser_` 前綴。
    ToolCall {
        rpc_id: Value,
        name: String,
        args: Value,
    },
    /// 頁面內 target=_blank / window.open 被攔截，改在同一個視窗開啟。
    OpenUrl(String),
    /// WebView2 的 DevTools 協定呼叫（截圖、座標點擊）有結果了。`id` 是工具呼叫的內部請求 id，
    /// `Ok` 是協定回的 JSON 字串。
    Cdp {
        id: u64,
        result: Result<String, String>,
    },
    /// 某個工具呼叫等太久。
    Timeout(u64),
    /// stdio 結束了（client 關閉 stdin、程式要結束），視窗主迴圈該收工。
    Shutdown,
}
