//! 瀏覽器服務：把純邏輯的 `BrowserCore` 接到外面的世界。
//!
//! `BrowserCore`（navigation.rs）只回傳一串 `Action`，自己什麼都不做。這裡負責
//! 「照順序把 Action 做完」，所有真正對外的事都經過 `Host`。
//!
//! 所以這個檔案不寫 stdout、不碰 wry、不開執行緒。正式的 `Host` 在 `host.rs`，
//! 測試用的假 `Host` 在下面，換頁、排隊、逾時、失敗回報整條路徑都能在沒有視窗的
//! 情況下測試。
//!
//! 重入：wry 在我們呼叫它的當下，可能同步觸發 handler（例如 `load_url` 立刻回呼
//! `on_load_started`）。所以絕不能在持有 `core` 的 borrow 時呼叫 `Host`，下面的
//! `dispatch` 一定先放掉 borrow 才執行 Action。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use serde_json::Value;

use super::navigation::{Action, BrowserCore};
use crate::browser::domain::models::{AppInfo, StateSnapshot};
use crate::browser::domain::settings::BrowserSettings;

/// 服務對外界的所有需求。方法都用 `&self`：實作可能同時被 handler 重入。
pub trait Host {
    /// 叫瀏覽器 WebView 載入網址。
    fn load_url(&self, url: &str) -> Result<(), String>;
    /// 叫瀏覽器 WebView 重新整理。
    fn reload(&self) -> Result<(), String>;
    /// 瀏覽器 WebView 目前有沒有上一頁（用 WebView 自己的歷程判斷）。
    fn can_go_back(&self) -> bool;
    /// 叫瀏覽器 WebView 回上一頁；沒有上一頁時什麼都不做。
    fn go_back(&self) -> Result<(), String>;
    /// 上方面板折疊（只剩工具列）或展開，重新分配上下兩個 WebView 的大小。
    fn set_panel_collapsed(&self, collapsed: bool);
    /// 在網頁裡執行 JS。
    fn eval(&self, js: &str) -> Result<(), String>;
    /// 對 WebView2 下一個 DevTools 協定指令（`params` 是 JSON 字串）。結果是非同步的：
    /// 之後在主執行緒呼叫 `BrowserService::on_cdp_result(id, ..)`。
    fn cdp(&self, id: u64, method: &str, params: &str) -> Result<(), String>;
    /// 把完整狀態推給 UI 面板。
    fn push_state(&self, state: &StateSnapshot);
    /// 把一個工具呼叫的結果回給 Claude。
    fn respond(&self, rpc_id: &Value, text: &str, is_error: bool);
    /// 把一個工具呼叫的結果連同一張圖片（base64）回給 Claude。
    fn respond_image(&self, rpc_id: &Value, text: &str, mime: &str, data: &str);
    /// `secs` 秒之後呼叫 `BrowserService::on_timeout(id)`（要回到主執行緒）。
    fn start_timer(&self, id: u64, secs: u64);
}

pub struct BrowserService {
    app: AppInfo,
    token: String,
    host: Rc<dyn Host>,
    core: RefCell<BrowserCore>,
    /// 從上一次頁面開始載入以來，runtime.js 有沒有回報過「啟動完成」（boot 訊息）。
    /// 工具逾時時用來區分「runtime 根本沒啟動」和「runtime 有啟動但沒回應」。
    runtime_booted: Cell<bool>,
    /// 同一段時間內有沒有收到 runtime.js 的 page 訊息（網址 / 標題變了）。
    /// 只拿來寫 log：舊頁面來不及送出的訊息也可能讓它變成 true，所以不能當成「runtime 已啟動」。
    page_reported: Cell<bool>,
}

impl BrowserService {
    pub fn new(app: AppInfo, token: String, host: Rc<dyn Host>, settings: BrowserSettings) -> Self {
        BrowserService {
            app,
            token,
            host,
            core: RefCell::new(BrowserCore::new(settings)),
            runtime_booted: Cell::new(false),
            page_reported: Cell::new(false),
        }
    }

