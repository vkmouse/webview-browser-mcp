//! stdio MCP server：本機的 MCP client（例如 `claude` CLI）把這個程式當子行程啟動，
//! 只提供內建瀏覽器的 `browser_*` 工具。
//!
//! * 不綁 port、不做驗證（誰能啟動這個行程，誰就能操作瀏覽器）。
//! * 協定是一行一則 JSON-RPC（stdin 進、stdout 出）。**stdout 只能寫協定訊息**，
//!   所有 log 一律走 stderr（`log!` 本來就是 `eprintln!`）。
//! * stdin 關閉（client 結束）時，`serve` 返回，視窗跟著收工。

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::browser::bridge::{self, ToolBridge};
use crate::models::{is_request, rpc_error, ERR_INVALID_REQUEST, ERR_PARSE};

const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_INVALID_PARAMS: i64 = -32602;

/// client 沒帶 protocolVersion 時回的版本。
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// 一直讀 stdin 到 EOF；每個 request 各開一個 task 處理（瀏覽器那邊自己會排隊），
/// 回應統一交給單一 writer，避免兩則回應的字交錯寫到 stdout。
#[cfg_attr(not(windows), allow(dead_code))]
pub async fn serve(bridge: Arc<ToolBridge>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            if out.write_all(line.as_bytes()).await.is_err()
                || out.write_all(b"\n").await.is_err()
                || out.flush().await.is_err()
            {
                break;
            }
        }
    });

    log!("stdio 模式：等待 client 透過 stdin 送出 MCP 訊息（只提供 browser_* 工具）");

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                let msg: Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => {
                        let _ =
                            tx.send(rpc_error(&Value::Null, ERR_PARSE, "Parse error").to_string());
                        continue;
                    }
                };
                let bridge = bridge.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Some(resp) = handle(&bridge, msg).await {
                        let _ = tx.send(resp.to_string());
                    }
                });
            }
            Ok(None) => break,
            Err(e) => {
                log!("[stdio] 讀取 stdin 失敗：{e}");
                break;
            }
        }
    }

    log!("stdio 模式：stdin 已關閉，結束。");
    drop(tx);
    // 已排進佇列的回應給一點時間寫完；還在跑的工具呼叫不等了（client 已經走了）。
    let _ = tokio::time::timeout(Duration::from_secs(1), writer).await;
}

/// 處理一則訊息。request 回 `Some(response)`；notification（`notifications/initialized`、
/// `notifications/cancelled` 等）與 client 的 response 一律不回。
async fn handle(bridge: &ToolBridge, msg: Value) -> Option<Value> {
    if !msg.is_object() {
        return Some(rpc_error(
            &Value::Null,
            ERR_INVALID_REQUEST,
            "Invalid Request",
        ));
    }
    if !is_request(&msg) {
        return None;
    }
    let id = msg["id"].clone();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");

    Some(match method {
        "initialize" => {
            // 只有工具、沒有版本相依的功能，client 要哪個版本就回哪個。
            let version = msg["params"]["protocolVersion"]
                .as_str()
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "webview-browser-mcp",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            })
        }
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": bridge.definitions() }
        }),
        "tools/call" => {
            let params = &msg["params"];
            if bridge::handles(params["name"].as_str()) {
                bridge.call(&id, params).await
            } else {
                let name = params["name"].as_str().unwrap_or("");
                rpc_error(&id, ERR_INVALID_PARAMS, &format!("未知的工具：{name}"))
            }
        }
        other => rpc_error(&id, ERR_METHOD_NOT_FOUND, &format!("不支援的方法：{other}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 視窗不在的 bridge（`post` 回 false）：工具呼叫會得到「視窗已關閉」的錯誤結果。
    fn bridge(vision: bool) -> Arc<ToolBridge> {
        ToolBridge::new(vision, |_| false)
    }

    fn req(id: i64, method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    #[tokio::test]
    async fn initialize_echoes_protocol_version_and_advertises_tools_only() {
        let gw = bridge(false);
        let r = handle(
            &gw,
            req(1, "initialize", json!({ "protocolVersion": "2025-03-26" })),
        )
        .await
        .unwrap();
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        assert!(r["result"]["capabilities"].get("resources").is_none());
    }

    #[tokio::test]
    async fn initialize_without_version_uses_default() {
        let gw = bridge(false);
        let r = handle(&gw, req(1, "initialize", json!({}))).await.unwrap();
        assert_eq!(r["result"]["protocolVersion"], DEFAULT_PROTOCOL_VERSION);
    }

    #[tokio::test]
    async fn notifications_and_stray_responses_get_no_reply() {
        let gw = bridge(false);
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle(&gw, note).await.is_none());
        let stray = json!({ "jsonrpc": "2.0", "id": 9, "result": {} });
        assert!(handle(&gw, stray).await.is_none());
    }

    #[tokio::test]
    async fn ping_returns_empty_result() {
        let gw = bridge(false);
        let r = handle(&gw, req(2, "ping", json!({}))).await.unwrap();
        assert_eq!(r["result"], json!({}));
    }

    #[tokio::test]
    async fn tools_list_has_only_prefixed_browser_tools() {
        let gw = bridge(false);
        let r = handle(&gw, req(3, "tools/list", json!({}))).await.unwrap();
        let tools = r["result"]["tools"].as_array().unwrap();
        assert!(!tools.is_empty());
        assert!(tools
            .iter()
            .all(|t| t["name"].as_str().unwrap().starts_with("browser_")));
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"browser_navigate"));
        // 沒開 WEBVIEW_BROWSER_VISION 時不能出現截圖 / 座標點擊。
        assert!(!names.contains(&"browser_screenshot"));
    }

    #[tokio::test]
    async fn vision_tools_only_listed_when_enabled() {
        let gw = bridge(true);
        let r = handle(&gw, req(3, "tools/list", json!({}))).await.unwrap();
        let names: Vec<String> = r["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.iter().any(|n| n == "browser_screenshot"));
    }

    #[tokio::test]
    async fn unknown_tool_is_invalid_params() {
        let gw = bridge(false);
        let r = handle(
            &gw,
            req(
                4,
                "tools/call",
                json!({ "name": "no_such_tool", "arguments": {} }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(r["error"]["code"], ERR_INVALID_PARAMS);
    }

    #[tokio::test]
    async fn browser_call_reports_closed_window_as_tool_error() {
        let gw = bridge(false);
        let r = handle(
            &gw,
            req(
                5,
                "tools/call",
                json!({ "name": "browser_snapshot", "arguments": {} }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(r["id"], 5);
        assert_eq!(r["result"]["isError"], true);
    }

    #[tokio::test]
    async fn unknown_method_is_method_not_found() {
        let gw = bridge(false);
        let r = handle(&gw, req(6, "resources/list", json!({})))
            .await
            .unwrap();
        assert_eq!(r["error"]["code"], ERR_METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn batch_array_is_rejected() {
        let gw = bridge(false);
        let r = handle(&gw, json!([])).await.unwrap();
        assert_eq!(r["error"]["code"], ERR_INVALID_REQUEST);
    }
}
