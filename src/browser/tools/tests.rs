use super::*;
use std::collections::HashSet;

/// runtime.js 的原始碼，用來檢查每個腳本型工具都有對應的 handler。
const RUNTIME_JS: &str = include_str!("../page_runtime/runtime.js");

#[test]
fn tool_names_are_unique() {
    let names: HashSet<_> = TOOLS.iter().map(|t| t.name).collect();
    assert_eq!(names.len(), TOOLS.len());
}

#[test]
fn find_known_and_unknown() {
    assert_eq!(find("click").map(|t| t.name), Some("click"));
    assert!(find("nope").is_none());
    assert!(find("").is_none());
}

#[test]
fn every_tool_has_description_and_object_schema() {
    for t in TOOLS {
        assert!(!t.description.is_empty(), "{} has no description", t.name);
        let schema = (t.schema)();
        assert_eq!(
            schema["type"], "object",
            "{} schema must be an object",
            t.name
        );
    }
}

#[test]
fn required_fields_exist_in_properties() {
    for t in TOOLS {
        let schema = (t.schema)();
        let Some(required) = schema.get("required").and_then(Value::as_array) else {
            continue;
        };
        for field in required {
            let field = field.as_str().unwrap();
            assert!(
                schema["properties"].get(field).is_some(),
                "{}: required field {field} is not in properties",
                t.name
            );
        }
    }
}

#[test]
fn every_script_tool_has_a_js_handler() {
    for t in TOOLS {
        if matches!(t.kind, ToolKind::Script { .. }) {
            let handler = format!("async {}(", t.name);
            assert!(
                RUNTIME_JS.contains(&handler),
                "tool `{}` is a Script tool but runtime.js has no `{handler}` handler",
                t.name
            );
        }
    }
}

#[test]
fn native_tools_are_not_expected_in_js() {
    // navigate / reload 由 Rust 直接做，runtime.js 不該有同名 handler。
    for t in TOOLS {
        if !matches!(t.kind, ToolKind::Script { .. }) {
            let handler = format!("async {}(", t.name);
            assert!(
                !RUNTIME_JS.contains(&handler),
                "{} should not be in runtime.js",
                t.name
            );
        }
    }
}

#[test]
fn registry_entries_have_object_schemas() {
    for spec in TOOLS {
        assert!(!spec.name.is_empty());
        assert!(!spec.description.is_empty());
        assert_eq!((spec.schema)()["type"], "object", "{}", spec.name);
    }
    assert_eq!(TOOLS[0].name, "navigate");
}

#[test]
fn go_back_waits_for_navigation_but_others_do_not() {
    for t in TOOLS {
        if let ToolKind::Script { waits_nav } = t.kind {
            assert_eq!(waits_nav, t.name == "go_back", "{}", t.name);
        }
    }
}

#[test]
fn type_text_summary_never_leaks_the_text() {
    let s = (find("type_text").unwrap().summary)(&json!({
        "ref": 3, "text": "hunter2", "submit": true
    }));
    assert!(!s.contains("hunter2"));
    assert_eq!(s, "ref 3 (7 chars + Enter)");
}

#[test]
fn type_text_summary_counts_chars_not_bytes() {
    let s = (find("type_text").unwrap().summary)(&json!({ "ref": 1, "text": "密碼" }));
    assert_eq!(s, "ref 1 (2 chars)");
}

#[test]
fn summaries_for_other_tools() {
    let sum = |name: &str, args: Value| (find(name).unwrap().summary)(&args);
    assert_eq!(sum("click", json!({ "ref": 12 })), "ref 12");
    assert_eq!(sum("click", json!({})), "ref ?");
    assert_eq!(
        sum("navigate", json!({ "url": "https://a.com" })),
        "https://a.com"
    );
    assert_eq!(sum("press_key", json!({ "key": "Enter" })), "Enter");
    assert_eq!(
        sum("press_key", json!({ "key": "Tab", "ref": 4 })),
        "Tab on ref 4"
    );
    assert_eq!(sum("scroll", json!({})), "down");
    assert_eq!(sum("scroll", json!({ "direction": "top" })), "top");
    assert_eq!(sum("scroll", json!({ "ref": 9 })), "ref 9 into view");
    assert_eq!(sum("wait_for", json!({ "text": "Done" })), "Done");
    assert_eq!(sum("wait_for", json!({ "seconds": 2.5 })), "2.5s");
    assert_eq!(sum("snapshot", json!({})), "");
    assert_eq!(sum("snapshot", json!({ "target": 7 })), "ref 7");
    assert_eq!(sum("snapshot", json!({ "depth": 2 })), "depth 2");
    assert_eq!(
        sum("snapshot", json!({ "target": 7, "depth": 1 })),
        "ref 7, depth 1"
    );
}

