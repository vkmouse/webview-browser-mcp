//! 兩個平台的差異集中在這裡：`host` 只呼叫下面這幾個函式，不直接碰 WebView2 或 WebKitGTK。
//!
//! | 函式 | Windows（WebView2） | Linux（WebKitGTK） |
//! |---|---|---|
//! | `can_go_back` / `go_back` | WebView2 的 `CanGoBack`、`GoBack` | `webkit2gtk::WebView` 的同名方法 |
//! | `cdp` | 直接呼叫 `CallDevToolsProtocolMethod` | 沒有 DevTools 協定，把 engine 會用到的三個指令翻譯成 WebKit 的做法 |
//!
//! engine 只會送出三種協定指令（`Runtime.evaluate`、`Page.captureScreenshot`、
//! `Input.dispatchMouseEvent`），Linux 這邊回傳和 Chromium 一樣的 JSON 格式，所以 engine 與它的測試
//! 兩個平台共用同一份。

#[cfg(target_os = "linux")]
mod webkitgtk;
#[cfg(target_os = "linux")]
pub use webkitgtk::{can_go_back, cdp, check_display, go_back, prepare_process};

#[cfg(windows)]
mod webview2;
#[cfg(windows)]
pub use webview2::{can_go_back, cdp, go_back};
