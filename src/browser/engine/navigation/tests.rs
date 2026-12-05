use super::*;
use crate::browser::domain::models::ActivityStatus;
use crate::browser::domain::text::MAX_RESULT_CHARS;
use serde_json::json;

fn rpc(n: i64) -> Value {
    json!(n)
}

/// 原有的測試都在檢查「沒有附 snapshot」時的行為，所以用關掉自動 snapshot 的核心。
fn core_without_auto_snapshot() -> BrowserCore {
    BrowserCore::new(BrowserSettings {
        auto_snapshot: false,
        ..BrowserSettings::default()
    })
}

/// 自動 snapshot 開的核心（伺服器預設是關，所以要明確打開）。
fn core_with_auto_snapshot() -> BrowserCore {
    BrowserCore::new(BrowserSettings {
        auto_snapshot: true,
        ..BrowserSettings::default()
    })
}

fn app() -> AppInfo {
    AppInfo {
        name: "test".into(),
        version: "0".into(),
        data_dir: String::new(),
    }
}

fn responses(actions: &[Action]) -> Vec<(Value, String, bool)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Respond {
                rpc_id,
                text,
                is_error,
            } => Some((rpc_id.clone(), text.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

fn evals(actions: &[Action]) -> Vec<(u64, String)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Eval { id, js } => Some((*id, js.clone())),
            _ => None,
        })
        .collect()
}

fn loads(actions: &[Action]) -> Vec<(Option<u64>, String)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::LoadUrl { id, url } => Some((*id, url.clone())),
            _ => None,
        })
        .collect()
}

fn timers(actions: &[Action]) -> Vec<(u64, u64)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::StartTimer { id, secs } => Some((*id, *secs)),
            _ => None,
        })
        .collect()
}

/// 開一個頁面並等它載入完成（用掉一個內部請求 id，rpc id 固定給 1000）。
fn open_page(core: &mut BrowserCore, url: &str) {
    core.handle_tool_call(rpc(1000), "navigate", &json!({ "url": url }));
    core.on_load_started(url);
    core.on_load_finished(url);
}

fn loaded(url: &str) -> String {
    format!("Loaded {url}. Call snapshot to see the page.")
}

#[test]
fn unknown_tool_is_rejected_without_being_registered() {
    let mut core = core_without_auto_snapshot();
    let actions = core.handle_tool_call(rpc(7), "nope", &json!({}));
    assert_eq!(
        actions,
        vec![Action::Respond {
            rpc_id: rpc(7),
            text: "unknown tool: nope".into(),
            is_error: true
        }]
    );
    // 沒有佔用內部 id：下一個正常呼叫仍是 id 1，也沒有留下活動紀錄。
    assert!(core.state(app()).activity.is_empty());
    let next = core.handle_tool_call(rpc(8), "navigate", &json!({ "url": "a.com" }));
    assert_eq!(timers(&next), vec![(1, tools::DEFAULT_TIMEOUT_SECS)]);
}

#[test]
fn every_call_starts_a_timer_with_the_registry_timeout() {
    let mut core = core_without_auto_snapshot();
    let a = core.handle_tool_call(rpc(1), "wait_for", &json!({ "timeout": 20 }));
    assert_eq!(timers(&a), vec![(1, 35)]);
    let b = core.handle_tool_call(rpc(2), "get_text", &json!({}));
    assert_eq!(timers(&b), vec![(2, tools::DEFAULT_TIMEOUT_SECS)]);
}

#[test]
fn script_tool_on_a_blank_page_fails_without_touching_the_webview() {
    let mut core = core_without_auto_snapshot();
    let actions = core.handle_tool_call(rpc(5), "snapshot", &json!({}));
    assert_eq!(
        responses(&actions),
        vec![(
            rpc(5),
            "No page is open yet. Call navigate first.".into(),
            true
        )]
    );
    assert!(evals(&actions).is_empty());
}

#[test]
fn navigate_normalizes_the_url_and_starts_loading() {
    let mut core = core_without_auto_snapshot();
    let actions = core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "example.com" }));
    assert_eq!(
        loads(&actions),
        vec![(Some(1), "https://example.com".into())]
    );
    assert!(responses(&actions).is_empty(), "結果要等載入完成才回報");
    assert!(core.loading);
    assert_eq!(core.nav_waiting, Some(1));
}

#[test]
fn navigate_rejects_unsupported_schemes_immediately() {
    let mut core = core_without_auto_snapshot();
    let actions = core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "file:///c:/x" }));
    assert_eq!(
        responses(&actions),
        vec![(
            rpc(1),
            "only http:// and https:// URLs are allowed".into(),
            true
        )]
    );
    assert!(loads(&actions).is_empty());
    assert!(!core.loading);
    assert_eq!(core.nav_waiting, None);
}

#[test]
fn navigate_without_url_is_an_error() {
    let mut core = core_without_auto_snapshot();
    let actions = core.handle_tool_call(rpc(1), "navigate", &json!({}));
    assert_eq!(
        responses(&actions),
        vec![(rpc(1), "url is required".into(), true)]
    );
}

#[test]
fn navigate_is_answered_when_the_page_finishes_loading() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "example.com" }));
    core.on_load_started("https://example.com/");
    let actions = core.on_load_finished("https://example.com/");
    assert_eq!(
        responses(&actions),
        vec![(rpc(1), loaded("https://example.com/"), false)]
    );
    assert!(!core.loading);
    assert_eq!(core.nav_waiting, None);
    assert_eq!(core.page.url, "https://example.com/");
}

#[test]
fn load_finished_without_a_waiting_call_only_refreshes_the_ui() {
    let mut core = core_without_auto_snapshot();
    let actions = core.on_load_finished("https://example.com/");
    assert_eq!(actions, vec![Action::PushState]);
}

#[test]
fn page_info_follows_load_events_and_runtime_reports() {
    let mut core = core_without_auto_snapshot();
    core.set_page("https://a.com/", "Title A");
    assert_eq!(core.page.title, "Title A");
    core.on_load_started("https://b.com/");
    assert_eq!(core.page.url, "https://b.com/");
    assert_eq!(core.page.title, "", "換頁開始時舊標題要清掉");
    assert!(core.loading);
    assert_eq!(
        core.set_page("https://b.com/", "Title B"),
        vec![Action::PushState]
    );
}

