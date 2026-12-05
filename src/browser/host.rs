//! 正式的 `Host`：用 wry 的兩個 WebView、bridge 和計時執行緒實作。
//!
//! 整個程式只有主執行緒操作 WebView，所以這裡用 `RefCell`。wry 可能在我們呼叫它
//! 的當下同步觸發 handler 而重入這個 Host，所以只用共享 borrow（`borrow()`），
//! 不在呼叫 wry 期間 `borrow_mut()`；唯一的 `borrow_mut()` 是啟動時的 `attach`。

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tao::event_loop::EventLoopProxy;
use wry::WebView;

use crate::browser::domain::events::UserEvent;
use crate::browser::domain::models::StateSnapshot;
use crate::browser::engine::service::Host;
use crate::browser::bridge::ToolBridge;
use crate::browser::platform;
use crate::browser::shell::layout;
use crate::browser::ui_bridge;

pub struct WryHost {
    /// 上方 Vue 面板。
    ui: RefCell<Option<WebView>>,
    /// 下方真正瀏覽網頁的 webview。
    browser: RefCell<Option<WebView>>,
    /// 讓計時執行緒把 `UserEvent::Timeout` 丟回主迴圈。
    proxy: EventLoopProxy<UserEvent>,
    /// 工具結果交回 stdio 那一端的出口。
    bridge: Arc<ToolBridge>,
    /// 視窗目前的內部大小（邏輯像素）。(0, 0) 代表還沒收到過大小，這時先不動版面。
    window_size: Cell<(u32, u32)>,
    /// 上方面板目前是不是折疊的（只剩工具列）。預設展開，不跨次記住。
    panel_collapsed: Cell<bool>,
}

impl WryHost {
    pub fn new(proxy: EventLoopProxy<UserEvent>, bridge: Arc<ToolBridge>) -> Self {
        WryHost {
            ui: RefCell::new(None),
            browser: RefCell::new(None),
            proxy,
            bridge,
            window_size: Cell::new((0, 0)),
            panel_collapsed: Cell::new(false),
        }
    }

    /// 兩個 WebView 建好之後才能放進來（建立過程中 handler 就可能被呼叫，
    /// 所以這兩個欄位一開始是 None，所有用到的地方都要能處理 None）。
    pub fn attach(&self, ui: WebView, browser: WebView) {
        *self.ui.borrow_mut() = Some(ui);
        *self.browser.borrow_mut() = Some(browser);
    }

    /// 視窗大小（邏輯像素）變了：記下來，並用「目前的」面板高度重新切版面。
    pub fn set_layout(&self, width: u32, height: u32) {
        self.window_size.set((width, height));
        self.apply_layout();
    }

    /// 依記住的視窗大小與面板折疊狀態，重新分配上下兩個 WebView 的位置與大小。
    fn apply_layout(&self) {
        let (width, height) = self.window_size.get();
        if width == 0 || height == 0 {
            return;
        }
        let (ui_rect, browser_rect) = layout::split(width, height, self.panel_collapsed.get());
        if let Some(w) = self.ui.borrow().as_ref() {
            let _ = w.set_bounds(ui_rect);
        }
        if let Some(w) = self.browser.borrow().as_ref() {
            let _ = w.set_bounds(browser_rect);
        }
    }

    fn with_browser<T>(
        &self,
        f: impl FnOnce(&WebView) -> Result<T, wry::Error>,
    ) -> Result<T, String> {
        match self.browser.borrow().as_ref() {
            Some(w) => f(w).map_err(|e| e.to_string()),
            None => Err("browser webview not ready".to_string()),
        }
    }
}

impl Host for WryHost {
    fn load_url(&self, url: &str) -> Result<(), String> {
        self.with_browser(|w| w.load_url(url))
    }

    fn reload(&self) -> Result<(), String> {
        self.with_browser(|w| w.reload())
    }

    fn can_go_back(&self) -> bool {
        let guard = self.browser.borrow();
        let Some(w) = guard.as_ref() else {
            return false;
        };
        // 用 WebView 自己的歷程（跨網站的上一頁也算）；各平台的做法在 `platform`。
        platform::can_go_back(w)
    }

    fn go_back(&self) -> Result<(), String> {
        let guard = self.browser.borrow();
        let Some(w) = guard.as_ref() else {
            return Err("browser webview not ready".to_string());
        };
        // 沒有上一頁時什麼都不會做。
        platform::go_back(w)
    }

    fn set_panel_collapsed(&self, collapsed: bool) {
        if self.panel_collapsed.replace(collapsed) != collapsed {
            self.apply_layout();
        }
    }

    fn eval(&self, js: &str) -> Result<(), String> {
        self.with_browser(|w| w.evaluate_script(js))
    }

    fn cdp(&self, id: u64, method: &str, params: &str) -> Result<(), String> {
        let guard = self.browser.borrow();
        let Some(w) = guard.as_ref() else {
            return Err("browser webview not ready".to_string());
        };
        // 結果之後以 `UserEvent::Cdp` 丟回主迴圈（不在平台的回呼裡直接重入 BrowserService）。
        // Windows 直接送 DevTools 協定；Linux 把這幾個指令翻譯成 WebKit 的做法，見 `platform`。
        platform::cdp(w, &self.proxy, id, method, params)
    }

    fn push_state(&self, state: &StateSnapshot) {
        if let Some(ui) = self.ui.borrow().as_ref() {
            ui_bridge::push_to_ui(ui, "state", state);
        }
    }

    fn respond(&self, rpc_id: &Value, text: &str, is_error: bool) {
        self.bridge.complete(rpc_id, text, is_error);
    }

    fn respond_image(&self, rpc_id: &Value, text: &str, mime: &str, data: &str) {
        self.bridge.complete_image(rpc_id, text, mime, data);
    }

    fn start_timer(&self, id: u64, secs: u64) {
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(secs));
            let _ = proxy.send_event(UserEvent::Timeout(id));
        });
    }
}
