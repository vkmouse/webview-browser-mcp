//! 瀏覽器工具在 stdio 這端的入口：stdio（tokio 執行緒）↔ 視窗主迴圈。
//!
//! 瀏覽器只能在視窗的主執行緒操作，而 MCP 的請求跑在 tokio 的執行緒上，所以這裡做兩件事：
//!
//! 1. `call`：發一個內部呼叫編號，把 `UserEvent::ToolCall` 丟給主迴圈，等 `complete` 把結果交回來。
//!    不用 client 的 JSON-RPC id，因為 id 是 client 自己編的，可能重複。
//!    `handles` 認得哪些 `tools/call` 是瀏覽器工具（有 `browser_` 前綴、而且註冊表裡有）。
//! 2. 同一時間只讓一個工具呼叫進瀏覽器（排隊）：只有一個視窗、一個頁面，
//!    兩個呼叫同時操作會讓 snapshot 的 ref 和換頁狀態互相踩到。
//!
//! 這個檔案不碰 wry / tao，所以非 Windows 平台也能跑測試；`post` 是怎麼把事件送進主迴圈的，
//! 由 `window.rs` 在建立 bridge 時提供。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::browser::domain::events::UserEvent;
use crate::browser::tools;

/// 對外工具名稱的前綴，例如 `browser_navigate`。
pub const TOOL_PREFIX: &str = "browser_";

/// 引擎自己有逾時（`tools.rs` 的 `timeout_secs`）並且一定會回覆；這裡再多等這麼久，
/// 只是在主迴圈卡死 / 沒有回覆時讓 stdio 這端不要永遠等下去。
const RESULT_MARGIN_SECS: u64 = 20;

/// 工具結果附帶的圖片（截圖）。`data` 是 base64。
struct Image {
    mime: String,
    data: String,
}

struct Outcome {
    text: String,
    is_error: bool,
    image: Option<Image>,
}

pub struct ToolBridge {
    /// 是否提供截圖 / 座標點擊這組選配工具（`--vision` 或 `WEBVIEW_BROWSER_VISION=1`）。
    vision: bool,
    /// 把事件丟進視窗主迴圈；回 false 代表主迴圈已經不在了（視窗關掉 / 程式在結束）。
    post: Box<dyn Fn(UserEvent) -> bool + Send + Sync>,
    next_id: AtomicU64,
    /// 內部呼叫編號 -> 等結果的 `call`
    pending: Mutex<HashMap<u64, oneshot::Sender<Outcome>>>,
    /// 一次只讓一個呼叫進瀏覽器。
    turn: tokio::sync::Mutex<()>,
}

impl ToolBridge {
    pub fn new(
        vision: bool,
        post: impl Fn(UserEvent) -> bool + Send + Sync + 'static,
    ) -> Arc<ToolBridge> {
        Arc::new(ToolBridge {
            vision,
            post: Box::new(post),
            next_id: AtomicU64::new(0),
            pending: Mutex::new(HashMap::new()),
            turn: tokio::sync::Mutex::new(()),
        })
    }