#[test]
fn reload_is_a_navigation_that_waits_for_the_load() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    let actions = core.handle_tool_call(rpc(9), "reload", &json!({}));
    assert!(actions.contains(&Action::Reload { id: Some(2) }));
    assert!(core.loading);
    let done = core.on_load_finished("https://a.com/");
    assert_eq!(
        responses(&done),
        vec![(rpc(9), loaded("https://a.com/"), false)]
    );
}

#[test]
fn script_runs_immediately_when_the_page_is_idle() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    let actions = core.handle_tool_call(rpc(5), "click", &json!({ "ref": 3 }));
    assert_eq!(
        evals(&actions),
        vec![(
            2,
            r#"window.__mcp&&window.__mcp.run(2,"click",{"ref":3});"#.into()
        )]
    );
    assert!(responses(&actions).is_empty());
}

#[test]
fn script_arguments_are_embedded_as_valid_json() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    let tricky = "引號\" 反斜線\\ 換行\n </script>";
    let actions = core.handle_tool_call(rpc(5), "type_text", &json!({ "ref": 1, "text": tricky }));
    let (_, js) = &evals(&actions)[0];
    let args = js
        .strip_prefix(r#"window.__mcp&&window.__mcp.run(2,"type_text","#)
        .and_then(|s| s.strip_suffix(");"))
        .expect("unexpected js shape");
    let parsed: Value = serde_json::from_str(args).expect("args must be valid JSON");
    assert_eq!(parsed["text"], tricky);
}

#[test]
fn script_is_deferred_while_loading_and_runs_after_the_load() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/"); // id 1
    core.handle_tool_call(rpc(20), "navigate", &json!({ "url": "https://b.com/" })); // id 2
    let queued = core.handle_tool_call(rpc(21), "click", &json!({ "ref": 1 })); // id 3
    assert!(evals(&queued).is_empty(), "載入中不能執行腳本");
    assert!(responses(&queued).is_empty());

    let done = core.on_load_finished("https://b.com/");
    assert_eq!(
        responses(&done),
        vec![(rpc(20), loaded("https://b.com/"), false)]
    );
    let ran = evals(&done);
    assert_eq!(ran.len(), 1);
    assert_eq!(ran[0].0, 3);
    // 順序：先回報換頁結果，再執行排隊的腳本。
    let respond_pos = done
        .iter()
        .position(|a| matches!(a, Action::Respond { .. }))
        .unwrap();
    let eval_pos = done
        .iter()
        .position(|a| matches!(a, Action::Eval { .. }))
        .unwrap();
    assert!(respond_pos < eval_pos);
}

#[test]
fn deferred_scripts_run_in_the_order_they_arrived() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/"); // id 1
    core.handle_tool_call(rpc(20), "navigate", &json!({ "url": "https://b.com/" })); // id 2
    core.handle_tool_call(rpc(21), "click", &json!({ "ref": 1 })); // id 3
    core.handle_tool_call(rpc(22), "scroll", &json!({})); // id 4
    let done = core.on_load_finished("https://b.com/");
    assert_eq!(
        evals(&done).iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![3, 4]
    );
}

#[test]
fn script_result_completes_the_call_exactly_once() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(50), "snapshot", &json!({})); // id 2

    let first = core.on_script_result(2, "page text", false);
    assert_eq!(
        first,
        vec![
            Action::Respond {
                rpc_id: rpc(50),
                text: "page text".into(),
                is_error: false
            },
            Action::PushState,
        ]
    );
    assert!(core.on_script_result(2, "again", false).is_empty());
    assert!(core.on_timeout(2).is_empty(), "完成後才到的逾時要被忽略");
}

#[test]
fn script_errors_are_reported_as_errors() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(50), "click", &json!({ "ref": 9 }));
    let actions = core.on_script_result(2, "ref 9 is not valid any more.", true);
    assert_eq!(
        responses(&actions),
        vec![(rpc(50), "ref 9 is not valid any more.".into(), true)]
    );
}

#[test]
fn concurrent_calls_are_answered_to_the_right_rpc_ids() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(70), "get_text", &json!({})); // id 2
    core.handle_tool_call(rpc(71), "snapshot", &json!({})); // id 3
    let b = core.on_script_result(3, "B", false);
    let a = core.on_script_result(2, "A", false);
    assert_eq!(responses(&b), vec![(rpc(71), "B".into(), false)]);
    assert_eq!(responses(&a), vec![(rpc(70), "A".into(), false)]);
}

#[test]
fn huge_results_are_truncated() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(50), "snapshot", &json!({}));
    let big = "x".repeat(MAX_RESULT_CHARS + 500);
    let actions = core.on_script_result(2, &big, false);
    let (_, text, _) = &responses(&actions)[0];
    assert!(text.ends_with("… [truncated]"));
    assert!(text.chars().count() < big.chars().count());
}

#[test]
fn go_back_is_answered_only_after_the_page_has_loaded() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    let start = core.handle_tool_call(rpc(60), "go_back", &json!({})); // id 2
    assert_eq!(evals(&start).len(), 1);
    assert_eq!(core.nav_waiting, Some(2));

    // 腳本回「正在換頁」的暗號：不能當成結果回報。
    let ack = core.on_script_result(2, NAV_ACK, false);
    assert!(responses(&ack).is_empty());
    assert_eq!(core.nav_waiting, Some(2));

    core.on_load_started("https://prev.com/");
    let done = core.on_load_finished("https://prev.com/");
    assert_eq!(
        responses(&done),
        vec![(rpc(60), loaded("https://prev.com/"), false)]
    );
}

#[test]
fn go_back_that_fails_in_the_page_is_reported_as_an_error() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(60), "go_back", &json!({}));
    let actions = core.on_script_result(2, "No earlier page.", true);
    assert_eq!(
        responses(&actions),
        vec![(rpc(60), "No earlier page.".into(), true)]
    );
    assert_eq!(core.nav_waiting, None);
}

#[test]
fn nav_ack_from_a_tool_that_is_not_waiting_is_just_a_result() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(50), "snapshot", &json!({}));
    let actions = core.on_script_result(2, NAV_ACK, false);
    assert_eq!(responses(&actions).len(), 1);
}

#[test]
fn a_new_navigation_interrupts_the_one_still_loading() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" })); // id 1
    let second = core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
    assert_eq!(
        responses(&second),
        vec![(rpc(1), "Interrupted by a newer navigation.".into(), true)]
    );
    assert_eq!(core.nav_waiting, Some(2));

    let done = core.on_load_finished("https://b.com/");
    assert_eq!(
        responses(&done),
        vec![(rpc(2), loaded("https://b.com/"), false)]
    );
}

