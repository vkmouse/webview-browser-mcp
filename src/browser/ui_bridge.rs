//! Rust ↔ Vue 面板的橋：把狀態推給面板，並處理面板送來的指令。
//!
//! 這個 handler 只掛在 UI webview 上；瀏覽器 webview 載入的第三方網頁
//! 呼叫 `window.ipc` 只會進到 `page_runtime/ipc.rs`，碰不到這裡。
//!
//! 指令的解析（`parse_command`）與分派（`run_command`）不碰 wry，所以所有平台都編譯、
//! 都能測；只有真正掛在 WebView 上的部分（`push_to_ui`、`make_ipc_handler`）限 Windows / Linux。

use serde::{Deserialize, Serialize};
use serde_json::json;

#[cfg(any(windows, target_os = "linux"))]
use std::rc::Rc;
#[cfg(any(windows, target_os = "linux"))]
use wry::http::Request;
#[cfg(any(windows, target_os = "linux"))]
use wry::WebView;

use crate::browser::engine::service::BrowserService;

/// Vue 面板（UI webview）送來的指令。格式：`{ "cmd": "get_state" }`，有參數的把參數放在同一層，
/// 例如 `{ "cmd": "navigate", "url": "example.com" }`。
///
/// 這份清單就是面板能對瀏覽器下的全部指令：只有使用者在工具列上能做的事，
/// 沒有 eval、沒有任意腳本。
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcCommand {
    /// 要一份目前的完整狀態；回覆用 `type: "state"` 推回前端。
    GetState,
    /// 前往網址。網址由 Rust 端正規化並檢查白名單（只准 http / https），不信任前端。
    Navigate { url: String },
    /// 上一頁。
    GoBack,
    /// 重新整理。
    Reload,
    /// 面板折疊（只剩工具列）或展開；Rust 依此重新分配上下兩個 WebView 的大小。
    SetCollapsed { collapsed: bool },
}

/// 解析面板送來的一則訊息。格式不對或不認得的指令都回錯誤。
pub fn parse_command(body: &str) -> Result<IpcCommand, serde_json::Error> {
    serde_json::from_str(body)
}

/// 把指令交給瀏覽器服務執行。
///
/// 使用者從面板下的指令都不記入 AI 操作紀錄，也不會佔用 Claude 工具呼叫的位置。
pub fn run_command(svc: &BrowserService, cmd: IpcCommand) {
    match cmd {
        IpcCommand::GetState => svc.push_state(),
        IpcCommand::Navigate { url } => svc.user_navigate(&url),
        IpcCommand::GoBack => svc.user_go_back(),
        IpcCommand::Reload => svc.user_reload(),
        IpcCommand::SetCollapsed { collapsed } => svc.set_panel_collapsed(collapsed),
    }
}

/// 組出要在面板執行的 JS：呼叫 `window.__bridgeReceive(jsonString)`。
///
/// 做兩次 `serde_json::to_string`：先把 payload 序列化成 JSON，再把這串 JSON 序列化成
/// JS 字串字面值，引號、反斜線、換行等 escaping 全交給 serde，不手動 replace。
pub fn bridge_script<T: Serialize>(msg_type: &str, data: &T) -> Result<String, serde_json::Error> {
    let payload = json!({ "type": msg_type, "data": data });
    let json_str = serde_json::to_string(&payload)?;
    let js_literal = serde_json::to_string(&json_str)?;
    Ok(format!(
        "window.__bridgeReceive && window.__bridgeReceive({js_literal})"
    ))
}

#[cfg(any(windows, target_os = "linux"))]
pub fn push_to_ui<T: Serialize>(ui: &WebView, msg_type: &str, data: &T) {
    let script = match bridge_script(msg_type, data) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[ui] failed to build the {msg_type} message: {e}");
            return;
        }
    };
    if let Err(e) = ui.evaluate_script(&script) {
        eprintln!("[ui] evaluate_script failed: {e}");
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub fn make_ipc_handler(svc: Rc<BrowserService>) -> impl Fn(Request<String>) + 'static {
    move |request: Request<String>| {
        let body = request.body();
        match parse_command(body) {
            Ok(cmd) => run_command(&svc, cmd),
            Err(e) => eprintln!("[ipc] cannot parse message: {body} ({e})"),
        }
    }
}

#[cfg(test)]
mod tests;
