//! 瀏覽器 webview 的 IPC：接收注入網頁的 runtime.js 回報的訊息。
//!
//! 網頁內容不可信，所以每則訊息都必須帶 `t`（啟動時產生的隨機暗號）。
//! 解析與驗證是純函式（`parse`），handler 只負責把結果轉給 `BrowserService`。

use serde_json::Value;

#[cfg(any(windows, target_os = "linux"))]
use std::rc::Rc;
#[cfg(any(windows, target_os = "linux"))]
use wry::http::Request;

#[cfg(any(windows, target_os = "linux"))]
use crate::browser::engine::service::BrowserService;

/// runtime.js 能回報的訊息。
#[derive(Debug, Clone, PartialEq)]
pub enum PageMessage {
    /// 頁面標題 / 網址變了（沒有對應的工具呼叫）。
    Page { url: String, title: String },
    /// runtime.js 啟動完成（`window.__mcp` 已定義）。`via` 是它用的回報通道：`ipc` 或 `webview2`。
    Boot { via: String, url: String },
    /// 某個工具的執行結果。
    Result {
        id: u64,
        text: String,
        is_error: bool,
    },
}

/// 這則訊息為什麼被丟掉。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ignored {
    NotJson,
    /// 沒帶暗號或暗號不對：可能是網頁在偽造回應，要留紀錄。
    BadToken,
    /// 格式不認得（例如沒有 `id`）。
    Unrecognized,
}