#[test]
fn a_new_navigation_fails_the_scripts_that_were_queued() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
    core.handle_tool_call(rpc(3), "click", &json!({ "ref": 1 })); // id 3, 排隊
    core.handle_tool_call(rpc(4), "scroll", &json!({})); // id 4, 排隊
    let actions = core.handle_tool_call(rpc(5), "navigate", &json!({ "url": "https://c.com/" })); // id 5
    assert_eq!(
        responses(&actions),
        vec![
            (rpc(2), "Interrupted by a newer navigation.".into(), true),
            (
                rpc(3),
                "The page changed before this command could run.".into(),
                true
            ),
            (
                rpc(4),
                "The page changed before this command could run.".into(),
                true
            ),
        ]
    );
    // 被取消的腳本之後不會再被執行。
    let done = core.on_load_finished("https://c.com/");
    assert!(evals(&done).is_empty());
    assert_eq!(
        responses(&done),
        vec![(rpc(5), loaded("https://c.com/"), false)]
    );
}

#[test]
fn go_back_interrupts_a_navigation_that_is_waiting() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(2), "reload", &json!({})); // id 2, 等載入
    core.on_load_finished("https://a.com/"); // 讓 reload 結束，頁面閒置
    core.handle_tool_call(rpc(3), "navigate", &json!({ "url": "https://b.com/" })); // id 3
    core.on_load_finished("https://b.com/");
    // 第一個 go_back 還在等載入，第二個會取代它。
    core.handle_tool_call(rpc(4), "go_back", &json!({})); // id 4
    let second = core.handle_tool_call(rpc(5), "go_back", &json!({})); // id 5
    assert_eq!(
        responses(&second),
        vec![(rpc(4), "Interrupted by a newer navigation.".into(), true)]
    );
    assert_eq!(core.nav_waiting, Some(5));
}

#[test]
fn timeout_while_a_navigation_never_finishes() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
    let actions = core.on_timeout(1);
    assert_eq!(
            responses(&actions),
            vec![(
                rpc(1),
                "The page did not finish loading within the time limit. It may still be usable: try snapshot.".into(),
                true
            )]
        );
    assert!(!core.loading, "逾時後不能一直卡在載入中");
    assert_eq!(core.nav_waiting, None);
}

#[test]
fn timeout_of_a_queued_script() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
    core.handle_tool_call(rpc(3), "click", &json!({ "ref": 1 })); // id 3, 排隊
    let actions = core.on_timeout(3);
    assert_eq!(
        responses(&actions),
        vec![(
            rpc(3),
            "The page was still loading when the time limit ran out. Try the command again.".into(),
            true
        )]
    );
    assert!(!core.loading);
}

#[test]
fn timeout_of_a_script_the_page_never_answered() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(50), "snapshot", &json!({})); // id 2
    let actions = core.on_timeout(2);
    assert_eq!(
            responses(&actions),
            vec![(
                rpc(50),
                "No response from the page within the time limit (it may have failed to load, or it blocks scripts).".into(),
                true
            )]
        );
    // 逾時之後網頁才回結果：不能重複回報。
    assert!(core.on_script_result(2, "late", false).is_empty());
}

#[test]
fn timeout_of_a_script_on_a_page_whose_runtime_never_started_says_so() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.set_runtime_missing(true);
    core.handle_tool_call(rpc(50), "snapshot", &json!({})); // id 2
    let actions = core.on_timeout(2);
    assert_eq!(
        responses(&actions),
        vec![(rpc(50), RUNTIME_MISSING_MSG.into(), true)]
    );
}

#[test]
fn timeout_keeps_the_generic_message_once_the_runtime_has_started() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.set_runtime_missing(true);
    core.set_runtime_missing(false); // runtime.js 回報啟動了
    core.handle_tool_call(rpc(50), "snapshot", &json!({})); // id 2
    let actions = core.on_timeout(2);
    let (_, text, is_error) = &responses(&actions)[0];
    assert!(*is_error);
    assert!(text.starts_with("No response from the page"), "{text}");
}

#[test]
fn runtime_missing_does_not_change_the_messages_of_other_timeouts() {
    // 載入逾時等其他分支有自己的說明，不能被「runtime 沒啟動」蓋掉。
    let mut core = core_without_auto_snapshot();
    core.set_runtime_missing(true);
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
    let actions = core.on_timeout(1);
    let (_, text, _) = &responses(&actions)[0];
    assert!(text.contains("did not finish loading"), "{text}");
}

#[test]
fn timeout_of_a_finished_call_is_ignored() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
    core.on_load_finished("https://a.com/");
    assert!(core.on_timeout(1).is_empty());
}

#[test]
fn timeout_of_a_stuck_navigation_releases_the_queued_scripts() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
    core.handle_tool_call(rpc(3), "click", &json!({ "ref": 1 })); // id 3, 排隊
    core.handle_tool_call(rpc(4), "scroll", &json!({})); // id 4, 排隊
    let actions = core.on_timeout(2);
    assert_eq!(responses(&actions).len(), 1);
    assert_eq!(
        evals(&actions)
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        vec![3, 4]
    );
}

#[test]
fn navigation_that_cannot_start_is_reported_and_stops_loading() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
    let actions = core.navigation_failed(Some(1), "webview gone");
    assert_eq!(
        responses(&actions),
        vec![(rpc(1), "webview gone".into(), true)]
    );
    assert!(!core.loading);
    assert_eq!(core.nav_waiting, None);
    assert!(actions.contains(&Action::PushState));
}

#[test]
fn script_that_cannot_run_is_reported() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(50), "snapshot", &json!({}));
    let actions = core.eval_failed(2, "browser webview not ready");
    assert_eq!(
        responses(&actions),
        vec![(rpc(50), "browser webview not ready".into(), true)]
    );
}

#[test]
fn go_back_that_cannot_run_is_not_left_waiting() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(60), "go_back", &json!({})); // id 2
    assert_eq!(core.nav_waiting, Some(2));
    core.eval_failed(2, "boom");
    assert_eq!(core.nav_waiting, None);
}

#[test]
fn popup_opens_in_the_same_window_without_a_tool_call() {
    let mut core = core_without_auto_snapshot();
    let actions = core.open_url("example.org");
    assert_eq!(
        actions,
        vec![
            Action::LoadUrl {
                id: None,
                url: "https://example.org".into()
            },
            Action::PushState,
        ]
    );
    assert!(core.loading);
    assert_eq!(core.nav_waiting, None, "彈出視窗不是工具呼叫，不能佔用等待");
}

