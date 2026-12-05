//! 瀏覽器工具註冊表：所有瀏覽器工具的「唯一來源」（對外名稱是這裡的名字加上 `browser_` 前綴，見 `bridge`）。
//!
//! `tools/list` 的清單、工具該怎麼處理（`kind`）、活動紀錄的參數摘要（`summary`）、
//! 逾時（`timeout_secs`）都從 `TOOLS` 這張表讀，不用在多個地方各改一次。
//!
//! 新增工具的步驟：
//! 1. 在下面寫 `schema`，需要的話再寫 `summary` / `timeout_secs`
//!    （沒特別需求就用 `no_summary` / `default_timeout`）。
//! 2. 在 `TOOLS` 加一筆。
//! 3. 如果 `kind` 是 `Script`，到 `page_runtime/runtime.js` 的 `tools` 物件補同名的
//!    `async` 函式（忘了補的話，下面的 `every_script_tool_has_a_js_handler` 測試會失敗）。

use serde_json::{json, Value};

use crate::browser::domain::text::one_line;

/// 一般工具等待結果的時間上限（秒）。
pub const DEFAULT_TIMEOUT_SECS: u64 = 10;

/// 工具是怎麼執行的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    /// 換頁型：Rust 直接叫 WebView 載入網址，載入完成才回報。
    Navigate,
    /// 換頁型：Rust 直接叫 WebView 重新整理，載入完成才回報。
    Reload,
    /// 腳本型：把指令交給網頁裡的 runtime.js 執行，等它回報結果。
    /// `waits_nav` 為 true 表示執行後預期會換頁（例如 go_back），
    /// 要等頁面載入完成才算結束。
    Script { waits_nav: bool },
    /// 視覺型：直接對 WebView2 下 DevTools 協定指令，擷取畫面並以圖片回傳。
    Screenshot,
    /// 視覺型：依最近一張截圖的座標，用 DevTools 協定送出真正的滑鼠點擊。
    ClickAt,
}

pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    /// 參數的 JSON Schema（給 `tools/list` 用）。
    pub schema: fn() -> Value,
    pub kind: ToolKind,
    /// 這次呼叫要等幾秒才算逾時。
    pub timeout_secs: fn(&Value) -> u64,
    /// 參數摘要，顯示在 UI 的活動紀錄上（單行）。
    pub summary: fn(&Value) -> String,
    /// 做完之後可以自動附上最新的 snapshot（參數 `snapshot` 可以逐次開關，預設值見 `BrowserSettings`）。
    /// 只有會改變頁面的工具才有；snapshot / get_text / wait_for 本來就是讀取，不需要。
    pub auto_snapshot: bool,
    /// 選配的「視覺」工具（截圖、座標點擊）：只有伺服器設定開啟（`WEBVIEW_BROWSER_VISION=1`）時才會
    /// 出現在 `tools/list`、才能呼叫。
    pub vision: bool,
}

pub fn find(name: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|t| t.name == name)
}

fn default_timeout(_args: &Value) -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn wait_for_timeout(args: &Value) -> u64 {
    let t = args.get("timeout").and_then(Value::as_f64).unwrap_or(10.0);
    let s = args.get("seconds").and_then(Value::as_f64).unwrap_or(0.0);
    // JS 端自己會限制在 60 秒內，這裡只是保險；再多給 15 秒讓結果有時間回來。
    t.max(s).clamp(0.0, 60.0) as u64 + 15
}

fn reference(args: &Value) -> String {
    match args.get("ref") {
        Some(Value::Number(n)) => n.to_string(),
        _ => "?".to_string(),
    }
}

fn no_summary(_args: &Value) -> String {
    String::new()
}

fn navigate_summary(args: &Value) -> String {
    one_line(args.get("url").and_then(Value::as_str).unwrap_or(""), 100)
}