/// 解析並驗證一則網頁送來的訊息。
pub fn parse(body: &str, token: &str) -> Result<PageMessage, Ignored> {
    let msg: Value = serde_json::from_str(body).map_err(|_| Ignored::NotJson)?;
    if msg.get("t").and_then(Value::as_str) != Some(token) {
        return Err(Ignored::BadToken);
    }

    let text_of = |key: &str| {
        msg.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match msg.get("kind").and_then(Value::as_str) {
        Some("page") => {
            return Ok(PageMessage::Page {
                url: text_of("url"),
                title: text_of("title"),
            });
        }
        Some("boot") => {
            return Ok(PageMessage::Boot {
                via: text_of("via"),
                url: text_of("url"),
            });
        }
        _ => {}
    }

    let id = msg
        .get("id")
        .and_then(Value::as_u64)
        .ok_or(Ignored::Unrecognized)?;
    if msg.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        let text = match msg.get("result") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => "ok".to_string(),
        };
        Ok(PageMessage::Result {
            id,
            text,
            is_error: false,
        })
    } else {
        let text = msg
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown error")
            .to_string();
        Ok(PageMessage::Result {
            id,
            text,
            is_error: true,
        })
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub fn make_page_ipc_handler(svc: Rc<BrowserService>) -> impl Fn(Request<String>) + 'static {
    move |request: Request<String>| match parse(request.body(), svc.token()) {
        Ok(PageMessage::Page { url, title }) => svc.set_page(&url, &title),
        Ok(PageMessage::Boot { via, url }) => {
            eprintln!("[page_ipc] runtime booted via={via} url={url}");
            svc.note_runtime_boot();
        }
        Ok(PageMessage::Result { id, text, is_error }) => svc.on_script_result(id, &text, is_error),
        Err(Ignored::BadToken) => eprintln!("[page_ipc] ignored message with bad token"),
        Err(Ignored::NotJson) => eprintln!("[page_ipc] ignored message: not valid JSON"),
        Err(Ignored::Unrecognized) => eprintln!("[page_ipc] ignored message: unrecognized format"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TOKEN: &str = "secret-token";

    fn parse_json(v: Value) -> Result<PageMessage, Ignored> {
        parse(&v.to_string(), TOKEN)
    }

    #[test]
    fn ok_result_with_a_string_is_passed_through() {
        let m = parse_json(json!({ "t": TOKEN, "id": 3, "ok": true, "result": "hello" }));
        assert_eq!(
            m,
            Ok(PageMessage::Result {
                id: 3,
                text: "hello".into(),
                is_error: false
            })
        );
    }

    #[test]
    fn ok_result_that_is_not_a_string_is_serialized() {
        let m = parse_json(json!({ "t": TOKEN, "id": 3, "ok": true, "result": { "a": 1 } }));
        assert_eq!(
            m,
            Ok(PageMessage::Result {
                id: 3,
                text: r#"{"a":1}"#.into(),
                is_error: false
            })
        );
    }

    #[test]
    fn ok_result_without_a_value_says_ok() {
        let m = parse_json(json!({ "t": TOKEN, "id": 3, "ok": true }));
        assert_eq!(
            m,
            Ok(PageMessage::Result {
                id: 3,
                text: "ok".into(),
                is_error: false
            })
        );
    }

    #[test]
    fn boot_message_reports_the_channel_and_url() {
        let m = parse_json(
            json!({ "t": TOKEN, "kind": "boot", "via": "webview2", "url": "https://a.com/" }),
        );
        assert_eq!(
            m,
            Ok(PageMessage::Boot {
                via: "webview2".into(),
                url: "https://a.com/".into()
            })
        );
    }

    #[test]
    fn boot_message_with_a_bad_token_is_ignored() {
        let m = parse(
            &json!({ "t": "wrong", "kind": "boot", "via": "ipc" }).to_string(),
            TOKEN,
        );
        assert_eq!(m, Err(Ignored::BadToken));
    }

    #[test]
    fn failure_carries_the_error_text() {
        let m = parse_json(json!({ "t": TOKEN, "id": 4, "ok": false, "error": "no such ref" }));
        assert_eq!(
            m,
            Ok(PageMessage::Result {
                id: 4,
                text: "no such ref".into(),
                is_error: true
            })
        );
    }

    #[test]
    fn failure_without_text_and_a_missing_ok_flag_are_errors() {
        let expected = Ok(PageMessage::Result {
            id: 4,
            text: "unknown error".into(),
            is_error: true,
        });
        assert_eq!(
            parse_json(json!({ "t": TOKEN, "id": 4, "ok": false })),
            expected
        );
        assert_eq!(parse_json(json!({ "t": TOKEN, "id": 4 })), expected);
    }

    #[test]
    fn page_report_carries_url_and_title() {
        let m = parse_json(
            json!({ "t": TOKEN, "kind": "page", "url": "https://a.com/", "title": "A" }),
        );
        assert_eq!(
            m,
            Ok(PageMessage::Page {
                url: "https://a.com/".into(),
                title: "A".into()
            })
        );
    }

    #[test]
    fn page_report_with_missing_fields_uses_empty_strings() {
        let m = parse_json(json!({ "t": TOKEN, "kind": "page" }));
        assert_eq!(
            m,
            Ok(PageMessage::Page {
                url: String::new(),
                title: String::new()
            })
        );
    }

    #[test]
    fn wrong_or_missing_token_is_rejected_even_for_valid_messages() {
        assert_eq!(
            parse_json(json!({ "t": "guess", "id": 1, "ok": true })),
            Err(Ignored::BadToken)
        );
        assert_eq!(
            parse_json(json!({ "id": 1, "ok": true })),
            Err(Ignored::BadToken)
        );
        assert_eq!(
            parse_json(json!({ "t": 123, "kind": "page" })),
            Err(Ignored::BadToken)
        );
    }

    #[test]
    fn message_without_a_numeric_id_is_unrecognized() {
        assert_eq!(
            parse_json(json!({ "t": TOKEN })),
            Err(Ignored::Unrecognized)
        );
        assert_eq!(
            parse_json(json!({ "t": TOKEN, "id": "7", "ok": true })),
            Err(Ignored::Unrecognized)
        );
        assert_eq!(
            parse_json(json!({ "t": TOKEN, "id": -1, "ok": true })),
            Err(Ignored::Unrecognized)
        );
    }

    #[test]
    fn garbage_is_not_json() {
        assert_eq!(parse("not json", TOKEN), Err(Ignored::NotJson));
        assert_eq!(parse("", TOKEN), Err(Ignored::NotJson));
    }
}
