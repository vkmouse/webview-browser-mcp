//! 瀏覽器工具的執行設定。核心邏輯不直接讀取環境變數，方便用不同設定測試。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserSettings {
    /// 頁面變更工具預設是否附上 snapshot；單次呼叫可用 `snapshot` 覆寫。
    pub auto_snapshot: bool,
    /// 是否提供「截圖 + 座標點擊」這組選配工具（screenshot、click_at）。預設關：
    /// 工具清單不出現，也不能呼叫，避免多出來的 schema 佔 token。
    pub vision: bool,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        BrowserSettings {
            // 預設不附：避免每個動作都掃描整頁並增加逾時風險；需要時由呼叫端明確要求。
            auto_snapshot: false,
            vision: false,
        }
    }
}