    /// runtime.js 回報啟動了（`window.__mcp` 已經定義）。
    pub fn note_runtime_boot(&self) {
        self.runtime_booted.set(true);
        self.core.borrow_mut().set_runtime_missing(false);
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn push_state(&self) {
        let mut state = self.core.borrow().state(self.app.clone());
        // 能不能上一頁要問 WebView 才知道，所以在推送前才填；此時已經放掉 `core` 的 borrow。
        state.can_go_back = self.host.can_go_back();
        self.host.push_state(&state);
    }

    pub fn handle_tool_call(&self, rpc_id: Value, name: &str, args: &Value) {
        self.dispatch(|core| core.handle_tool_call(rpc_id, name, args));
    }

    pub fn open_url(&self, raw: &str) {
        self.dispatch(|core| core.open_url(raw));
    }

    /// 使用者在面板工具列輸入網址、按 Enter。網址的正規化與白名單在 `BrowserCore::user_navigate`。
    pub fn user_navigate(&self, raw: &str) {
        self.dispatch(|core| core.user_navigate(raw));
    }

    pub fn user_reload(&self) {
        self.dispatch(|core| core.user_reload());
    }

    /// 沒有上一頁時什麼都不做（面板的按鈕那時也是停用的，這裡再擋一次，避免狀態來不及更新時誤動作）。
    pub fn user_go_back(&self) {
        if self.host.can_go_back() {
            self.dispatch(|core| core.user_go_back());
        }
    }

    /// 面板折疊 / 展開。版面由 host 依「目前的」面板高度重新分配。
    pub fn set_panel_collapsed(&self, collapsed: bool) {
        self.host.set_panel_collapsed(collapsed);
    }

    pub fn on_timeout(&self, id: u64) {
        // 先放掉 core 的 borrow 再 log / dispatch（見檔頭「重入」的說明）。
        let pending = self.core.borrow().has_pending(id);
        if pending {
            eprintln!(
                "[timeout] job {id} got no answer in time; since last load start: runtime_booted={} page_reported={}",
                self.runtime_booted.get(),
                self.page_reported.get()
            );
        }
        self.dispatch(|core| core.on_timeout(id));
    }

    pub fn on_load_started(&self, url: &str) {
        self.runtime_booted.set(false);
        self.page_reported.set(false);
        // 新頁面的 runtime.js 回報啟動之前，都當成它還沒啟動（見 `BrowserCore::set_runtime_missing`）。
        self.core.borrow_mut().set_runtime_missing(true);
        eprintln!("[load] started url={url}");
        self.dispatch(|core| core.on_load_started(url));
    }

    pub fn on_load_finished(&self, url: &str) {
        eprintln!(
            "[load] finished url={url} runtime_booted={} page_reported={}",
            self.runtime_booted.get(),
            self.page_reported.get()
        );
        self.dispatch(|core| core.on_load_finished(url));
    }

    pub fn set_page(&self, url: &str, title: &str) {
        self.page_reported.set(true);
        self.dispatch(|core| core.set_page(url, title));
    }

    pub fn on_script_result(&self, id: u64, text: &str, is_error: bool) {
        self.dispatch(|core| core.on_script_result(id, text, is_error));
    }

    /// DevTools 協定指令（截圖、座標點擊）有結果了。
    pub fn on_cdp_result(&self, id: u64, result: Result<String, String>) {
        self.dispatch(|core| core.on_cdp_result(id, result));
    }

    /// 借 `core` 只到算出 Action 為止，放掉 borrow 之後才執行（原因見檔頭的重入說明）。
    fn dispatch(&self, f: impl FnOnce(&mut BrowserCore) -> Vec<Action>) {
        let actions = f(&mut self.core.borrow_mut());
        self.execute(actions);
    }

    /// 依序執行。載入 / 執行失敗時，把失敗回報給核心，它產生的後續 Action
    /// 插在最前面，在剩下的 Action 之前先做完。
    fn execute(&self, actions: Vec<Action>) {
        let mut queue: VecDeque<Action> = actions.into();
        while let Some(action) = queue.pop_front() {
            let follow_up = match action {
                Action::LoadUrl { id, url } => match self.host.load_url(&url) {
                    Ok(()) => None,
                    Err(e) => {
                        if id.is_none() {
                            eprintln!("[popup] navigation failed: {e}");
                        }
                        Some(self.dispatch_failure(|core| core.navigation_failed(id, &e)))
                    }
                },
                Action::Reload { id } => match self.host.reload() {
                    Ok(()) => None,
                    Err(e) => Some(self.dispatch_failure(|core| core.navigation_failed(id, &e))),
                },
                Action::GoBack => match self.host.go_back() {
                    Ok(()) => None,
                    Err(e) => Some(self.dispatch_failure(|core| core.navigation_failed(None, &e))),
                },
                Action::Eval { id, js } => match self.host.eval(&js) {
                    Ok(()) => None,
                    Err(e) => Some(self.dispatch_failure(|core| core.eval_failed(id, &e))),
                },
                Action::Cdp { id, method, params } => {
                    match self.host.cdp(id, &method, &params.to_string()) {
                        Ok(()) => None,
                        Err(e) => Some(self.dispatch_failure(|core| core.eval_failed(id, &e))),
                    }
                }
                Action::Respond {
                    rpc_id,
                    text,
                    is_error,
                } => {
                    self.host.respond(&rpc_id, &text, is_error);
                    None
                }
                Action::RespondImage {
                    rpc_id,
                    text,
                    mime,
                    data,
                } => {
                    self.host.respond_image(&rpc_id, &text, &mime, &data);
                    None
                }
                Action::StartTimer { id, secs } => {
                    self.host.start_timer(id, secs);
                    None
                }
                Action::PushState => {
                    self.push_state();
                    None
                }
            };
            if let Some(more) = follow_up {
                for a in more.into_iter().rev() {
                    queue.push_front(a);
                }
            }
        }
    }

    /// 不執行 Action，而是還給 `execute` 排進佇列。
    fn dispatch_failure(&self, f: impl FnOnce(&mut BrowserCore) -> Vec<Action>) -> Vec<Action> {
        f(&mut self.core.borrow_mut())
    }
}

#[cfg(test)]
mod tests;