/// snapshot 只有帶 target / depth 時才有摘要（整頁 snapshot 沒有參數可以顯示）。
fn snapshot_summary(args: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(Value::Number(n)) = args.get("target") {
        parts.push(format!("ref {n}"));
    }
    if let Some(Value::Number(n)) = args.get("depth") {
        parts.push(format!("depth {n}"));
    }
    parts.join(", ")
}

/// 搜尋的字串不是機密，直接顯示（太長的截斷）。
fn find_summary(args: &Value) -> String {
    one_line(args.get("query").and_then(Value::as_str).unwrap_or(""), 60)
}

fn click_summary(args: &Value) -> String {
    format!("ref {}", reference(args))
}

/// 刻意不顯示 type_text 輸入的內容，只顯示字數（可能是密碼）。
fn type_text_summary(args: &Value) -> String {
    let chars = args
        .get("text")
        .and_then(Value::as_str)
        .map(|t| t.chars().count())
        .unwrap_or(0);
    let enter = if args.get("submit").and_then(Value::as_bool).unwrap_or(false) {
        " + Enter"
    } else {
        ""
    };
    format!("ref {} ({chars} chars{enter})", reference(args))
}

fn wait_for_summary(args: &Value) -> String {
    if let Some(t) = args.get("text").and_then(Value::as_str) {
        one_line(t, 60)
    } else if let Some(s) = args.get("seconds").and_then(Value::as_f64) {
        format!("{s}s")
    } else {
        String::new()
    }
}

fn scroll_summary(args: &Value) -> String {
    match args.get("ref") {
        Some(Value::Number(n)) => format!("ref {n} into view"),
        _ => args
            .get("direction")
            .and_then(Value::as_str)
            .unwrap_or("down")
            .to_string(),
    }
}

fn click_at_summary(args: &Value) -> String {
    let n = |k: &str| {
        args.get(k)
            .and_then(Value::as_f64)
            .map(|v| v.round().to_string())
    };
    match (n("x"), n("y")) {
        (Some(x), Some(y)) => format!("({x}, {y})"),
        _ => "(?, ?)".to_string(),
    }
}

fn click_at_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "x": { "type": "number", "description": "Horizontal position in pixels of the latest screenshot, counted from its left edge." },
            "y": { "type": "number", "description": "Vertical position in pixels of the latest screenshot, counted from its top edge." }
        },
        "required": ["x", "y"]
    })
}

fn press_key_summary(args: &Value) -> String {
    let key = args.get("key").and_then(Value::as_str).unwrap_or("?");
    match args.get("ref") {
        Some(Value::Number(n)) => format!("{key} on ref {n}"),
        _ => key.to_string(),
    }
}

/// 會改變頁面的工具共用的參數：要不要在結果後面附上最新的 snapshot。
fn snapshot_flag() -> Value {
    json!({
        "type": "boolean",
        "description": "Attach a fresh snapshot of the page to the result. Defaults to false to avoid scanning the whole page after every action. Pass true when you need the updated page contents; otherwise call browser_snapshot separately when needed."
    })
}

fn with_snapshot_flag(mut schema: Value) -> Value {
    schema["properties"]["snapshot"] = snapshot_flag();
    schema
}

fn navigate_schema() -> Value {
    with_snapshot_flag(json!({
        "type": "object",
        "properties": {
            "url": { "type": "string", "description": "Address to open, e.g. https://example.com" }
        },
        "required": ["url"]
    }))
}

fn snapshot_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "max_chars": { "type": "integer", "description": "Maximum characters of page content to return (default 40000)." },
            "depth": { "type": "integer", "minimum": 0, "maximum": 30, "description": "Return a compact outline instead of the full page: sections (nav, main, form, list, table, ...) nested deeper than this many levels are folded into one numbered line. 0 folds every top-level section." },
            "target": { "type": "integer", "description": "Only read the part of the page inside this ref, which can be an element or a folded section from an earlier snapshot. Existing refs stay valid." }
        }
    })
}

fn find_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "maxLength": 200, "description": "Text to look for, ignoring case (plain text, at most 200 characters)." },
            "max_results": { "type": "integer", "minimum": 1, "maximum": 30, "description": "Maximum number of matches to return (default 10)." }
        },
        "required": ["query"]
    })
}