/// runtime.js 裡的整數常數（`const NAME = 123;`），用來檢查 schema 寫的上限和實作一致。
fn js_const(name: &str) -> i64 {
    let key = format!("const {name} = ");
    let start = RUNTIME_JS
        .find(&key)
        .unwrap_or_else(|| panic!("runtime.js has no `{key}`"))
        + key.len();
    RUNTIME_JS[start..]
        .split(';')
        .next()
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[test]
fn find_requires_a_query_and_its_limits_match_runtime_js() {
    let schema = (find("find").unwrap().schema)();
    assert_eq!(schema["required"], json!(["query"]));
    assert_eq!(
        schema["properties"]["query"]["maxLength"],
        js_const("FIND_QUERY_MAX")
    );
    assert_eq!(schema["properties"]["max_results"]["minimum"], 1);
    assert_eq!(
        schema["properties"]["max_results"]["maximum"],
        js_const("FIND_RESULTS_MAX")
    );
}

#[test]
fn find_summary_shows_the_query_and_it_is_not_a_page_changing_tool() {
    let sum = |args: Value| (find("find").unwrap().summary)(&args);
    assert_eq!(sum(json!({ "query": "Add to cart" })), "Add to cart");
    assert_eq!(sum(json!({})), "");
    // 太長的截成 60 個字再加一個 …
    let long = sum(json!({ "query": "x".repeat(500) }));
    assert_eq!(long.chars().count(), 61);
    assert!(long.ends_with('…'));
    assert!(!find("find").unwrap().auto_snapshot);
}

#[test]
fn snapshot_offers_depth_and_target_without_requiring_them() {
    let schema = (find("snapshot").unwrap().schema)();
    assert_eq!(schema["properties"]["depth"]["type"], "integer");
    assert_eq!(schema["properties"]["target"]["type"], "integer");
    assert_eq!(
        schema["properties"]["depth"]["maximum"],
        js_const("DEPTH_MAX")
    );
    assert!(schema.get("required").is_none());
}

#[test]
fn page_changing_tools_accept_the_snapshot_flag_and_the_others_do_not() {
    let changing = [
        "navigate",
        "click",
        "type_text",
        "go_back",
        "reload",
        "scroll",
        "press_key",
    ];
    for t in TOOLS {
        assert_eq!(t.auto_snapshot, changing.contains(&t.name), "{}", t.name);
        let schema = (t.schema)();
        let prop = schema["properties"].get("snapshot");
        assert_eq!(prop.is_some(), t.auto_snapshot, "{}", t.name);
        if let Some(p) = prop {
            assert_eq!(p["type"], "boolean", "{}", t.name);
        }
    }
}

#[test]
fn the_snapshot_flag_is_never_required() {
    for t in TOOLS.iter().filter(|t| t.auto_snapshot) {
        let schema = (t.schema)();
        let required = schema.get("required").and_then(Value::as_array);
        assert!(
            !required.is_some_and(|r| r.iter().any(|f| f == "snapshot")),
            "{}",
            t.name
        );
    }
}

#[test]
fn default_timeout_is_the_shared_constant() {
    let t = find("click").unwrap();
    assert_eq!((t.timeout_secs)(&json!({})), DEFAULT_TIMEOUT_SECS);
}

#[test]
fn wait_for_timeout_adds_margin_and_clamps_to_60() {
    let t = find("wait_for").unwrap();
    // 沒給參數：預設等 10 秒 + 15 秒緩衝
    assert_eq!((t.timeout_secs)(&json!({})), 25);
    assert_eq!((t.timeout_secs)(&json!({ "timeout": 20 })), 35);
    // seconds 比預設 timeout 大時取大的
    assert_eq!((t.timeout_secs)(&json!({ "seconds": 40 })), 55);
    // 超過 60 要被夾住
    assert_eq!((t.timeout_secs)(&json!({ "timeout": 500 })), 75);
    assert_eq!(
        (t.timeout_secs)(&json!({ "timeout": -5, "seconds": -1 })),
        15
    );
}

#[test]
fn only_screenshot_and_click_at_are_vision_tools_and_the_switch_covers_exactly_them() {
    let vision: HashSet<&str> = TOOLS.iter().filter(|t| t.vision).map(|t| t.name).collect();
    assert_eq!(vision, HashSet::from(["screenshot", "click_at"]));
    for t in TOOLS {
        // 視覺型的工具一定受 WEBVIEW_BROWSER_VISION 管；沒受開關管的工具不能是視覺型，
        // 否則關掉開關之後還是能呼叫。
        let vision_kind = matches!(t.kind, ToolKind::Screenshot | ToolKind::ClickAt);
        assert_eq!(t.vision, vision_kind, "{}", t.name);
        // 它們不是「改頁面後附 snapshot」那一類。
        if t.vision {
            assert!(!t.auto_snapshot, "{}", t.name);
        }
    }
}

#[test]
fn click_at_requires_numeric_x_and_y_and_screenshot_takes_nothing() {
    let schema = (find("click_at").unwrap().schema)();
    assert_eq!(schema["required"], json!(["x", "y"]));
    assert_eq!(schema["properties"]["x"]["type"], "number");
    assert_eq!(schema["properties"]["y"]["type"], "number");

    let shot = (find("screenshot").unwrap().schema)();
    assert_eq!(shot["type"], "object");
    assert!(shot
        .get("properties")
        .and_then(Value::as_object)
        .is_none_or(|p| p.is_empty()));
    assert!(shot.get("required").is_none());
}

#[test]
fn click_at_summary_shows_the_rounded_position_and_survives_missing_numbers() {
    let sum = |args: Value| (find("click_at").unwrap().summary)(&args);
    assert_eq!(sum(json!({ "x": 10.4, "y": 20.6 })), "(10, 21)");
    assert_eq!(sum(json!({ "x": 5 })), "(?, ?)");
    assert_eq!(sum(json!({ "x": "5", "y": "6" })), "(?, ?)");
}
