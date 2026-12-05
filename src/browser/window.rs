//! 建立視窗與兩個 WebView，並在主執行緒跑事件迴圈（Windows 與 Linux 共用）。
//!
//! 兩個平台的差別只有三處：WebView 掛在哪裡（Windows 是視窗的子視窗；Linux 是視窗裡的一個
//! `gtk::Fixed`）、面板內嵌網址的形式、登入彈出視窗怎麼處理。
//!
//! 視窗上方是 Vue 狀態面板，下方是瀏覽網頁的 WebView。stdio 那邊（tokio 執行緒）
//! 透過 `ToolBridge` 把工具呼叫丟進這裡的事件迴圈，結果再經 `WryHost::respond` 交回 bridge。
//!
//! 所有會失敗的步驟（視窗、WebView2 環境、兩個 WebView）都集中在 `BrowserApp::create`，
//! 失敗時 `main` 會印出原因並以非 0 結束，不裝作成功。

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder};
use tao::window::{Window, WindowBuilder};
#[cfg(target_os = "linux")]
use wry::WebViewBuilderExtUnix;
use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebViewBuilder};

use crate::browser::domain::events::UserEvent;
use crate::browser::domain::models::AppInfo;
use crate::browser::domain::settings::BrowserSettings;
use crate::browser::engine::service::BrowserService;
use crate::browser::bridge::ToolBridge;
use crate::browser::host::WryHost;
use crate::browser::{page_runtime, shell, ui_bridge};

const WINDOW_TITLE: &str = "webview-browser-mcp";
const INITIAL_WIDTH: u32 = 1280;
const INITIAL_HEIGHT: u32 = 900;

/// Windows 上，註冊的 custom protocol "app" 實際是 http://app.localhost/ 這個網址。
#[cfg(windows)]
const UI_URL: &str = "http://app.localhost/";
/// Linux（和 macOS）上，custom protocol 就是 app://localhost/。
#[cfg(target_os = "linux")]
const UI_URL: &str = "app://localhost/";

/// 建不起 WebView 時，提示使用者缺了什麼。
#[cfg(windows)]
const MISSING_RUNTIME_HINT: &str = "缺少 WebView2 Runtime？";
#[cfg(target_os = "linux")]
const MISSING_RUNTIME_HINT: &str = "缺少 libwebkit2gtk-4.1 或沒有圖形顯示（DISPLAY）？";

/// 允許保留 `window.opener` 的登入彈出視窗網域。網頁內容不可信，所以只放行明確列出的網址前綴，
/// 不做子字串比對，避免 `accounts.google.com.example.com` 之類的網址混過去。
///
/// 只有 Windows 真的開出彈出視窗；Linux 的 wry 沒有對應的做法，一律改在同一個視窗開啟。
#[cfg(windows)]
const TRUSTED_LOGIN_POPUP_PREFIXES: &[&str] = &[
    "https://accounts.google.com/",
    "https://accounts.google.com?",
];

#[cfg(windows)]
fn is_trusted_login_popup(url: &str) -> bool {
    TRUSTED_LOGIN_POPUP_PREFIXES
        .iter()
        .any(|prefix| url.starts_with(prefix))
        || url == "https://accounts.google.com"
}

/// Linux：在視窗預設的垂直容器裡放一個 `gtk::Fixed`，兩個 WebView 都掛在它上面。
/// 位置與大小由 `host` 用 `set_bounds` 指定。
#[cfg(target_os = "linux")]
fn linux_container(window: &Window) -> Result<gtk::Fixed, String> {
    use gtk::prelude::*;
    use tao::platform::unix::WindowExtUnix;

    let vbox = window
        .default_vbox()
        .ok_or_else(|| "無法取得視窗的 GTK 容器".to_string())?;
    let fixed = gtk::Fixed::new();
    vbox.pack_start(&fixed, true, true, 0);
    fixed.show_all();
    Ok(fixed)
}

