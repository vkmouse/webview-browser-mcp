use super::*;
use crate::browser::domain::models::{AppInfo, StateSnapshot};
use crate::browser::domain::settings::BrowserSettings;
use crate::browser::engine::service::Host;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const PREFIX: &str = "window.__bridgeReceive && window.__bridgeReceive(";

/// 把 `bridge_script` 的結果還原成原本的 payload（模擬面板那端的解析）。
fn decode(script: &str) -> Value {
    let literal = script
        .strip_prefix(PREFIX)
        .and_then(|s| s.strip_suffix(')'))
        .expect("unexpected script shape");
    let json_str: String = serde_json::from_str(literal).expect("not a JS string literal");
    serde_json::from_str(&json_str).expect("payload is not JSON")
}

#[test]
fn script_round_trips_the_payload() {
    let data = json!({ "loading": true, "n": 3, "list": [1, 2] });
    let script = bridge_script("state", &data).unwrap();
    let payload = decode(&script);
    assert_eq!(payload["type"], "state");
    assert_eq!(payload["data"], data);
}

#[test]
fn script_survives_hostile_page_titles() {
    // 網頁標題是不可信的內容，會被放進推給面板的狀態裡。
    let data = json!({
        "title": "引號\" 反斜線\\ 換行\n</script><img src=x onerror=alert(1)> '單引號' `反引號` ${x}",
    });
    let script = bridge_script("state", &data).unwrap();
    assert!(!script.contains('\n'), "要是單行的 JS，換行必須被 escape");
    assert_eq!(decode(&script)["data"], data);
}

#[test]
fn script_calls_the_bridge_only_if_it_exists() {
    let script = bridge_script("state", &json!({})).unwrap();
    assert!(script.starts_with("window.__bridgeReceive && "));
}

// ---- 指令解析 ----

