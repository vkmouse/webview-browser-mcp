//! Windows（WebView2）專用的部分。

use tao::event_loop::EventLoopProxy;
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use windows::core::HSTRING;
use wry::{WebView, WebViewExtWindows};

use crate::browser::domain::events::UserEvent;

/// 用 WebView2 自己的歷程判斷有沒有上一頁（跨網站的上一頁也算）。
pub fn can_go_back(w: &WebView) -> bool {
    // 型別讓編譯器從參數推出來，這樣不必再多加 windows crate 的依賴。
    let mut can = Default::default();
    // SAFETY: `can` 在這個呼叫期間一直有效；WebView2 只會在主執行緒（也就是這裡）被呼叫。
    match unsafe { w.webview().CanGoBack(&mut can) } {
        Ok(()) => can.as_bool(),
        // 查不到就讓按鈕可以按；真的沒歷程時 `go_back` 什麼都不會做。
        Err(_) => true,
    }
}

/// 回上一頁；沒有上一頁時，WebView2 的 GoBack 什麼都不會做。
pub fn go_back(w: &WebView) -> Result<(), String> {
    // SAFETY: 同 `can_go_back`。
    unsafe { w.webview().GoBack() }.map_err(|e| e.to_string())
}

/// 對 WebView2 下一個 DevTools 協定指令；結果以 `UserEvent::Cdp` 丟回主迴圈。
pub fn cdp(
    w: &WebView,
    proxy: &EventLoopProxy<UserEvent>,
    id: u64,
    method: &str,
    params: &str,
) -> Result<(), String> {
    // 完成時 WebView2 會在主執行緒呼叫這個處理函式；用事件把結果丟回主迴圈，
    // 才不會在 WebView2 的回呼裡直接重入 BrowserService。
    let proxy = proxy.clone();
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
        move |error_code, result_json| {
            let result = match error_code {
                Ok(()) => Ok(result_json),
                Err(e) => Err(e.to_string()),
            };
            let _ = proxy.send_event(UserEvent::Cdp { id, result });
            Ok(())
        },
    ));
    // SAFETY: 參數字串在呼叫期間有效；WebView2 只會在主執行緒（也就是這裡）被呼叫。
    unsafe {
        w.webview().CallDevToolsProtocolMethod(
            &HSTRING::from(method),
            &HSTRING::from(params),
            &handler,
        )
    }
    .map_err(|e| e.to_string())
}