/// 建好的瀏覽器視窗。只能留在建立它的主執行緒（裡面有 `Rc`、WebView）。
pub struct BrowserApp {
    event_loop: EventLoop<UserEvent>,
    window: Window,
    /// 要活得跟 WebView 一樣久。
    web_context: WebContext,
    svc: Rc<BrowserService>,
    host: Rc<WryHost>,
    bridge: Arc<ToolBridge>,
}

impl BrowserApp {
    /// 建立視窗、WebView2 環境、上方面板與下方瀏覽器。
    pub fn create(settings: BrowserSettings, data_dir: PathBuf) -> Result<BrowserApp, String> {
        let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
        let proxy = event_loop.create_proxy();

        let window = WindowBuilder::new()
            .with_title(WINDOW_TITLE)
            .with_inner_size(LogicalSize::new(INITIAL_WIDTH, INITIAL_HEIGHT))
            .build(&event_loop)
            .map_err(|e| format!("無法建立視窗：{e}"))?;
        // Linux：兩個 WebView 要放進一個 gtk::Fixed，才能各自指定位置與大小。
        #[cfg(target_os = "linux")]
        let fixed = linux_container(&window)?;

        // 登入狀態、cookie 都放在這個資料夾，面板和瀏覽器共用同一份 WebView 環境。
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| format!("無法建立瀏覽器資料夾 {}：{e}", data_dir.display()))?;
        log!("[browser] 瀏覽器資料夾：{}", data_dir.display());
        let mut web_context = WebContext::new(Some(data_dir.clone()));

        // stdio 執行緒把事件丟進主迴圈的出口。EventLoopProxy 用 Mutex 包起來，
        // 不去依賴它本身是不是 Sync。回 false 代表主迴圈已經不在了。
        let post_proxy = Mutex::new(proxy.clone());
        let bridge = ToolBridge::new(settings.vision, move |event| match post_proxy.lock() {
            Ok(p) => p.send_event(event).is_ok(),
            Err(_) => false,
        });

        let token = page_runtime::new_token();
        let host = Rc::new(WryHost::new(proxy.clone(), bridge.clone()));
        let svc = Rc::new(BrowserService::new(
            AppInfo {
                name: env!("CARGO_PKG_NAME").to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                data_dir: data_dir.display().to_string(),
            },
            token.clone(),
            host.clone(),
            settings,
        ));

        // 面板預設展開（不跨次記住折疊狀態）；之後折疊 / 縮放都由 host 用目前的高度重算。
        let size = window.inner_size().to_logical::<u32>(window.scale_factor());
        let (ui_rect, browser_rect) = shell::layout::split(size.width, size.height, false);

        // 上方：Vue 面板。它的 IPC 指令交給 ui_bridge 處理，內嵌的前端檔案也只註冊在這個 webview。
        let ui_builder = WebViewBuilder::new_with_web_context(&mut web_context)
            .with_id("ui")
            .with_bounds(ui_rect)
            .with_custom_protocol("app".into(), shell::protocol::shell_protocol_handler)
            .with_ipc_handler(ui_bridge::make_ipc_handler(svc.clone()))
            // 面板不准離開自己的網址，避免有人把它導到別的網站後拿到面板的權限。
            .with_navigation_handler(|url| url.starts_with(UI_URL.trim_end_matches('/')))
            .with_url(UI_URL);
        #[cfg(windows)]
        let ui = ui_builder.build_as_child(&window);
        #[cfg(target_os = "linux")]
        let ui = ui_builder.build_gtk(&fixed);
        let ui = ui.map_err(|e| format!("無法建立面板 WebView（{MISSING_RUNTIME_HINT}）：{e}"))?;