#[test]
fn popup_with_a_bad_scheme_is_ignored() {
    let mut core = core_without_auto_snapshot();
    assert!(core.open_url("javascript:alert(1)").is_empty());
    assert!(!core.loading);
}

#[test]
fn popup_does_not_interrupt_a_waiting_navigation() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
    let actions = core.open_url("https://popup.com/");
    assert!(responses(&actions).is_empty());
    assert_eq!(core.nav_waiting, Some(1));
}

#[test]
fn popup_that_cannot_start_only_stops_loading() {
    let mut core = core_without_auto_snapshot();
    core.open_url("https://popup.com/");
    let actions = core.navigation_failed(None, "boom");
    assert!(responses(&actions).is_empty());
    assert_eq!(actions, vec![Action::PushState]);
    assert!(!core.loading);
}

#[test]
fn state_reflects_page_loading_and_activity() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "example.com" }));
    let during = core.state(app());
    assert!(during.loading);
    assert_eq!(during.activity.len(), 1);
    assert_eq!(during.activity[0].tool, "navigate");
    assert_eq!(during.activity[0].summary, "example.com");
    assert_eq!(during.activity[0].status, ActivityStatus::Running);

    core.on_load_started("https://example.com/");
    core.on_load_finished("https://example.com/");
    let after = core.state(app());
    assert!(!after.loading);
    assert_eq!(after.page.url, "https://example.com/");
    assert_eq!(after.activity[0].status, ActivityStatus::Ok);
    assert_eq!(
        after.activity[0].message.as_deref(),
        Some("Loaded https://example.com/. Call snapshot to see the page.")
    );
}

#[test]
fn activity_marks_failures_as_errors() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "ftp://x" }));
    assert_eq!(core.state(app()).activity[0].status, ActivityStatus::Error);
}

#[test]
fn typed_text_never_shows_up_in_the_activity_log() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(
        rpc(5),
        "type_text",
        &json!({ "ref": 2, "text": "s3cret-pass" }),
    );
    let summary = core.state(app()).activity[0].summary.clone();
    assert!(!summary.contains("s3cret"));
    assert_eq!(summary, "ref 2 (11 chars)");
}

#[test]
fn finishing_a_call_responds_first_and_then_refreshes_the_ui() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "snapshot", &json!({}));
    let actions = core.on_script_result(2, "ok", false);
    assert!(matches!(actions[0], Action::Respond { .. }));
    assert_eq!(actions[1], Action::PushState);
}

// ---- 動作做完自動附上最新 snapshot ----

/// 開頁面但不附 snapshot（同時順便驗證每次呼叫的 `snapshot` 參數會蓋過設定）。
fn open_page_quietly(core: &mut BrowserCore, url: &str) {
    core.handle_tool_call(
        rpc(1000),
        "navigate",
        &json!({ "url": url, "snapshot": false }),
    );
    core.on_load_started(url);
    core.on_load_finished(url);
}

fn snapshot_js(id: u64) -> String {
    format!(r#"window.__mcp&&window.__mcp.run({id},"snapshot",{{"settle":true}});"#)
}

fn with_snapshot(action: &str, snapshot: &str) -> String {
    format!("{action}\n\n--- page snapshot ---\n{snapshot}")
}

#[test]
fn a_successful_action_is_answered_only_after_its_snapshot_arrives() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/"); // id 1
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 3 })); // id 2

    let acted = core.on_script_result(2, "Clicked ref 3.", false);
    assert!(responses(&acted).is_empty(), "snapshot 還沒到，不能回報");
    assert_eq!(evals(&acted), vec![(2, snapshot_js(2))]);

    let done = core.on_script_result(2, "Title: A", false);
    assert_eq!(
        responses(&done),
        vec![(rpc(5), with_snapshot("Clicked ref 3.", "Title: A"), false)]
    );
    // 同一個呼叫只會回報一次。
    assert!(core.on_script_result(2, "again", false).is_empty());
    assert!(core.on_timeout(2).is_empty());
}

#[test]
fn every_page_changing_tool_gets_a_snapshot_and_the_read_tools_do_not() {
    for tool in ["click", "type_text", "scroll", "press_key"] {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), tool, &json!({ "ref": 1, "text": "x", "key": "a" }));
        let acted = core.on_script_result(2, "done", false);
        assert_eq!(evals(&acted), vec![(2, snapshot_js(2))], "{tool}");
    }
    for tool in ["snapshot", "get_text", "wait_for"] {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), tool, &json!({ "seconds": 0 }));
        let acted = core.on_script_result(2, "done", false);
        assert_eq!(
            responses(&acted),
            vec![(rpc(5), "done".into(), false)],
            "{tool}"
        );
        assert!(evals(&acted).is_empty(), "{tool}");
    }
}

#[test]
fn the_snapshot_argument_overrides_the_server_setting_in_both_directions() {
    // 設定開、這次呼叫關。
    let mut on = core_with_auto_snapshot();
    open_page_quietly(&mut on, "https://a.com/");
    on.handle_tool_call(rpc(5), "click", &json!({ "ref": 1, "snapshot": false }));
    let acted = on.on_script_result(2, "Clicked.", false);
    assert_eq!(responses(&acted), vec![(rpc(5), "Clicked.".into(), false)]);

    // 設定關、這次呼叫開。
    let mut off = core_without_auto_snapshot();
    open_page_quietly(&mut off, "https://a.com/");
    off.handle_tool_call(rpc(5), "click", &json!({ "ref": 1, "snapshot": true }));
    let acted = off.on_script_result(2, "Clicked.", false);
    assert_eq!(evals(&acted), vec![(2, snapshot_js(2))]);
    assert!(responses(&acted).is_empty());

    // 沒給參數就照設定（關）。
    let mut off = core_without_auto_snapshot();
    open_page_quietly(&mut off, "https://a.com/");
    off.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 }));
    let acted = off.on_script_result(2, "Clicked.", false);
    assert_eq!(responses(&acted), vec![(rpc(5), "Clicked.".into(), false)]);
}

#[test]
fn a_failed_action_is_reported_at_once_without_a_snapshot() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 9 }));
    let acted = core.on_script_result(2, "ref 9 is not valid any more.", true);
    assert_eq!(
        responses(&acted),
        vec![(rpc(5), "ref 9 is not valid any more.".into(), true)]
    );
    assert!(evals(&acted).is_empty());
}

