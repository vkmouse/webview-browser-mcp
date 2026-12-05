use super::*;
use serde_json::json;
use std::cell::Cell;
use std::rc::Weak;

/// 假 Host：記下所有對外的動作，也可以指定哪些動作要失敗。
#[derive(Debug, Clone, PartialEq)]
enum Call {
    Load(String),
    Reload,
    GoBack,
    Collapse(bool),
    Eval(String),
    Respond(Value, String, bool),
    /// rpc id、文字、mime、圖片資料（base64）
    RespondImage(Value, String, String, String),
    /// 內部請求 id、協定方法、參數（JSON 字串）
    Cdp(u64, String, String),
    Timer(u64, u64),
}

#[derive(Default)]
struct FakeHost {
    calls: RefCell<Vec<Call>>,
    states: RefCell<Vec<StateSnapshot>>,
    fail_load: RefCell<Option<String>>,
    fail_reload: RefCell<Option<String>>,
    fail_eval: RefCell<Option<String>>,
    fail_cdp: RefCell<Option<String>>,
    fail_go_back: RefCell<Option<String>>,
    can_go_back: Cell<bool>,
    /// 模擬 wry 在 `load_url` 當下同步呼叫回來的 handler。
    service: RefCell<Option<Weak<BrowserService>>>,
}

impl Host for FakeHost {
    fn load_url(&self, url: &str) -> Result<(), String> {
        self.calls.borrow_mut().push(Call::Load(url.into()));
        if let Some(e) = self.fail_load.borrow().clone() {
            return Err(e);
        }
        let svc = self.service.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(svc) = svc {
            svc.on_load_started(url);
        }
        Ok(())
    }

    fn reload(&self) -> Result<(), String> {
        self.calls.borrow_mut().push(Call::Reload);
        match self.fail_reload.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn can_go_back(&self) -> bool {
        self.can_go_back.get()
    }

    fn go_back(&self) -> Result<(), String> {
        self.calls.borrow_mut().push(Call::GoBack);
        match self.fail_go_back.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn set_panel_collapsed(&self, collapsed: bool) {
        self.calls.borrow_mut().push(Call::Collapse(collapsed));
    }

    fn eval(&self, js: &str) -> Result<(), String> {
        self.calls.borrow_mut().push(Call::Eval(js.into()));
        match self.fail_eval.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn cdp(&self, id: u64, method: &str, params: &str) -> Result<(), String> {
        self.calls
            .borrow_mut()
            .push(Call::Cdp(id, method.into(), params.into()));
        match self.fail_cdp.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn respond_image(&self, rpc_id: &Value, text: &str, mime: &str, data: &str) {
        self.calls.borrow_mut().push(Call::RespondImage(
            rpc_id.clone(),
            text.into(),
            mime.into(),
            data.into(),
        ));
    }

    fn push_state(&self, state: &StateSnapshot) {
        self.states.borrow_mut().push(state.clone());
    }

    fn respond(&self, rpc_id: &Value, text: &str, is_error: bool) {
        self.calls
            .borrow_mut()
            .push(Call::Respond(rpc_id.clone(), text.into(), is_error));
    }

    fn start_timer(&self, id: u64, secs: u64) {
        self.calls.borrow_mut().push(Call::Timer(id, secs));
    }
}

fn app() -> AppInfo {
    AppInfo {
        name: "test".into(),
        version: "0".into(),
        data_dir: String::new(),
    }
}

/// 原有的測試檢查的是「沒有附 snapshot」時的行為，所以預設關掉自動 snapshot。
fn setup() -> (Rc<FakeHost>, Rc<BrowserService>) {
    setup_with(BrowserSettings {
        auto_snapshot: false,
        ..BrowserSettings::default()
    })
}

fn setup_with(settings: BrowserSettings) -> (Rc<FakeHost>, Rc<BrowserService>) {
    let host = Rc::new(FakeHost::default());
    let svc = Rc::new(BrowserService::new(
        app(),
        "tok".into(),
        host.clone(),
        settings,
    ));
    *host.service.borrow_mut() = Some(Rc::downgrade(&svc));
    (host, svc)
}

fn calls(host: &FakeHost) -> Vec<Call> {
    host.calls.borrow().clone()
}

fn take_calls(host: &FakeHost) -> Vec<Call> {
    std::mem::take(&mut *host.calls.borrow_mut())
}

fn last_state(host: &FakeHost) -> StateSnapshot {
    host.states
        .borrow()
        .last()
        .cloned()
        .expect("no state was pushed")
}

/// 開一個頁面並等它載入完成（用掉內部請求 id 1，rpc id 固定 1000），之後清掉紀錄。
fn open_page(host: &FakeHost, svc: &BrowserService, url: &str) {
    svc.handle_tool_call(json!(1000), "navigate", &json!({ "url": url }));
    svc.on_load_finished(url);
    take_calls(host);
}

#[test]
fn navigate_loads_the_url_and_answers_when_the_page_has_loaded() {
    let (host, svc) = setup();
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "example.com" }));
    assert_eq!(
        calls(&host),
        vec![
            Call::Timer(1, crate::browser::tools::DEFAULT_TIMEOUT_SECS),
            Call::Load("https://example.com".into())
        ]
    );

    svc.on_load_finished("https://example.com/");
    assert_eq!(
        calls(&host).last(),
        Some(&Call::Respond(
            json!(7),
            "Loaded https://example.com/. Call snapshot to see the page.".into(),
            false
        ))
    );
    assert!(!last_state(&host).loading);
}

#[test]
fn navigate_with_a_bad_scheme_is_answered_without_touching_the_webview() {
    let (host, svc) = setup();
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "file:///c:/x" }));
    let c = calls(&host);
    assert!(!c.iter().any(|c| matches!(c, Call::Load(_))));
    assert_eq!(
        c.last(),
        Some(&Call::Respond(
            json!(7),
            "only http:// and https:// URLs are allowed".into(),
            true
        ))
    );
}