fn click_schema() -> Value {
    with_snapshot_flag(json!({
        "type": "object",
        "properties": {
            "ref": { "type": "integer", "description": "Element number from the latest snapshot." }
        },
        "required": ["ref"]
    }))
}

fn type_text_schema() -> Value {
    with_snapshot_flag(json!({
        "type": "object",
        "properties": {
            "ref": { "type": "integer", "description": "Element number from the latest snapshot." },
            "text": { "type": "string", "description": "Text to enter, or the option to select." },
            "submit": { "type": "boolean", "description": "Press Enter after typing (default false)." }
        },
        "required": ["ref", "text"]
    }))
}

fn get_text_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ref": { "type": "integer", "description": "Element number from the latest snapshot. Omit for the whole page." },
            "max_chars": { "type": "integer", "description": "Maximum characters to return (default 20000)." }
        }
    })
}

fn wait_for_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "text": { "type": "string", "description": "Wait until this text appears." },
            "text_gone": { "type": "string", "description": "Wait until this text is no longer on the page." },
            "seconds": { "type": "number", "description": "Just wait this many seconds (max 60)." },
            "timeout": { "type": "number", "description": "Give up after this many seconds when waiting for text (default 10, max 60)." }
        }
    })
}

fn no_args_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

/// go_back / reload：沒有自己的參數，只有 snapshot 開關。
fn page_change_schema() -> Value {
    with_snapshot_flag(no_args_schema())
}

fn scroll_schema() -> Value {
    with_snapshot_flag(json!({
        "type": "object",
        "properties": {
            "direction": { "type": "string", "enum": ["down", "up", "top", "bottom"], "description": "Where to scroll (default down, about one screen)." },
            "ref": { "type": "integer", "description": "Scroll this element into view instead." }
        }
    }))
}

fn press_key_schema() -> Value {
    with_snapshot_flag(json!({
        "type": "object",
        "properties": {
            "key": { "type": "string", "description": "Key name, e.g. Enter, Tab, Escape, ArrowDown, Backspace, or a single character." },
            "ref": { "type": "integer", "description": "Element number from the latest snapshot to focus first." }
        },
        "required": ["key"]
    }))
}

