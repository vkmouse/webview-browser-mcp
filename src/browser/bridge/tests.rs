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
            posted.lock().unwrap().push((rpc_id.clone(), name, args));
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
    assert!(
        text_of(&resp).contains("WEBVIEW_BROWSER_VISION"),
        "{}",
        text_of(&resp)
    );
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
    assert_eq!(
        content[0],
        json!({ "type": "text", "text": "Screenshot 10x10" })
    );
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
    gw.call(&json!(1), &json!({ "name": "browser_snapshot" }))
        .await;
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
        assert!(
            text_of(&resp).contains("未知"),
            "{name}: {}",
            text_of(&resp)
        );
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
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(40 + 15 + RESULT_MARGIN_SECS)
    );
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