#[test]
fn navigation_that_cannot_start_is_answered_as_an_error_and_stops_loading() {
    let (host, svc) = setup();
    *host.fail_load.borrow_mut() = Some("webview gone".into());
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "a.com" }));
    assert_eq!(
        calls(&host).last(),
        Some(&Call::Respond(json!(7), "webview gone".into(), true))
    );
    let state = last_state(&host);
    assert!(!state.loading);
    assert_eq!(
        state.activity[0].status,
        crate::browser::domain::models::ActivityStatus::Error
    );
}

#[test]
fn reload_that_cannot_start_is_answered_as_an_error() {
    let (host, svc) = setup();
    open_page(&host, &svc, "https://a.com/");
    *host.fail_reload.borrow_mut() = Some("cannot reload".into());
    svc.handle_tool_call(json!(8), "reload", &json!({}));
    assert_eq!(
        calls(&host).last(),
        Some(&Call::Respond(json!(8), "cannot reload".into(), true))
    );
    assert!(!last_state(&host).loading);
}

#[test]
fn script_tool_is_evaluated_in_the_page_and_its_result_answered() {
    let (host, svc) = setup();
    open_page(&host, &svc, "https://a.com/");

    svc.handle_tool_call(json!(9), "click", &json!({ "ref": 3 }));
    let c = calls(&host);
    assert_eq!(
        c[0],
        Call::Timer(2, crate::browser::tools::DEFAULT_TIMEOUT_SECS)
    );
    assert_eq!(
        c.last(),
        Some(&Call::Eval(
            "window.__mcp&&window.__mcp.run(2,\"click\",{\"ref\":3});".into()
        ))
    );

    svc.on_script_result(2, "clicked", false);
    assert_eq!(
        calls(&host).last(),
        Some(&Call::Respond(json!(9), "clicked".into(), false))
    );
}

#[test]
fn script_that_cannot_run_is_answered_as_an_error() {
    let (host, svc) = setup();
    open_page(&host, &svc, "https://a.com/");
    *host.fail_eval.borrow_mut() = Some("no webview".into());
    svc.handle_tool_call(json!(9), "snapshot", &json!({}));
    assert_eq!(
        calls(&host).last(),
        Some(&Call::Respond(json!(9), "no webview".into(), true))
    );
}

#[test]
fn script_on_a_blank_page_is_answered_without_evaluating_anything() {
    let (host, svc) = setup();
    svc.handle_tool_call(json!(5), "snapshot", &json!({}));
    let c = calls(&host);
    assert!(!c.iter().any(|c| matches!(c, Call::Eval(_))));
    assert_eq!(
        c.last(),
        Some(&Call::Respond(
            json!(5),
            "No page is open yet. Call navigate first.".into(),
            true
        ))
    );
}

#[test]
fn script_sent_while_loading_waits_for_the_load_to_finish() {
    let (host, svc) = setup();
    open_page(&host, &svc, "https://a.com/");
    svc.on_load_started("https://a.com/next");
    take_calls(&host);

    svc.handle_tool_call(json!(9), "snapshot", &json!({}));
    assert!(!calls(&host).iter().any(|c| matches!(c, Call::Eval(_))));

    svc.on_load_finished("https://a.com/next");
    assert!(calls(&host).iter().any(|c| matches!(c, Call::Eval(_))));
}

#[test]
fn a_handler_called_from_inside_a_webview_call_does_not_hit_a_borrow_error() {
    // FakeHost::load_url 會當場呼叫 svc.on_load_started，就像 wry 同步觸發 handler。
    // 如果 dispatch 在執行 Action 時還抓著 core 的 borrow，這裡會 panic。
    let (host, svc) = setup();
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "a.com" }));
    let state = last_state(&host);
    assert!(state.loading);
    assert_eq!(state.page.url, "https://a.com");

    svc.on_load_finished("https://a.com/");
    assert!(!last_state(&host).loading);
}