#[test]
fn navigate_takes_its_snapshot_right_after_the_load() {
    let mut core = core_with_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "b.com" })); // id 1
    core.on_load_started("https://b.com/");
    let loaded_actions = core.on_load_finished("https://b.com/");
    assert!(responses(&loaded_actions).is_empty());
    assert_eq!(evals(&loaded_actions), vec![(1, snapshot_js(1))]);

    let done = core.on_script_result(1, "Title: B", false);
    let (_, text, is_error) = &responses(&done)[0];
    assert!(!is_error);
    // 已經附了 snapshot，就不用再叫 Claude 去呼叫 snapshot。
    assert_eq!(text, &with_snapshot("Loaded https://b.com/.", "Title: B"));
}

#[test]
fn reload_and_go_back_also_take_a_snapshot_after_the_load() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");

    core.handle_tool_call(rpc(9), "reload", &json!({})); // id 2
    let loaded_actions = core.on_load_finished("https://a.com/");
    assert_eq!(evals(&loaded_actions), vec![(2, snapshot_js(2))]);
    let done = core.on_script_result(2, "S1", false);
    assert_eq!(
        responses(&done),
        vec![(rpc(9), with_snapshot("Loaded https://a.com/.", "S1"), false)]
    );

    core.handle_tool_call(rpc(10), "go_back", &json!({})); // id 3
    assert!(responses(&core.on_script_result(3, NAV_ACK, false)).is_empty());
    core.on_load_started("https://prev.com/");
    let loaded_actions = core.on_load_finished("https://prev.com/");
    assert_eq!(evals(&loaded_actions), vec![(3, snapshot_js(3))]);
    let done = core.on_script_result(3, "S2", false);
    assert_eq!(
        responses(&done),
        vec![(
            rpc(10),
            with_snapshot("Loaded https://prev.com/.", "S2"),
            false
        )]
    );
}

#[test]
fn a_navigation_that_never_loads_is_still_an_error_without_a_snapshot() {
    let mut core = core_with_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
    let actions = core.on_timeout(1);
    let (_, text, is_error) = &responses(&actions)[0];
    assert!(*is_error);
    assert!(text.contains("did not finish loading"));
    assert!(evals(&actions).is_empty());
}

#[test]
fn the_snapshot_waits_while_the_page_is_loading() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
                                                                  // 點擊造成換頁：點擊的結果回來時，新頁面已經在載入。
    core.on_load_started("https://a.com/next");
    let acted = core.on_script_result(2, "Clicked.", false);
    assert!(evals(&acted).is_empty(), "載入中不能取 snapshot");
    assert!(responses(&acted).is_empty());

    let loaded_actions = core.on_load_finished("https://a.com/next");
    assert_eq!(evals(&loaded_actions), vec![(2, snapshot_js(2))]);
    let done = core.on_script_result(2, "Title: Next", false);
    assert_eq!(
        responses(&done),
        vec![(rpc(5), with_snapshot("Clicked.", "Title: Next"), false)]
    );
}

#[test]
fn a_snapshot_already_sent_to_a_page_that_is_leaving_is_sent_again_after_the_new_load() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    let acted = core.on_script_result(2, "Clicked.", false);
    assert_eq!(evals(&acted), vec![(2, snapshot_js(2))]); // 已經送進舊頁面

    // 頁面在 snapshot 回來之前換頁了：舊頁面不會再回結果。
    let started = core.on_load_started("https://a.com/next");
    assert!(evals(&started).is_empty());
    let loaded_actions = core.on_load_finished("https://a.com/next");
    assert_eq!(
        evals(&loaded_actions),
        vec![(2, snapshot_js(2))],
        "新頁面載入完成後重送"
    );

    let done = core.on_script_result(2, "Title: Next", false);
    assert_eq!(
        responses(&done),
        vec![(rpc(5), with_snapshot("Clicked.", "Title: Next"), false)]
    );
}

#[test]
fn a_snapshot_that_was_not_sent_yet_is_not_queued_twice_on_a_new_load() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_load_started("https://a.com/next");
    core.on_script_result(2, "Clicked.", false); // 排隊中
    core.on_load_started("https://a.com/next2"); // 又換頁一次
    let loaded_actions = core.on_load_finished("https://a.com/next2");
    assert_eq!(
        evals(&loaded_actions),
        vec![(2, snapshot_js(2))],
        "只送一次"
    );
}

#[test]
fn a_snapshot_that_fails_does_not_turn_a_successful_action_into_an_error() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_script_result(2, "Clicked.", false);
    let done = core.on_script_result(2, "blocked by the page", true);
    assert_eq!(
        responses(&done),
        vec![(
            rpc(5),
            "Clicked.\n\n(The page snapshot could not be attached: blocked by the page)".into(),
            false
        )]
    );
}

#[test]
fn a_snapshot_script_that_cannot_run_keeps_the_action_result() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_script_result(2, "Clicked.", false);
    let done = core.eval_failed(2, "browser webview not ready");
    let (_, text, is_error) = &responses(&done)[0];
    assert!(!is_error);
    assert!(text.starts_with("Clicked."), "{text}");
    assert!(text.contains("browser webview not ready"), "{text}");
}

#[test]
fn timeout_while_waiting_for_the_snapshot_keeps_the_action_result() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_script_result(2, "Clicked.", false);

    let actions = core.on_timeout(2);
    let (_, text, is_error) = &responses(&actions)[0];
    assert!(
        !is_error,
        "動作已經成功，不能因為 snapshot 沒趕上就變成錯誤"
    );
    assert!(text.starts_with("Clicked."), "{text}");
    assert!(text.contains("did not settle"), "{text}");
    assert!(
        !text.contains("Try the command again"),
        "不能叫 Claude 重做已經成功的動作"
    );
    // 逾時之後 snapshot 才回來：不能重複回報。
    assert!(core.on_script_result(2, "late", false).is_empty());
}

#[test]
fn timeout_of_a_snapshot_stuck_behind_a_load_releases_the_loading_flag() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_load_started("https://a.com/next");
    core.on_script_result(2, "Clicked.", false); // snapshot 排隊中
    assert!(core.loading);

    let actions = core.on_timeout(2);
    assert!(!responses(&actions)[0].2);
    assert!(!core.loading, "逾時後不能一直卡在載入中");
}