        // 下方：真正瀏覽網頁的 webview。網頁內容不可信，只會進到 page_runtime::ipc 的 handler。
        let browser_builder = WebViewBuilder::new_with_web_context(&mut web_context)
            .with_id("browser")
            .with_bounds(browser_rect)
            .with_initialization_script(page_runtime::injected_script(&token))
            .with_ipc_handler(page_runtime::ipc::make_page_ipc_handler(svc.clone()))
            .with_on_page_load_handler({
                let svc = svc.clone();
                move |event, url| match event {
                    PageLoadEvent::Started => svc.on_load_started(&url),
                    PageLoadEvent::Finished => svc.on_load_finished(&url),
                }
            })
            // 登入用的彈出視窗（例如 Google 登入）必須是真正的彈出視窗，才能用 window.opener 把結果傳回來，
            // 所以（Windows）只放行白名單裡的登入網域。其他網站的彈出視窗不另開，改丟回主迴圈，在同一個視窗開啟。
            .with_new_window_req_handler({
                let popup_proxy = Mutex::new(proxy);
                move |url, _features| {
                    #[cfg(windows)]
                    if is_trusted_login_popup(&url) {
                        return NewWindowResponse::Allow;
                    }
                    if let Ok(p) = popup_proxy.lock() {
                        let _ = p.send_event(UserEvent::OpenUrl(url));
                    }
                    NewWindowResponse::Deny
                }
            });
        // Windows 先載入 about:blank。Linux 不能這樣做：WebKitGTK 的 about:blank 載入事件會晚到，
        // 引擎會把它誤認成第一個 navigate 的「頁面載好了」，所以 Linux 一開始不載入任何網址。
        #[cfg(windows)]
        let browser_builder = browser_builder.with_url("about:blank");
        #[cfg(windows)]
        let browser = browser_builder.build_as_child(&window);
        #[cfg(target_os = "linux")]
        let browser = browser_builder.build_gtk(&fixed);
        let browser = browser.map_err(|e| format!("無法建立瀏覽器 WebView：{e}"))?;

        host.attach(ui, browser);
        // 讓 host 記住初始大小：之後面板折疊時才知道要用多大的視窗重新分配。
        host.set_layout(size.width, size.height);

        Ok(BrowserApp {
            event_loop,
            window,
            web_context,
            svc,
            host,
            bridge,
        })
    }

    /// 在主執行緒跑視窗的事件迴圈；`serve` 在另一條執行緒執行（stdio 的 MCP 迴圈），
    /// 它結束後視窗跟著收工。視窗被關掉時整個程式結束（tao 的 `run` 不會返回）。
    pub fn run<F>(self, serve: F) -> !
    where
        F: FnOnce(Arc<ToolBridge>) + Send + 'static,
    {
        let BrowserApp {
            event_loop,
            window,
            web_context,
            svc,
            host,
            bridge,
        } = self;

        // 視窗和 webview 都建好了，才開始接 stdio 的工具呼叫。
        let shutdown_proxy = event_loop.create_proxy();
        std::thread::spawn(move || {
            serve(bridge);
            let _ = shutdown_proxy.send_event(UserEvent::Shutdown);
        });
        log!("[browser] 視窗已就緒");

        event_loop.run(move |event, _target, control_flow| {
            // web_context 要活得跟 webview 一樣久。
            let _ = &web_context;
            *control_flow = ControlFlow::Wait;

            match event {
                Event::UserEvent(UserEvent::ToolCall {
                    rpc_id,
                    name,
                    args,
                }) => svc.handle_tool_call(rpc_id, &name, &args),
                Event::UserEvent(UserEvent::OpenUrl(url)) => svc.open_url(&url),
                Event::UserEvent(UserEvent::Cdp { id, result }) => svc.on_cdp_result(id, result),
                Event::UserEvent(UserEvent::Timeout(id)) => svc.on_timeout(id),
                Event::UserEvent(UserEvent::Shutdown) => {
                    log!("[browser] stdio 已結束，關閉視窗");
                    *control_flow = ControlFlow::Exit;
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    log!("[browser] 視窗被關閉，程式結束");
                    *control_flow = ControlFlow::Exit;
                }
                Event::WindowEvent {
                    event: WindowEvent::Resized(size),
                    ..
                } => {
                    let logical = size.to_logical::<u32>(window.scale_factor());
                    if logical.width > 0 && logical.height > 0 {
                        host.set_layout(logical.width, logical.height);
                    }
                }
                _ => {}
            }
        })
    }
}