#[test]
fn ipc_commands_parse_with_their_arguments() {
    let parse = |s: &str| parse_command(s).unwrap();
    assert_eq!(parse(r#"{"cmd":"get_state"}"#), IpcCommand::GetState);
    assert_eq!(parse(r#"{"cmd":"go_back"}"#), IpcCommand::GoBack);
    assert_eq!(parse(r#"{"cmd":"reload"}"#), IpcCommand::Reload);
    assert_eq!(
        parse(r#"{"cmd":"navigate","url":"example.com"}"#),
        IpcCommand::Navigate {
            url: "example.com".into()
        }
    );
    assert_eq!(
        parse(r#"{"cmd":"set_collapsed","collapsed":true}"#),
        IpcCommand::SetCollapsed { collapsed: true }
    );
    assert_eq!(
        parse(r#"{"cmd":"set_collapsed","collapsed":false}"#),
        IpcCommand::SetCollapsed { collapsed: false }
    );
}

#[test]
fn ipc_rejects_unknown_commands_and_missing_or_wrong_arguments() {
    for bad in [
        "not json",
        "{}",
        r#"{"cmd":"eval","js":"alert(1)"}"#,
        r#"{"cmd":"load_url","url":"a.com"}"#,
        r#"{"cmd":"navigate"}"#,
        r#"{"cmd":"navigate","url":42}"#,
        r#"{"cmd":"set_collapsed"}"#,
        r#"{"cmd":"set_collapsed","collapsed":"yes"}"#,
    ] {
        assert!(parse_command(bad).is_err(), "{bad} should be rejected");
    }
}

// ---- 指令分派：面板的指令最後要變成 Host 的動作 ----

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Load(String),
    Reload,
    GoBack,
    Collapse(bool),
    Respond,
}

#[derive(Default)]
struct RecordingHost {
    calls: RefCell<Vec<Call>>,
    states: RefCell<Vec<StateSnapshot>>,
    can_go_back: Cell<bool>,
}

impl Host for RecordingHost {
    fn load_url(&self, url: &str) -> Result<(), String> {
        self.calls.borrow_mut().push(Call::Load(url.into()));
        Ok(())
    }
    fn reload(&self) -> Result<(), String> {
        self.calls.borrow_mut().push(Call::Reload);
        Ok(())
    }
    fn can_go_back(&self) -> bool {
        self.can_go_back.get()
    }
    fn go_back(&self) -> Result<(), String> {
        self.calls.borrow_mut().push(Call::GoBack);
        Ok(())
    }
    fn set_panel_collapsed(&self, collapsed: bool) {
        self.calls.borrow_mut().push(Call::Collapse(collapsed));
    }
    fn cdp(&self, _id: u64, _method: &str, _params: &str) -> Result<(), String> {
        Ok(())
    }
    fn respond_image(&self, _rpc_id: &Value, _text: &str, _mime: &str, _data: &str) {}
    fn eval(&self, _js: &str) -> Result<(), String> {
        Ok(())
    }
    fn push_state(&self, state: &StateSnapshot) {
        self.states.borrow_mut().push(state.clone());
    }
    fn respond(&self, _rpc_id: &Value, _text: &str, _is_error: bool) {
        self.calls.borrow_mut().push(Call::Respond);
    }
    fn start_timer(&self, _id: u64, _secs: u64) {}
}

fn setup() -> (Rc<RecordingHost>, BrowserService) {
    let host = Rc::new(RecordingHost::default());
    let svc = BrowserService::new(
        AppInfo {
            name: "test".into(),
            version: "0".into(),
            data_dir: String::new(),
        },
        "tok".into(),
        host.clone(),
        BrowserSettings::default(),
    );
    (host, svc)
}

/// 模擬面板送來一則原始訊息。
fn send(svc: &BrowserService, body: &str) {
    run_command(svc, parse_command(body).expect("valid command"));
}

fn calls(host: &RecordingHost) -> Vec<Call> {
    std::mem::take(&mut *host.calls.borrow_mut())
}

fn last_state(host: &RecordingHost) -> StateSnapshot {
    host.states
        .borrow()
        .last()
        .cloned()
        .expect("no state pushed")
}

#[test]
fn get_state_pushes_the_state_and_reports_whether_the_browser_can_go_back() {
    let (host, svc) = setup();
    send(&svc, r#"{"cmd":"get_state"}"#);
    assert!(!last_state(&host).can_go_back);

    host.can_go_back.set(true);
    send(&svc, r#"{"cmd":"get_state"}"#);
    assert!(last_state(&host).can_go_back);
}

#[test]
fn navigate_normalizes_the_typed_address_before_loading_it() {
    let (host, svc) = setup();
    send(&svc, r#"{"cmd":"navigate","url":"  example.com/a?b=1  "}"#);
    assert_eq!(
        calls(&host),
        vec![Call::Load("https://example.com/a?b=1".into())]
    );
    send(&svc, r#"{"cmd":"navigate","url":"localhost:3000"}"#);
    assert_eq!(
        calls(&host),
        vec![Call::Load("http://localhost:3000".into())]
    );
}

#[test]
fn navigate_never_loads_a_dangerous_address_and_tells_the_panel_why() {
    let (host, svc) = setup();
    for bad in [
        "file:///c:/windows/win.ini",
        "javascript:alert(1)",
        "JavaScript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "ftp://example.com",
        "chrome://settings",
    ] {
        let body = json!({ "cmd": "navigate", "url": bad }).to_string();
        send(&svc, &body);
        assert!(calls(&host).is_empty(), "{bad} must not reach the webview");
        assert_eq!(
            last_state(&host).nav_error.as_deref(),
            Some("only http:// and https:// URLs are allowed"),
            "{bad}"
        );
    }
}

#[test]
fn a_rejected_address_is_forgotten_when_the_next_one_loads() {
    let (host, svc) = setup();
    send(&svc, r#"{"cmd":"navigate","url":"file:///x"}"#);
    assert!(last_state(&host).nav_error.is_some());
    send(&svc, r#"{"cmd":"navigate","url":"example.com"}"#);
    assert_eq!(last_state(&host).nav_error, None);
}

#[test]
fn go_back_only_acts_when_the_browser_has_a_previous_page() {
    let (host, svc) = setup();
    send(&svc, r#"{"cmd":"go_back"}"#);
    assert!(calls(&host).is_empty(), "沒有上一頁就不動作");

    host.can_go_back.set(true);
    send(&svc, r#"{"cmd":"go_back"}"#);
    assert_eq!(calls(&host), vec![Call::GoBack]);
}

#[test]
fn reload_does_nothing_until_a_page_is_open() {
    let (host, svc) = setup();
    send(&svc, r#"{"cmd":"reload"}"#);
    assert!(calls(&host).is_empty());

    svc.set_page("https://a.com/", "A");
    send(&svc, r#"{"cmd":"reload"}"#);
    assert_eq!(calls(&host), vec![Call::Reload]);
    assert!(last_state(&host).loading);
}

#[test]
fn set_collapsed_is_passed_on_so_the_layout_can_be_redone() {
    let (host, svc) = setup();
    send(&svc, r#"{"cmd":"set_collapsed","collapsed":true}"#);
    send(&svc, r#"{"cmd":"set_collapsed","collapsed":false}"#);
    assert_eq!(
        calls(&host),
        vec![Call::Collapse(true), Call::Collapse(false)]
    );
}

#[test]
fn what_the_user_does_in_the_panel_is_not_logged_as_ai_activity() {
    let (host, svc) = setup();
    svc.set_page("https://a.com/", "A");
    send(&svc, r#"{"cmd":"navigate","url":"b.com"}"#);
    send(&svc, r#"{"cmd":"reload"}"#);
    host.can_go_back.set(true);
    send(&svc, r#"{"cmd":"go_back"}"#);
    send(&svc, r#"{"cmd":"navigate","url":"javascript:alert(1)"}"#);
    assert!(last_state(&host).activity.is_empty());
}