#[test]
fn a_new_navigation_ends_a_call_that_was_waiting_to_take_its_snapshot() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_load_started("https://a.com/next");
    core.on_script_result(2, "Clicked.", false); // snapshot 排隊中

    let actions = core.handle_tool_call(rpc(6), "navigate", &json!({ "url": "https://c.com/" }));
    let (id, text, is_error) = &responses(&actions)[0];
    assert_eq!(id, &rpc(5));
    assert!(!is_error);
    assert!(text.starts_with("Clicked."), "{text}");
    assert!(
        text.contains("The page changed before this command could run."),
        "{text}"
    );
}

#[test]
fn the_activity_log_keeps_only_the_action_result_not_the_snapshot() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_script_result(2, "Clicked.", false);
    // 還在等 snapshot：面板上還是「進行中」。
    assert_eq!(
        core.state(app()).activity[0].status,
        ActivityStatus::Running
    );

    core.on_script_result(2, "Title: A\n== lots of page text ==", false);
    let entry = &core.state(app()).activity[0];
    assert_eq!(entry.status, ActivityStatus::Ok);
    assert_eq!(entry.message.as_deref(), Some("Clicked."));
}

#[test]
fn the_action_and_snapshot_together_are_still_capped() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_script_result(2, "Clicked.", false);
    let big = "x".repeat(MAX_RESULT_CHARS + 500);
    let done = core.on_script_result(2, &big, false);
    let (_, text, _) = &responses(&done)[0];
    assert!(text.starts_with("Clicked."));
    assert!(text.ends_with("… [truncated]"));
}

#[test]
fn a_call_that_needs_no_snapshot_leaves_nothing_behind() {
    let mut core = core_with_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
    core.on_script_result(2, "Clicked.", false);
    core.on_script_result(2, "S", false);
    assert!(core.wants_snapshot.is_empty());
    assert!(core.snapshots.is_empty());

    core.handle_tool_call(rpc(6), "click", &json!({ "ref": 1 })); // id 3
    core.on_script_result(3, "no such element", true);
    assert!(core.wants_snapshot.is_empty());
    assert!(core.snapshots.is_empty());
}

// ---------- 視覺工具：截圖與座標點擊 ----------

fn core_with_vision() -> BrowserCore {
    BrowserCore::new(BrowserSettings {
        vision: true,
        ..BrowserSettings::default()
    })
}

fn cdps(actions: &[Action]) -> Vec<(u64, String, Value)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Cdp { id, method, params } => Some((*id, method.clone(), params.clone())),
            _ => None,
        })
        .collect()
}

fn image_responses(actions: &[Action]) -> Vec<(Value, String, String, String)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::RespondImage {
                rpc_id,
                text,
                mime,
                data,
            } => Some((rpc_id.clone(), text.clone(), mime.clone(), data.clone())),
            _ => None,
        })
        .collect()
}

/// `Runtime.evaluate` 量視窗的協定結果。
fn measured(w: f64, h: f64, dpr: f64, sx: f64, sy: f64) -> Result<String, String> {
    let value = json!({ "w": w, "h": h, "dpr": dpr, "sx": sx, "sy": sy }).to_string();
    Ok(json!({ "result": { "type": "string", "value": value } }).to_string())
}

fn jpeg_b64(w: u16, h: u16, padding: usize) -> String {
    use base64::Engine;
    let mut bytes = crate::browser::domain::image::fake_jpeg(w, h);
    bytes.resize(bytes.len() + padding, 0);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn captured(data: &str) -> Result<String, String> {
    Ok(json!({ "data": data }).to_string())
}

/// 開好頁面並完成一次截圖（視窗 1000x700、dpr 1、沒捲動，圖片 1000x700）。呼叫 id：1 開頁、2 截圖。
fn core_after_screenshot() -> BrowserCore {
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(10), "screenshot", &json!({}));
    core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    core.on_cdp_result(2, captured(&jpeg_b64(1000, 700, 0)));
    core
}

#[test]
fn vision_tools_are_refused_when_the_server_has_them_off() {
    let mut core = core_without_auto_snapshot();
    open_page_quietly(&mut core, "https://a.com/");
    let actions = core.handle_tool_call(rpc(5), "screenshot", &json!({}));
    let (_, text, is_error) = &responses(&actions)[0];
    assert!(*is_error);
    assert!(text.contains("WEBVIEW_BROWSER_VISION"), "{text}");
    assert!(cdps(&actions).is_empty());
}

#[test]
fn screenshot_needs_an_open_page_that_is_not_loading() {
    let mut core = core_with_vision();
    let blank = core.handle_tool_call(rpc(1), "screenshot", &json!({}));
    assert_eq!(
        responses(&blank),
        vec![(
            rpc(1),
            "No page is open yet. Call navigate first.".into(),
            true
        )]
    );

    open_page_quietly(&mut core, "https://a.com/");
    core.on_load_started("https://a.com/next");
    let loading = core.handle_tool_call(rpc(2), "screenshot", &json!({}));
    assert!(responses(&loading)[0].1.contains("still loading"));
    assert!(cdps(&loading).is_empty());
}

#[test]
fn screenshot_measures_then_captures_and_answers_with_an_image() {
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/"); // id 1
    let start = core.handle_tool_call(rpc(10), "screenshot", &json!({})); // id 2
    let c = cdps(&start);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].1, "Runtime.evaluate");
    assert!(responses(&start).is_empty());

    let measure = core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    let c = cdps(&measure);
    assert_eq!(c[0].1, "Page.captureScreenshot");
    assert_eq!(c[0].2["format"], "jpeg");
    assert_eq!(c[0].2["quality"], 70);
    assert_eq!(c[0].2["clip"]["width"], 1000.0);
    assert_eq!(c[0].2["clip"]["scale"], 1.0);

    let done = core.on_cdp_result(2, captured(&jpeg_b64(1000, 700, 0)));
    let img = image_responses(&done);
    assert_eq!(img.len(), 1);
    assert_eq!(img[0].0, rpc(10));
    assert!(img[0].1.contains("1000x700"), "{}", img[0].1);
    assert_eq!(img[0].2, "image/jpeg");
    assert_eq!(img[0].3, jpeg_b64(1000, 700, 0));
    assert!(responses(&done).is_empty());
    assert_eq!(core.state(app()).activity[0].status, ActivityStatus::Ok);
}