#[test]
fn timeout_answers_a_navigation_that_never_finished() {
    let (host, svc) = setup();
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "a.com" }));
    svc.on_timeout(1);
    match calls(&host).last() {
        Some(Call::Respond(id, text, true)) => {
            assert_eq!(id, &json!(7));
            assert!(text.contains("did not finish loading"), "{text}");
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(!last_state(&host).loading);
}

#[test]
fn timeout_says_the_runtime_never_started_unless_it_reported_a_boot() {
    for booted in [false, true] {
        let (host, svc) = setup();
        svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "a.com" })); // id 1
        if booted {
            svc.note_runtime_boot();
        }
        svc.on_load_finished("https://a.com/");
        svc.handle_tool_call(json!(8), "snapshot", &json!({})); // id 2
        svc.on_timeout(2);
        match calls(&host).last() {
            Some(Call::Respond(id, text, true)) => {
                assert_eq!(id, &json!(8));
                assert_eq!(text.contains("runtime did not start"), !booted, "{text}");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}

#[test]
fn a_page_message_alone_does_not_count_as_the_runtime_having_started() {
    // 舊頁面來不及送出的 page 訊息會在新頁面開始載入之後才到：不能因此以為新頁面的 runtime 啟動了。
    let (host, svc) = setup();
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "a.com" })); // id 1
    svc.set_page("about:blank", "");
    svc.on_load_finished("https://a.com/");
    svc.handle_tool_call(json!(8), "snapshot", &json!({})); // id 2
    svc.on_timeout(2);
    match calls(&host).last() {
        Some(Call::Respond(_, text, true)) => {
            assert!(text.contains("runtime did not start"), "{text}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn timeout_after_the_answer_is_ignored() {
    let (host, svc) = setup();
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "a.com" }));
    svc.on_load_finished("https://a.com/");
    let before = calls(&host).len();
    svc.on_timeout(1);
    assert_eq!(calls(&host).len(), before);
}

#[test]
fn popup_opens_in_place_and_a_failed_popup_only_stops_loading() {
    let (host, svc) = setup();
    svc.open_url("b.com");
    assert_eq!(calls(&host), vec![Call::Load("https://b.com".into())]);

    *host.fail_load.borrow_mut() = Some("nope".into());
    take_calls(&host);
    svc.open_url("c.com");
    // 沒有對應的工具呼叫，所以不會回覆 Claude。
    assert!(!calls(&host).iter().any(|c| matches!(c, Call::Respond(..))));
    assert!(!last_state(&host).loading);
}

#[test]
fn page_reports_and_ui_requests_push_the_current_state() {
    let (host, svc) = setup();
    svc.set_page("https://a.com/", "A");
    let state = last_state(&host);
    assert_eq!(state.page.url, "https://a.com/");
    assert_eq!(state.page.title, "A");
    assert_eq!(state.app.name, "test");

    let pushed = host.states.borrow().len();
    svc.push_state();
    assert_eq!(host.states.borrow().len(), pushed + 1);
}

