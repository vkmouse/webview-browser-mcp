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
mod tests {
    use super::*;
    use tokio::task::yield_now;

    /// 主迴圈收到的事件（假的）。
    type Posted = Arc<Mutex<Vec<(Value, String, Value)>>>;

    /// 假的主迴圈：`auto` 有值時，收到事件就當場用這個結果回覆；沒有就只記錄，由測試自己 `complete`。
    fn bridge(auto: Option<(&'static str, bool)>, alive: bool) -> (Arc<ToolBridge>, Posted) {
        bridge_with(false, auto, alive)
    }

    fn bridge_with(
        vision: bool,
        auto: Option<(&'static str, bool)>,
        alive: bool,
    ) -> (Arc<ToolBridge>, Posted) {
        let posted: Posted = Arc::new(Mutex::new(Vec::new()));
        let slot: Arc<Mutex<Option<Arc<ToolBridge>>>> = Arc::new(Mutex::new(None));
        let gw = {
            let posted = posted.clone();
            let slot = slot.clone();
            ToolBridge::new(vision, move |ev| {
                if !alive {
                    return false;
                }
                let UserEvent::ToolCall { rpc_id, name, args } = ev else {
                    panic!("bridge 只該送 ToolCall");
                };
                posted
                    .lock()
                    .unwrap()
                    .push((rpc_id.clone(), name, args));
                if let Some((text, is_error)) = auto {
                    let gw = slot.lock().unwrap().clone().expect("bridge not ready");
                    gw.complete(&rpc_id, text, is_error);
                }
                true
            })
        };
        *slot.lock().unwrap() = Some(gw.clone());
        (gw, posted)
    }

    fn params(name: &str, args: Value) -> Value {
        json!({ "name": name, "arguments": args })
    }

    fn text_of(resp: &Value) -> &str {
        resp["result"]["content"][0]["text"].as_str().unwrap()
    }

    fn pending_count(gw: &ToolBridge) -> usize {
        gw.pending.lock().unwrap().len()
    }

    #[test]
    fn handles_only_known_prefixed_tools() {
        assert!(handles(Some("browser_navigate")));
        assert!(handles(Some("browser_snapshot")));
        assert!(!handles(Some("navigate")), "沒有前綴不算");
        assert!(!handles(Some("browser_nope")));
        assert!(!handles(Some("browser_")));
        assert!(!handles(Some("Bash")));
        assert!(!handles(None));
    }

    #[test]
    fn every_registered_tool_is_advertised_with_the_prefix() {
        let defs = definitions(true);
        assert_eq!(defs.len(), tools::TOOLS.len());
        for (def, spec) in defs.iter().zip(tools::TOOLS) {
            assert_eq!(def["name"], format!("browser_{}", spec.name));
            assert_eq!(def["description"], spec.description);
            assert_eq!(def["inputSchema"]["type"], "object");
            assert!(handles(def["name"].as_str()));
        }
    }

    fn advertised_names(vision: bool) -> Vec<String> {
        definitions(vision)
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn vision_tools_are_hidden_unless_enabled() {
        let off = advertised_names(false);
        assert!(off.contains(&"browser_click".to_string()));
        assert!(!off.contains(&"browser_screenshot".to_string()));
        assert!(!off.contains(&"browser_click_at".to_string()));
        assert_eq!(off.len(), tools::TOOLS.iter().filter(|t| !t.vision).count());

        let on = advertised_names(true);
        assert!(on.contains(&"browser_screenshot".to_string()));
        assert!(on.contains(&"browser_click_at".to_string()));
        assert_eq!(on.len(), tools::TOOLS.len());
    }

    #[tokio::test]
    async fn calling_a_vision_tool_while_it_is_disabled_is_refused_before_the_main_loop() {
        let (gw, posted) = bridge(Some(("shot", false)), true);
        let resp = gw
            .call(&json!(1), &params("browser_screenshot", json!({})))
            .await;
        assert_eq!(resp["result"]["isError"], true);
        assert!(text_of(&resp).contains("WEBVIEW_BROWSER_VISION"), "{}", text_of(&resp));
        assert!(posted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_enabled_vision_tool_reaches_the_main_loop() {
        let (gw, posted) = bridge_with(true, Some(("ok", false)), true);
        gw.call(&json!(1), &params("browser_screenshot", json!({})))
            .await;
        assert_eq!(posted.lock().unwrap()[0].1, "screenshot");
    }

    #[tokio::test]
    async fn an_image_result_is_forwarded_as_mcp_image_content() {
        let (gw, _) = bridge_with(true, None, true);
        let call = {
            let gw = gw.clone();
            tokio::spawn(async move {
                gw.call(&json!(1), &params("browser_screenshot", json!({})))
                    .await
            })
        };
        for _ in 0..20 {
            yield_now().await;
        }
        gw.complete_image(&json!(1), "Screenshot 10x10", "image/jpeg", "QUJD");
        let resp = call.await.unwrap();

        let content = resp["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0], json!({ "type": "text", "text": "Screenshot 10x10" }));
        assert_eq!(
            content[1],
            json!({ "type": "image", "data": "QUJD", "mimeType": "image/jpeg" })
        );
        assert_eq!(resp["result"]["isError"], false);
    }

    #[tokio::test]
    async fn plain_results_carry_no_image_block() {
        let (gw, _) = bridge(Some(("hi", false)), true);
        let resp = gw
            .call(&json!(1), &params("browser_snapshot", json!({})))
            .await;
        assert_eq!(resp["result"]["content"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn call_returns_what_the_main_loop_answers() {
        let (gw, posted) = bridge(Some(("page text", false)), true);
        let resp = gw
            .call(
                &json!("req-7"),
                &params("browser_get_text", json!({ "ref": 3 })),
            )
            .await;

        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], "req-7");
        assert_eq!(text_of(&resp), "page text");
        assert_eq!(resp["result"]["isError"], false);

        // 丟給主迴圈的是去掉前綴的名稱，參數原樣帶過去。
        let posted = posted.lock().unwrap();
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].1, "get_text");
        assert_eq!(posted[0].2, json!({ "ref": 3 }));
        drop(posted);
        assert_eq!(pending_count(&gw), 0);
    }

    #[tokio::test]
    async fn call_passes_page_errors_through_as_errors() {
        let (gw, _) = bridge(Some(("no such element", true)), true);
        let resp = gw
            .call(&json!(1), &params("browser_click", json!({ "ref": 99 })))
            .await;
        assert_eq!(text_of(&resp), "no such element");
        assert_eq!(resp["result"]["isError"], true);
    }

    #[tokio::test]
    async fn missing_or_bad_arguments_become_an_empty_object() {
        let (gw, posted) = bridge(Some(("ok", false)), true);
        gw.call(&json!(1), &json!({ "name": "browser_snapshot" })).await;
        gw.call(
            &json!(2),
            &json!({ "name": "browser_snapshot", "arguments": "oops" }),
        )
        .await;
        let posted = posted.lock().unwrap();
        assert_eq!(posted[0].2, json!({}));
        assert_eq!(posted[1].2, json!({}));
    }

    #[tokio::test]
    async fn unknown_tool_is_an_error_and_never_reaches_the_main_loop() {
        let (gw, posted) = bridge(Some(("ok", false)), true);
        for name in ["browser_nope", "snapshot", ""] {
            let resp = gw.call(&json!(1), &params(name, json!({}))).await;
            assert_eq!(resp["result"]["isError"], true, "{name}");
            assert!(text_of(&resp).contains("未知"), "{name}: {}", text_of(&resp));
        }
        assert!(posted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn closed_window_is_reported_and_leaves_nothing_pending() {
        let (gw, _) = bridge(None, false);
        let resp = gw
            .call(&json!(1), &params("browser_snapshot", json!({})))
            .await;
        assert_eq!(resp["result"]["isError"], true);
        assert!(text_of(&resp).contains("視窗"), "{}", text_of(&resp));
        assert_eq!(pending_count(&gw), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_main_loop_ends_in_a_timeout_error() {
        // 主迴圈收了事件卻不回覆：時間是暫停的，逾時會自動快轉，不用真的等。
        let (gw, posted) = bridge(None, true);
        let resp = gw
            .call(&json!(1), &params("browser_snapshot", json!({})))
            .await;
        assert_eq!(resp["result"]["isError"], true);
        assert!(text_of(&resp).contains("逾時"), "{}", text_of(&resp));
        assert_eq!(posted.lock().unwrap().len(), 1);
        assert_eq!(pending_count(&gw), 0);

        // 逾時之後才來的結果要被忽略，不能影響下一個呼叫。
        let late_id = posted.lock().unwrap()[0].0.clone();
        gw.complete(&late_id, "too late", false);
        assert_eq!(pending_count(&gw), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_for_gets_its_longer_timeout() {
        let (gw, _) = bridge(None, true);
        let started = tokio::time::Instant::now();
        let resp = gw
            .call(
                &json!(1),
                &params("browser_wait_for", json!({ "timeout": 40 })),
            )
            .await;
        // wait_for 的引擎逾時 = 40 + 15 秒，bridge 再多等 RESULT_MARGIN_SECS。
        assert_eq!(started.elapsed(), Duration::from_secs(40 + 15 + RESULT_MARGIN_SECS));
        assert!(text_of(&resp).contains("逾時"));
    }

    #[tokio::test]
    async fn calls_take_turns_instead_of_running_together() {
        let (gw, posted) = bridge(None, true);
        let spawn_call = |id: u64| {
            let gw = gw.clone();
            tokio::spawn(async move {
                gw.call(&json!(id), &params("browser_snapshot", json!({})))
                    .await
            })
        };
        let a = spawn_call(1);
        let b = spawn_call(2);
        for _ in 0..20 {
            yield_now().await;
        }
        assert_eq!(posted.lock().unwrap().len(), 1, "第二個呼叫要等第一個結束");

        let first_id = posted.lock().unwrap()[0].0.clone();
        gw.complete(&first_id, "first", false);
        for _ in 0..20 {
            yield_now().await;
        }
        assert_eq!(posted.lock().unwrap().len(), 2, "第一個結束後輪到第二個");

        let second_id = posted.lock().unwrap()[1].0.clone();
        assert_ne!(first_id, second_id, "每個呼叫都有自己的編號");
        gw.complete(&second_id, "second", false);

        let mut texts = vec![
            text_of(&a.await.unwrap()).to_string(),
            text_of(&b.await.unwrap()).to_string(),
        ];
        texts.sort();
        assert_eq!(texts, vec!["first", "second"]);
    }

    #[test]
    fn complete_ignores_unknown_and_non_numeric_ids() {
        let (gw, _) = bridge(None, true);
        gw.complete(&json!(12345), "x", false);
        gw.complete(&json!("abc"), "x", false);
        gw.complete(&Value::Null, "x", false);
        assert_eq!(pending_count(&gw), 0);
    }
}