#[test]
fn a_big_or_scaled_screen_is_shrunk_so_the_long_edge_fits() {
    // 1920x1080 的視窗、螢幕縮放 150%：圖片原本會是 2880 像素寬，所以 scale 要壓到 1280/2880。
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(10), "screenshot", &json!({}));
    let measure = core.on_cdp_result(2, measured(1920.0, 1080.0, 1.5, 0.0, 0.0));
    let scale = cdps(&measure)[0].2["clip"]["scale"].as_f64().unwrap();
    assert!((scale - 1280.0 / 2880.0).abs() < 1e-9, "{scale}");

    // 小視窗不放大。
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(10), "screenshot", &json!({}));
    let measure = core.on_cdp_result(2, measured(800.0, 600.0, 1.0, 0.0, 0.0));
    assert_eq!(cdps(&measure)[0].2["clip"]["scale"], 1.0);
}

#[test]
fn an_image_wider_than_expected_is_taken_again_smaller() {
    // 瀏覽器實際給的圖比預期大（螢幕縮放的算法不同）：照實際大小再縮一次，不能把超大圖送出去。
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(10), "screenshot", &json!({}));
    core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    let retry = core.on_cdp_result(2, captured(&jpeg_b64(2560, 1792, 0)));
    assert!(image_responses(&retry).is_empty());
    let c = cdps(&retry);
    assert_eq!(c[0].1, "Page.captureScreenshot");
    assert!((c[0].2["clip"]["scale"].as_f64().unwrap() - 0.5).abs() < 1e-9);
    assert_eq!(c[0].2["quality"], 70);

    let done = core.on_cdp_result(2, captured(&jpeg_b64(1280, 896, 0)));
    assert_eq!(image_responses(&done).len(), 1);
}

#[test]
fn an_encoded_image_that_is_too_big_is_retried_once_with_lower_quality() {
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(10), "screenshot", &json!({}));
    core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    let big = jpeg_b64(1000, 700, 1_100_000);
    assert!(big.len() > VISION_MAX_BASE64);

    let retry = core.on_cdp_result(2, captured(&big));
    let c = cdps(&retry);
    assert_eq!(c[0].2["quality"], 50);
    assert!((c[0].2["clip"]["scale"].as_f64().unwrap() - 0.6).abs() < 1e-9);

    // 還是太大：放棄，回錯誤，不送圖。
    let giveup = core.on_cdp_result(2, captured(&big));
    assert!(image_responses(&giveup).is_empty());
    let (_, text, is_error) = &responses(&giveup)[0];
    assert!(*is_error);
    assert!(text.contains("too large"), "{text}");
}

#[test]
fn browser_errors_and_garbage_answers_become_tool_errors() {
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(10), "screenshot", &json!({}));
    let a = core.on_cdp_result(2, Err("boom".into()));
    assert!(responses(&a)[0].1.contains("boom"));
    assert!(responses(&a)[0].2);

    core.handle_tool_call(rpc(11), "screenshot", &json!({}));
    let b = core.on_cdp_result(3, Ok("not json".into()));
    assert!(responses(&b)[0].2);

    core.handle_tool_call(rpc(12), "screenshot", &json!({}));
    core.on_cdp_result(4, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    let c = core.on_cdp_result(4, captured("!!!"));
    assert!(responses(&c)[0].2);
    assert!(image_responses(&c).is_empty());
}

#[test]
fn a_late_protocol_answer_after_the_timeout_is_ignored() {
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(10), "screenshot", &json!({}));
    let timeout = core.on_timeout(2);
    assert!(responses(&timeout)[0].1.contains("did not answer"));
    assert!(core
        .on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0))
        .is_empty());
}

#[test]
fn click_at_needs_a_screenshot_and_valid_numbers() {
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    let none = core.handle_tool_call(rpc(5), "click_at", &json!({ "x": 1, "y": 2 }));
    assert!(responses(&none)[0].1.contains("Take a screenshot first"));

    let mut core = core_after_screenshot();
    let bad = core.handle_tool_call(rpc(6), "click_at", &json!({ "x": 1 }));
    assert!(responses(&bad)[0].1.contains("x and y"));
    assert!(cdps(&bad).is_empty());
}

#[test]
fn click_at_converts_image_pixels_to_page_pixels_and_sends_a_real_click() {
    // 圖片 1000x700 對應視窗 1000x700：座標一樣。換一張縮小的圖（500x350）時座標要放大 2 倍。
    let mut core = core_with_vision();
    open_page_quietly(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(10), "screenshot", &json!({}));
    core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    core.on_cdp_result(2, captured(&jpeg_b64(500, 350, 0)));

    core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 100, "y": 50 })); // id 3
    let moved = core.on_cdp_result(3, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    let c = cdps(&moved);
    assert_eq!(c[0].1, "Input.dispatchMouseEvent");
    assert_eq!(c[0].2["type"], "mouseMoved");
    assert_eq!(c[0].2["x"], 200.0);
    assert_eq!(c[0].2["y"], 100.0);

    let pressed = core.on_cdp_result(3, Ok("{}".into()));
    let c = cdps(&pressed);
    assert_eq!(c[0].2["type"], "mousePressed");
    assert_eq!(c[0].2["button"], "left");
    assert_eq!(c[0].2["clickCount"], 1);
    assert!(responses(&pressed).is_empty());

    let released = core.on_cdp_result(3, Ok("{}".into()));
    assert_eq!(cdps(&released)[0].2["type"], "mouseReleased");

    let done = core.on_cdp_result(3, Ok("{}".into()));
    assert_eq!(
        responses(&done),
        vec![(
            rpc(11),
            "Clicked at (100, 50) in the screenshot.".into(),
            false
        )]
    );
}

#[test]
fn click_at_refuses_when_the_page_was_scrolled_or_resized_since_the_screenshot() {
    for (w, h, sy) in [
        (1000.0, 700.0, 300.0),
        (800.0, 700.0, 0.0),
        (1000.0, 600.0, 0.0),
    ] {
        let mut core = core_after_screenshot();
        core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 10, "y": 10 }));
        let actions = core.on_cdp_result(3, measured(w, h, 1.0, 0.0, sy));
        let (_, text, is_error) = &responses(&actions)[0];
        assert!(*is_error);
        assert!(text.contains("Take a new screenshot"), "{text}");
        assert!(cdps(&actions).is_empty(), "不能送出滑鼠事件");
    }
}

#[test]
fn click_at_allows_sub_pixel_scroll_differences() {
    let mut core = core_after_screenshot();
    core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 10, "y": 10 }));
    let actions = core.on_cdp_result(3, measured(1000.0, 700.0, 1.0, 0.0, 0.4));
    assert_eq!(cdps(&actions)[0].2["type"], "mouseMoved");
}