/// 順序就是 `tools/list` 回給 Claude 的順序。
pub static TOOLS: &[ToolSpec] = &[
    ToolSpec {
        name: "navigate",
        description: "Open a URL in the browser and wait for the page to load. Only http and https are allowed; a missing scheme is added (https, or http for localhost). By default this returns only the navigation result; call snapshot when you need to inspect the page, or pass snapshot=true to append it to this result.",
        schema: navigate_schema,
        kind: ToolKind::Navigate,
        timeout_secs: default_timeout,
        summary: navigate_summary,
        auto_snapshot: true,
        vision: false,
    },
    ToolSpec {
        name: "snapshot",
        description: "Read the current page as text: the visible text plus a numbered list of interactive elements (links, buttons, inputs, selects). The number [ref] is what the other tools use. A full snapshot rebuilds all refs, so take a new one after the page changes. To reduce timeout risk on large or complex pages, avoid repeatedly reading the whole page: pass depth to get a compact outline, then pass target with a section ref to snapshot only that part. If you already have a relevant ref, use target directly. If the output is cut short, a Truncated line at the top says what is missing.",
        schema: snapshot_schema,
        kind: ToolKind::Script { waits_nav: false },
        timeout_secs: default_timeout,
        summary: snapshot_summary,
        auto_snapshot: false,
        vision: false,
    },
    ToolSpec {
        name: "find",
        description: "Search the current page for some text, ignoring case, without reading the whole page. It looks at the visible text and the interactive elements and returns each match with a short excerpt and a [ref]; use the ref with click, scroll, get_text or snapshot target. Returns at most max_results matches (default 10) and says how many there were in total.",
        schema: find_schema,
        kind: ToolKind::Script { waits_nav: false },
        timeout_secs: default_timeout,
        summary: find_summary,
        auto_snapshot: false,
        vision: false,
    },
    ToolSpec {
        name: "click",
        description: "Click the element with the given ref from the latest snapshot. Also use it for checkboxes, radio buttons and links.",
        schema: click_schema,
        kind: ToolKind::Script { waits_nav: false },
        timeout_secs: default_timeout,
        summary: click_summary,
        auto_snapshot: true,
        vision: false,
    },
    ToolSpec {
        name: "type_text",
        description: "Replace the content of a text field with the given text. For a select element, pass the option to choose as the text. Set submit to true to press Enter afterwards (for example to run a search).",
        schema: type_text_schema,
        kind: ToolKind::Script { waits_nav: false },
        timeout_secs: default_timeout,
        summary: type_text_summary,
        auto_snapshot: true,
        vision: false,
    },
    ToolSpec {
        name: "get_text",
        description: "Return the visible text of the whole page or of one element. Use it to read long content that the snapshot would shorten.",
        schema: get_text_schema,
        kind: ToolKind::Script { waits_nav: false },
        timeout_secs: default_timeout,
        summary: no_summary,
        auto_snapshot: false,
        vision: false,
    },
    ToolSpec {
        name: "wait_for",
        description: "Wait until some text appears on the page, until some text disappears, or simply for a number of seconds. Give exactly one of text, text_gone or seconds.",
        schema: wait_for_schema,
        kind: ToolKind::Script { waits_nav: false },
        timeout_secs: wait_for_timeout,
        summary: wait_for_summary,
        auto_snapshot: false,
        vision: false,
    },
    ToolSpec {
        name: "go_back",
        description: "Go back to the previous page in the history.",
        schema: page_change_schema,
        kind: ToolKind::Script { waits_nav: true },
        timeout_secs: default_timeout,
        summary: no_summary,
        auto_snapshot: true,
        vision: false,
    },
    ToolSpec {
        name: "reload",
        description: "Reload the current page and wait for it to load.",
        schema: page_change_schema,
        kind: ToolKind::Reload,
        timeout_secs: default_timeout,
        summary: no_summary,
        auto_snapshot: true,
        vision: false,
    },
    ToolSpec {
        name: "scroll",
        description: "Scroll the page, or bring one element into view. Give either ref or direction.",
        schema: scroll_schema,
        kind: ToolKind::Script { waits_nav: false },
        timeout_secs: default_timeout,
        summary: scroll_summary,
        auto_snapshot: true,
        vision: false,
    },
    ToolSpec {
        name: "press_key",
        description: "Press a key, optionally with modifiers, e.g. Enter, Tab, Escape, ArrowDown, PageDown, Control+a. It goes to the given element, or to the focused element when ref is omitted.",
        schema: press_key_schema,
        kind: ToolKind::Script { waits_nav: false },
        timeout_secs: default_timeout,
        summary: press_key_summary,
        auto_snapshot: true,
        vision: false,
    },
    ToolSpec {
        name: "screenshot",
        description: "Take a screenshot of what the browser window currently shows and return it as an image. Use it for pages that the text snapshot cannot describe (canvas, maps, charts, custom widgets). The image is at most 1280 px on its long edge; positions in it are what browser_click_at expects.",
        schema: no_args_schema,
        kind: ToolKind::Screenshot,
        timeout_secs: default_timeout,
        summary: no_summary,
        auto_snapshot: false,
        vision: true,
    },
    ToolSpec {
        name: "click_at",
        description: "Click at a position in the latest screenshot (x, y in screenshot pixels, origin at the top-left). Sends a real mouse click. If the page was scrolled or resized since that screenshot, it refuses; take a new screenshot first. Prefer click with a ref when the snapshot lists the element.",
        schema: click_at_schema,
        kind: ToolKind::ClickAt,
        timeout_secs: default_timeout,
        summary: click_at_summary,
        auto_snapshot: false,
        vision: true,
    },
];

#[cfg(test)]
mod tests;