    /// 處理一個 `browser_*` 的 `tools/call`，回傳完整的 JSON-RPC response。
    pub async fn call(&self, id: &Value, params: &Value) -> Value {
        let full_name = params["name"].as_str().unwrap_or("").to_string();
        let started = Instant::now();
        let result = self.run(&full_name, params).await;
        let (text, is_error, image) = match result {
            Ok(o) => (o.text, o.is_error, o.image),
            Err(e) => (e, true, None),
        };
        // 只記工具名稱，不記參數（type_text 的內容可能是密碼）。
        log!(
            "[browser] {full_name} → {}（{} ms）",
            if is_error { "失敗" } else { "ok" },
            started.elapsed().as_millis()
        );
        // MCP 的工具結果可以同時帶文字與圖片：圖片是 base64，type 為 "image"。
        let mut content = vec![json!({ "type": "text", "text": text })];
        if let Some(img) = image {
            content.push(json!({ "type": "image", "data": img.data, "mimeType": img.mime }));
        }
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": content,
                "isError": is_error
            }
        })
    }

    /// 目前提供的瀏覽器工具定義（`tools/list` 直接用這份）。
    pub fn definitions(&self) -> Vec<Value> {
        definitions(self.vision)
    }

    async fn run(&self, full_name: &str, params: &Value) -> Result<Outcome, String> {
        let name = full_name
            .strip_prefix(TOOL_PREFIX)
            .ok_or_else(|| format!("未知的工具：{full_name}"))?;
        let spec = tools::find(name).ok_or_else(|| format!("未知的瀏覽器工具：{full_name}"))?;
        if spec.vision && !self.vision {
            return Err(format!(
                "{full_name} 沒有開啟。截圖與座標點擊是選配功能，要用 --vision 旗標或環境變數 WEBVIEW_BROWSER_VISION=1 啟動才會提供。"
            ));
        }
        let args = match params.get("arguments") {
            Some(v) if v.is_object() => v.clone(),
            _ => json!({}),
        };
        let limit = Duration::from_secs((spec.timeout_secs)(&args) + RESULT_MARGIN_SECS);

        // 排隊：前一個呼叫結束（或逾時）才輪到這個。逾時從輪到才開始算。
        let _turn = self.turn.lock().await;

        let call_id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(call_id, tx);

        let event = UserEvent::ToolCall {
            rpc_id: Value::from(call_id),
            name: name.to_string(),
            args,
        };
        if !(self.post)(event) {
            self.pending.lock().unwrap().remove(&call_id);
            return Err("瀏覽器視窗已經關閉，無法執行瀏覽器工具。".to_string());
        }

        match tokio::time::timeout(limit, rx).await {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(_)) => Err("瀏覽器沒有回覆就結束了。".to_string()),
            Err(_) => {
                self.pending.lock().unwrap().remove(&call_id);
                Err(format!(
                    "等待瀏覽器回覆逾時（{} 秒）。瀏覽器視窗可能卡住了。",
                    limit.as_secs()
                ))
            }
        }
    }

    /// 主迴圈把一個工具呼叫的結果交回來（由 `WryHost::respond` 呼叫）。
    /// 編號不認得（已經逾時被移除、或不是 bridge 發的）就直接忽略。
    pub fn complete(&self, rpc_id: &Value, text: &str, is_error: bool) {
        let Some(id) = rpc_id.as_u64() else {
            return;
        };
        let tx = self.pending.lock().unwrap().remove(&id);
        if let Some(tx) = tx {
            let _ = tx.send(Outcome {
                text: text.to_string(),
                is_error,
                image: None,
            });
        }
    }

    /// 同 `complete`，但結果附一張圖片（`data` 是 base64）。
    pub fn complete_image(&self, rpc_id: &Value, text: &str, mime: &str, data: &str) {
        let Some(id) = rpc_id.as_u64() else {
            return;
        };
        let tx = self.pending.lock().unwrap().remove(&id);
        if let Some(tx) = tx {
            let _ = tx.send(Outcome {
                text: text.to_string(),
                is_error: false,
                image: Some(Image {
                    mime: mime.to_string(),
                    data: data.to_string(),
                }),
            });
        }
    }
}

/// 這個工具名稱是不是瀏覽器工具（有 `browser_` 前綴、而且註冊表裡有）。
pub fn handles(name: Option<&str>) -> bool {
    name.and_then(|n| n.strip_prefix(TOOL_PREFIX))
        .map(|n| tools::find(n).is_some())
        .unwrap_or(false)
}

fn definitions(vision: bool) -> Vec<Value> {
    tools::TOOLS
        .iter()
        .filter(|t| vision || !t.vision)
        .map(|t| {
            json!({
                "name": format!("{TOOL_PREFIX}{}", t.name),
                "description": t.description,
                "inputSchema": (t.schema)(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