#[test]
fn click_is_answered_with_the_action_result_and_a_fresh_snapshot() {
    let (host, svc) = setup_with(BrowserSettings {
        auto_snapshot: true,
        ..BrowserSettings::default()
    });
    open_page(&host, &svc, "https://a.com/");

    svc.handle_tool_call(json!(9), "click", &json!({ "ref": 3 }));
    svc.on_script_result(2, "Clicked ref 3.", false);

    // 動作做完還沒回報，先去取 snapshot（要求頁面先穩定）。
    let c = calls(&host);
    assert_eq!(
        c.last(),
        Some(&Call::Eval(
            "window.__mcp&&window.__mcp.run(2,\"snapshot\",{\"settle\":true});".into()
        ))
    );
    assert!(!c.iter().any(|c| matches!(c, Call::Respond(..))));

    svc.on_script_result(2, "Title: A", false);
    match calls(&host).last() {
        Some(Call::Respond(id, text, false)) => {
            assert_eq!(id, &json!(9));
            assert!(text.starts_with("Clicked ref 3."), "{text}");
            assert!(text.ends_with("Title: A"), "{text}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn navigate_with_auto_snapshot_waits_for_the_load_and_then_the_snapshot() {
    let (host, svc) = setup_with(BrowserSettings {
        auto_snapshot: true,
        ..BrowserSettings::default()
    });
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "a.com" }));
    svc.on_load_finished("https://a.com/");
    assert!(calls(&host).iter().any(|c| matches!(c, Call::Eval(_))));
    assert!(!calls(&host).iter().any(|c| matches!(c, Call::Respond(..))));

    svc.on_script_result(1, "Title: A", false);
    match calls(&host).last() {
        Some(Call::Respond(_, text, false)) => {
            assert!(text.starts_with("Loaded https://a.com/."), "{text}");
            assert!(!text.contains("Call snapshot"), "{text}");
            assert!(text.ends_with("Title: A"), "{text}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn a_user_navigation_loads_the_url_and_is_not_a_tool_call() {
    let (host, svc) = setup();
    svc.user_navigate("example.com");
    // 沒有計時器（不是工具呼叫）、也沒有回覆任何人；只有載入。
    assert_eq!(calls(&host), vec![Call::Load("https://example.com".into())]);
    let state = last_state(&host);
    assert!(state.loading);
    assert!(state.activity.is_empty(), "使用者的操作不記入 AI 操作紀錄");
}

#[test]
fn a_user_navigation_ends_the_tool_call_that_was_still_loading() {
    let (host, svc) = setup();
    svc.handle_tool_call(json!(7), "navigate", &json!({ "url": "a.com" }));
    take_calls(&host);

    svc.user_navigate("b.com");
    let c = calls(&host);
    assert_eq!(
        c.first(),
        Some(&Call::Respond(
            json!(7),
            "Interrupted: the user navigated the page.".into(),
            true
        ))
    );
    assert_eq!(c.last(), Some(&Call::Load("https://b.com".into())));
    // 之後這次載入完成時，不能再回覆那個已經結束的呼叫。
    take_calls(&host);
    svc.on_load_finished("https://b.com/");
    assert!(!calls(&host).iter().any(|c| matches!(c, Call::Respond(..))));
}

#[test]
fn a_user_navigation_that_the_webview_refuses_shows_the_reason() {
    let (host, svc) = setup();
    *host.fail_load.borrow_mut() = Some("bad address".into());
    svc.user_navigate("a b");
    let state = last_state(&host);
    assert!(!state.loading);
    assert_eq!(state.nav_error.as_deref(), Some("bad address"));
    assert!(!calls(&host).iter().any(|c| matches!(c, Call::Respond(..))));
}

#[test]
fn the_next_page_load_clears_a_shown_error() {
    let (host, svc) = setup();
    svc.user_navigate("file:///c:/x");
    assert!(last_state(&host).nav_error.is_some());
    svc.on_load_started("https://claude-opened.com/");
    assert_eq!(last_state(&host).nav_error, None);
}

#[test]
fn a_user_reload_reloads_the_page_and_a_failure_shows_the_reason() {
    let (host, svc) = setup();
    open_page(&host, &svc, "https://a.com/");
    svc.user_reload();
    assert_eq!(calls(&host), vec![Call::Reload]);
    assert!(last_state(&host).loading);

    *host.fail_reload.borrow_mut() = Some("cannot reload".into());
    svc.user_reload();
    let state = last_state(&host);
    assert!(!state.loading);
    assert_eq!(state.nav_error.as_deref(), Some("cannot reload"));
}

#[test]
fn a_user_go_back_asks_the_webview_only_when_it_has_history() {
    let (host, svc) = setup();
    open_page(&host, &svc, "https://a.com/");

    svc.user_go_back();
    assert!(calls(&host).is_empty(), "沒有上一頁，不碰 WebView");

    host.can_go_back.set(true);
    svc.user_go_back();
    assert_eq!(calls(&host), vec![Call::GoBack]);
    assert!(
        !last_state(&host).loading,
        "是否在載入交給 WebView 的載入事件，不先設"
    );
}

#[test]
fn a_user_go_back_that_fails_shows_the_reason() {
    let (host, svc) = setup();
    open_page(&host, &svc, "https://a.com/");
    host.can_go_back.set(true);
    *host.fail_go_back.borrow_mut() = Some("webview gone".into());
    svc.user_go_back();
    assert_eq!(last_state(&host).nav_error.as_deref(), Some("webview gone"));
}

#[test]
fn every_pushed_state_carries_whether_the_browser_can_go_back() {
    let (host, svc) = setup();
    svc.push_state();
    assert!(!last_state(&host).can_go_back);
    host.can_go_back.set(true);
    svc.set_page("https://a.com/", "A");
    assert!(last_state(&host).can_go_back);
}

#[test]
fn collapsing_the_panel_is_passed_to_the_host() {
    let (host, svc) = setup();
    svc.set_panel_collapsed(true);
    svc.set_panel_collapsed(false);
    assert_eq!(
        calls(&host),
        vec![Call::Collapse(true), Call::Collapse(false)]
    );
}

#[test]
fn token_is_kept_for_the_page_ipc_check() {
    let (_host, svc) = setup();
    assert_eq!(svc.token(), "tok");
}
