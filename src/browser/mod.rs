//! 瀏覽器功能：一個真實的瀏覽器視窗，透過 MCP（stdio）把 `browser_*` 工具提供給 client。
//!
//! 視窗上方是 Vue 狀態面板（`browser-ui/`），下方是瀏覽器（Windows 用 WebView2、Linux 用 WebKitGTK）。
//! 工具以 `browser_` 為前綴（例如 `browser_navigate`、`browser_snapshot`），
//! 由 `bridge` 在 stdio 這端接住 `tools/call`，轉給視窗的主迴圈執行。
//!
//! * `tools`        工具註冊表（`tools/list`、逾時、活動紀錄摘要的唯一來源）
//! * `bridge`      stdio（tokio）↔ 視窗主迴圈的橋：發工具呼叫、等結果、逐一排隊
//! * `engine/`      工具呼叫的生命週期與換頁狀態機（`navigation.rs` 是純邏輯）、
//!                  `service.rs` 負責照順序執行狀態機算出的動作
//! * `page_runtime/` 注入網頁的 runtime.js，以及網頁回報訊息的解析與驗證
//! * `domain/`      各層共用的資料型別、文字小工具，以及視窗版面（面板展開 / 折疊）的純計算
//! * `ui_bridge`    Rust ↔ Vue 面板的橋（指令的解析與分派所有平台都編譯，掛上 WebView 的部分限 Windows / Linux）
//!
//! 以下只在 Windows 與 Linux 編譯（需要 wry / tao）：
//!
//! * `window`       建立視窗與兩個 WebView，並在主執行緒跑事件迴圈
//! * `host`         engine 對外的真實實作（WebView、計時執行緒、把結果交回 bridge）
//! * `shell/`       內嵌前端檔案的 custom protocol、把版面轉成 wry 的 `Rect`
//! * `platform/`    兩個平台的差異（上一頁、截圖 / 座標點擊）集中在這裡：
//!                  Windows 直接送 DevTools 協定給 WebView2；Linux 沒有 DevTools 協定，
//!                  改用 WebKitGTK 的 snapshot 與合成的 GDK 滑鼠事件，翻譯成同樣的結果格式
//!
//! WebView 只能在主執行緒操作，所以整個 `engine` 用 `Rc` / `RefCell`、只活在主執行緒；
//! tokio 那邊只透過 `bridge` 丟事件進去、等結果出來。

// 其他平台（沒有視窗）只編譯純邏輯與測試，GUI 專用的部分沒有人呼叫。
#![cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]

pub mod domain;
pub mod engine;
pub mod bridge;
pub mod page_runtime;
pub mod tools;

#[cfg(any(windows, target_os = "linux"))]
pub mod host;
#[cfg(any(windows, target_os = "linux"))]
pub mod platform;
#[cfg(any(windows, target_os = "linux"))]
pub mod shell;
pub mod ui_bridge;
#[cfg(any(windows, target_os = "linux"))]
pub mod window;
