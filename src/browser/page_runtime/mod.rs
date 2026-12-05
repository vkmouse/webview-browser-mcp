//! 注入瀏覽器 WebView 每個頁面的 runtime.js，以及驗證用的隨機暗號。
//!
//! * `runtime.js`：在網頁裡執行工具（snapshot / click / ...）並回報結果。
//! * `ipc.rs`：Rust 這端接收 runtime.js 回報的訊息。

pub mod ipc;

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

const RUNTIME_JS: &str = include_str!("runtime.js");

/// runtime.js 裡要換成暗號的佔位字串。
const TOKEN_PLACEHOLDER: &str = "__MCP_TOKEN__";

/// 隨機暗號。網頁回報結果時必須帶上，避免網頁內容偽造回應。
pub fn new_token() -> String {
    let a = RandomState::new().build_hasher().finish();
    let b = RandomState::new().build_hasher().finish();
    format!("{a:016x}{b:016x}")
}

/// 要注入每個頁面的完整腳本（已把暗號放進去）。
pub fn injected_script(token: &str) -> String {
    RUNTIME_JS.replace(TOKEN_PLACEHOLDER, token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::engine::navigation::NAV_ACK;

    #[test]
    fn token_is_32_hex_chars_and_differs_each_time() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn injected_script_contains_the_token_and_no_placeholder() {
        let token = "0123456789abcdef0123456789abcdef";
        let js = injected_script(token);
        assert!(js.contains(&format!("const TOKEN = '{token}';")));
        assert!(!js.contains(TOKEN_PLACEHOLDER));
    }

    #[test]
    fn runtime_js_declares_the_token_placeholder_once_as_a_constant() {
        let decl = format!("const TOKEN = '{TOKEN_PLACEHOLDER}';");
        assert_eq!(RUNTIME_JS.matches(&decl).count(), 1);
    }

    #[test]
    fn runtime_js_uses_the_same_nav_ack_as_rust() {
        let decl = format!("const NAV_ACK = '{NAV_ACK}';");
        assert!(
            RUNTIME_JS.contains(&decl),
            "runtime.js 的 NAV_ACK 要跟 browser/navigation.rs 一致，否則 go_back 會把暗號當成結果直接回給 Claude"
        );
    }
}