#[test]
fn click_at_outside_the_image_is_refused() {
    let mut core = core_after_screenshot();
    core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 1001, "y": 10 }));
    let actions = core.on_cdp_result(3, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    let (_, text, is_error) = &responses(&actions)[0];
    assert!(*is_error);
    assert!(text.contains("outside the screenshot"), "{text}");
    assert!(text.contains("1000x700"), "{text}");
}

#[test]
fn a_new_page_makes_the_old_screenshot_unusable() {
    let mut core = core_after_screenshot();
    core.on_load_started("https://b.com/");
    core.on_load_finished("https://b.com/");
    let actions = core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 10, "y": 10 }));
    assert!(responses(&actions)[0].1.contains("Take a screenshot first"));
}

#[test]
fn a_click_that_fails_halfway_is_reported_and_forgotten() {
    let mut core = core_after_screenshot();
    core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 10, "y": 10 }));
    core.on_cdp_result(3, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
    let failed = core.on_cdp_result(3, Err("target closed".into()));
    assert!(responses(&failed)[0].2);
    assert!(core.on_cdp_result(3, Ok("{}".into())).is_empty());
}

#[test]
fn vision_limits_match_the_real_browser_check_script() {
    // check/vision.mjs 是用真的 Edge 驗證截圖大小的腳本；兩邊的上限不一致，
    // 腳本驗的就不是實際會送出去的東西。
    const VISION_MJS: &str = include_str!("../../page_runtime/check/vision.mjs");
    assert_eq!(VISION_MAX_EDGE, 1280.0);
    assert!(VISION_MJS.contains("const MAX_EDGE = 1280;"));
    assert_eq!(VISION_MAX_BASE64, 1_400_000);
    assert!(VISION_MJS.contains("1_400_000"));
}

// ---- 使用者在面板上的操作（不是工具呼叫） ----

#[test]
fn user_navigate_loads_without_registering_a_call_or_logging_activity() {
    let mut core = core_without_auto_snapshot();
    let actions = core.user_navigate("example.com");
    assert_eq!(
        actions,
        vec![
            Action::LoadUrl {
                id: None,
                url: "https://example.com".into()
            },
            Action::PushState,
        ]
    );
    assert!(timers(&actions).is_empty());
    assert!(core.loading);
    assert_eq!(core.nav_waiting, None);
    assert!(core.state(app()).activity.is_empty());
    // 使用者的操作沒佔用內部 id：Claude 的第一個呼叫還是 id 1。
    let next = core.handle_tool_call(rpc(8), "navigate", &json!({ "url": "a.com" }));
    assert_eq!(timers(&next), vec![(1, tools::DEFAULT_TIMEOUT_SECS)]);
}

#[test]
fn user_navigate_rejects_bad_schemes_and_only_reports_the_reason() {
    for bad in [
        "file:///c:/x",
        "javascript:alert(1)",
        "data:text/html,x",
        "ftp://a.com",
    ] {
        let mut core = core_without_auto_snapshot();
        let actions = core.user_navigate(bad);
        assert_eq!(actions, vec![Action::PushState], "{bad}");
        assert!(!core.loading, "{bad}");
        assert_eq!(
            core.state(app()).nav_error.as_deref(),
            Some("only http:// and https:// URLs are allowed"),
            "{bad}"
        );
    }
    let mut core = core_without_auto_snapshot();
    core.user_navigate("  ");
    assert_eq!(
        core.state(app()).nav_error.as_deref(),
        Some("url is required")
    );
}

#[test]
fn user_navigate_interrupts_a_waiting_call_and_queued_scripts() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
    core.handle_tool_call(rpc(3), "click", &json!({ "ref": 1 })); // id 3, 排隊
    let actions = core.user_navigate("c.com");
    assert_eq!(
        responses(&actions),
        vec![
            (
                rpc(2),
                "Interrupted: the user navigated the page.".into(),
                true
            ),
            (
                rpc(3),
                "The page changed before this command could run.".into(),
                true
            ),
        ]
    );
    assert_eq!(loads(&actions), vec![(None, "https://c.com".into())]);
    assert_eq!(core.nav_waiting, None);
    // 使用者的頁面載入完成時，不會回覆已經結束的呼叫，排隊的腳本也不會再跑。
    let done = core.on_load_finished("https://c.com/");
    assert!(responses(&done).is_empty());
    assert!(evals(&done).is_empty());
}

#[test]
fn user_reload_needs_an_open_page_and_does_not_register_a_call() {
    let mut core = core_without_auto_snapshot();
    assert!(core.user_reload().is_empty());
    assert!(!core.loading);

    open_page(&mut core, "https://a.com/");
    let actions = core.user_reload();
    assert_eq!(
        actions,
        vec![Action::Reload { id: None }, Action::PushState]
    );
    assert!(core.loading);
    assert!(core
        .state(app())
        .activity
        .iter()
        .all(|e| e.tool == "navigate"));
    assert_eq!(core.state(app()).activity.len(), 1, "只有 open_page 那一筆");
}

#[test]
fn user_go_back_asks_for_the_native_back_and_leaves_loading_to_the_webview() {
    let mut core = core_without_auto_snapshot();
    open_page(&mut core, "https://a.com/");
    let actions = core.user_go_back();
    assert_eq!(actions, vec![Action::GoBack]);
    assert!(!core.loading);
    assert_eq!(core.state(app()).activity.len(), 1);
}

#[test]
fn user_go_back_interrupts_a_waiting_navigation() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
    let actions = core.user_go_back();
    assert_eq!(
        responses(&actions),
        vec![(
            rpc(1),
            "Interrupted: the user navigated the page.".into(),
            true
        )]
    );
    assert_eq!(actions.last(), Some(&Action::GoBack));
}

#[test]
fn a_failed_user_action_is_shown_and_the_next_load_clears_it() {
    let mut core = core_without_auto_snapshot();
    core.user_navigate("a.com");
    let actions = core.navigation_failed(None, "webview gone");
    assert_eq!(actions, vec![Action::PushState]);
    assert!(!core.loading);
    assert_eq!(core.state(app()).nav_error.as_deref(), Some("webview gone"));
    core.on_load_started("https://b.com/");
    assert_eq!(core.state(app()).nav_error, None);
}

#[test]
fn a_failed_tool_navigation_goes_to_claude_not_to_the_panel() {
    let mut core = core_without_auto_snapshot();
    core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
    core.navigation_failed(Some(1), "webview gone");
    assert_eq!(core.state(app()).nav_error, None);
}
