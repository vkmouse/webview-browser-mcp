//! Linux（WebKitGTK）專用的部分。
//!
//! WebKitGTK 沒有 DevTools 協定，但 engine 只會用到三個指令，所以在 `cdp` 裡翻譯成 WebKit 的做法，
//! 回傳的 JSON 和 Chromium / WebView2 的一樣：
//!
//! * `Runtime.evaluate`         → `evaluate_script_with_callback`，包成 `{"result":{"type","value"}}`
//! * `Page.captureScreenshot`   → `webkit_web_view_get_snapshot`，縮小後編成 JPEG，回 `{"data":"<base64>"}`
//! * `Input.dispatchMouseEvent` → 合成 GDK 滑鼠事件直接送給 WebView（不是 JS 的假事件，`isTrusted` 為 true）
//!
//! 所有函式都只在主執行緒（GTK 的執行緒）呼叫，結果一律用 `UserEvent::Cdp` 丟回主迴圈，
//! 不在 GTK 的回呼裡直接重入 `BrowserService`。

use base64::Engine;
use gtk::gdk;
use gtk::glib::translate::{FromGlibPtrFull, ToGlibPtr};
use gtk::prelude::*;
use serde_json::{json, Value};
use tao::event_loop::EventLoopProxy;
use webkit2gtk::{SnapshotOptions, SnapshotRegion, WebViewExt};
use wry::{WebView, WebViewExtUnix};

use crate::browser::domain::events::UserEvent;

/// 在 GTK 初始化之前呼叫。
///
/// 這兩個旗標讓 WebKitGTK 在沒有 GPU 的環境（Xvfb、容器、遠端桌面）不會畫面空白或崩潰。
/// 使用者自己設過就尊重他的設定。
pub fn prepare_process() {
    for (key, value) in [
        ("WEBKIT_DISABLE_DMABUF_RENDERER", "1"),
        ("WEBKIT_DISABLE_COMPOSITING_MODE", "1"),
    ] {
        if std::env::var_os(key).is_none() {
            std::env::set_var(key, value);
        }
    }
}

/// 沒有圖形顯示時 GTK 會直接 panic；先檢查，給一個看得懂的錯誤。
pub fn check_display() -> Result<(), String> {
    let has = |key: &str| {
        std::env::var_os(key)
            .map(|v| !v.is_empty())
            .unwrap_or(false)
    };
    if has("DISPLAY") || has("WAYLAND_DISPLAY") {
        Ok(())
    } else {
        Err(
            "找不到圖形顯示（DISPLAY 沒有設定）。沒有桌面的機器請先啟動虛擬桌面，\
             例如 `Xvfb :1 -screen 0 1280x800x24 &`，再設 `DISPLAY=:1`。"
                .to_string(),
        )
    }
}

pub fn can_go_back(w: &WebView) -> bool {
    w.webview().can_go_back()
}

/// 沒有上一頁時，WebKit 的 `go_back` 什麼都不會做。
pub fn go_back(w: &WebView) -> Result<(), String> {
    w.webview().go_back();
    Ok(())
}

/// 把 engine 的 DevTools 協定指令翻譯成 WebKit 的做法；不認得的指令回錯誤。
pub fn cdp(
    w: &WebView,
    proxy: &EventLoopProxy<UserEvent>,
    id: u64,
    method: &str,
    params: &str,
) -> Result<(), String> {
    let params: Value =
        serde_json::from_str(params).map_err(|e| format!("bad parameters for {method}: {e}"))?;
    match method {
        "Runtime.evaluate" => runtime_evaluate(w, proxy, id, &params),
        "Page.captureScreenshot" => capture_screenshot(w, proxy, id, &params),
        "Input.dispatchMouseEvent" => dispatch_mouse_event(w, proxy, id, &params),
        other => Err(format!("{other} is not supported with WebKitGTK")),
    }
}

fn send(proxy: &EventLoopProxy<UserEvent>, id: u64, result: Result<String, String>) {
    let _ = proxy.send_event(UserEvent::Cdp { id, result });
}

// ---------------------------------------------------------------- Runtime.evaluate

fn runtime_evaluate(
    w: &WebView,
    proxy: &EventLoopProxy<UserEvent>,
    id: u64,
    params: &Value,
) -> Result<(), String> {
    let expression = params["expression"]
        .as_str()
        .ok_or("Runtime.evaluate needs an expression")?;
    let proxy = proxy.clone();
    w.evaluate_script_with_callback(expression, move |raw| {
        send(&proxy, id, Ok(evaluate_result(&raw)));
    })
    .map_err(|e| e.to_string())
}

/// wry 回來的是腳本結果的 JSON 文字；空字串代表腳本出錯或沒有回傳值。
/// 包成 Chromium 的 `Runtime.evaluate` 結果格式，engine 才能一樣地解析。
fn evaluate_result(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(value) => {
            let kind = match &value {
                Value::String(_) => "string",
                Value::Number(_) => "number",
                Value::Bool(_) => "boolean",
                Value::Null => "object",
                _ => "object",
            };
            json!({ "result": { "type": kind, "value": value } }).to_string()
        }
        Err(_) => json!({
            "result": { "type": "undefined" },
            "exceptionDetails": { "text": "the script failed or returned no value" },
        })
        .to_string(),
    }
}

// ---------------------------------------------------------------- Page.captureScreenshot

fn capture_screenshot(
    w: &WebView,
    proxy: &EventLoopProxy<UserEvent>,
    id: u64,
    params: &Value,
) -> Result<(), String> {
    let quality = params["quality"].as_u64().unwrap_or(70).clamp(1, 100) as u8;
    let scale = params["clip"]["scale"]
        .as_f64()
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0)
        .min(1.0);
    let proxy = proxy.clone();
    w.webview().snapshot(
        SnapshotRegion::Visible,
        SnapshotOptions::NONE,
        None::<&gtk::gio::Cancellable>,
        move |surface| {
            let result = surface
                .map_err(|e| format!("snapshot failed: {e}"))
                .and_then(|s| encode_snapshot(s, scale, quality))
                .map(|data| json!({ "data": data }).to_string());
            send(&proxy, id, result);
        },
    );
    Ok(())
}

fn encode_snapshot(
    surface: gtk::cairo::Surface,
    scale: f64,
    quality: u8,
) -> Result<String, String> {
    let mut image = gtk::cairo::ImageSurface::try_from(surface)
        .map_err(|_| "the snapshot is not an image surface".to_string())?;
    match image.format() {
        gtk::cairo::Format::ARgb32 | gtk::cairo::Format::Rgb24 => {}
        other => return Err(format!("unsupported snapshot format {other:?}")),
    }
    let (width, height, stride) = (image.width(), image.height(), image.stride());
    if width <= 0 || height <= 0 || stride <= 0 {
        return Err("the snapshot is empty".to_string());
    }
    let (width, height, stride) = (width as u32, height as u32, stride as usize);
    let rgb = {
        let data = image
            .data()
            .map_err(|e| format!("cannot read the snapshot: {e}"))?;
        bgra_to_rgb(&data, width, height, stride)
    };
    let buffer = image::RgbImage::from_raw(width, height, rgb)
        .ok_or("the snapshot has an unexpected size")?;

    let (out_w, out_h) = scaled_size(width, height, scale);
    let buffer = if (out_w, out_h) == (width, height) {
        buffer
    } else {
        image::imageops::resize(&buffer, out_w, out_h, image::imageops::FilterType::Triangle)
    };

    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
        .encode(
            buffer.as_raw(),
            out_w,
            out_h,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("cannot encode the snapshot: {e}"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(jpeg))
}

/// 縮小後的像素大小；至少 1x1。
fn scaled_size(width: u32, height: u32, scale: f64) -> (u32, u32) {
    let scale = scale.clamp(0.0, 1.0);
    let f = |v: u32| ((v as f64 * scale).round() as u32).max(1);
    (f(width), f(height))
}

/// cairo 的 ARGB32 在 little-endian 上每個像素是 B、G、R、A，而且已經乘過 alpha。
/// 疊在白底上變成不透明的 RGB（網頁截圖沒畫到的地方是透明的）。
fn bgra_to_rgb(data: &[u8], width: u32, height: u32, stride: usize) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for row in 0..height as usize {
        let line = &data[row * stride..row * stride + width as usize * 4];
        for px in line.as_chunks::<4>().0 {
            let white = 255 - px[3];
            rgb.push(px[2].saturating_add(white));
            rgb.push(px[1].saturating_add(white));
            rgb.push(px[0].saturating_add(white));
        }
    }
    rgb
}

// ---------------------------------------------------------------- Input.dispatchMouseEvent

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mouse {
    Move,
    Press,
    Release,
}

fn parse_mouse(kind: &str) -> Option<Mouse> {
    match kind {
        "mouseMoved" => Some(Mouse::Move),
        "mousePressed" => Some(Mouse::Press),
        "mouseReleased" => Some(Mouse::Release),
        _ => None,
    }
}

fn dispatch_mouse_event(
    w: &WebView,
    proxy: &EventLoopProxy<UserEvent>,
    id: u64,
    params: &Value,
) -> Result<(), String> {
    let kind = params["type"]
        .as_str()
        .and_then(parse_mouse)
        .ok_or("unsupported mouse event type")?;
    let x = params["x"].as_f64().ok_or("the mouse event needs x")?;
    let y = params["y"].as_f64().ok_or("the mouse event needs y")?;

    let webview = w.webview();
    let widget: &gtk::Widget = webview.upcast_ref();
    if kind == Mouse::Press {
        widget.grab_focus();
    }
    synthesize_mouse(widget, kind, x, y)?;
    send(proxy, id, Ok("{}".to_string()));
    Ok(())
}

/// 合成一個 GDK 滑鼠事件，直接送給 WebView。座標是 CSS 像素（WebView 左上角為原點），
/// 縮放比例 1 時就是 GTK 的邏輯像素。
fn synthesize_mouse(widget: &gtk::Widget, kind: Mouse, x: f64, y: f64) -> Result<(), String> {
    let window = widget
        .window()
        .ok_or("the browser view has no window yet")?;
    let pointer = window
        .display()
        .default_seat()
        .and_then(|seat| seat.pointer())
        .ok_or("no pointer device is available")?;

    // WebView 沒有自己的 GdkWindow 時，事件座標要換成相對於它所在視窗的位置。
    let (wx, wy) = if widget.has_window() {
        (x, y)
    } else {
        let a = widget.allocation();
        (x + f64::from(a.x()), y + f64::from(a.y()))
    };
    let (_, ox, oy) = window.origin();
    let (root_x, root_y) = (f64::from(ox) + wx, f64::from(oy) + wy);
    let time = (gtk::glib::real_time() / 1000) as u32;

    // SAFETY: `gdk_event_new` 配出一個完整的事件；下面只填它自己那個型別的欄位。
    // window 多拿一個參考（事件釋放時會放掉）；device 用 `gdk_event_set_device`，它自己會處理參考。
    // 事件交給 `gdk::Event`，由它負責釋放。
    let event = unsafe {
        let ty = match kind {
            Mouse::Move => gdk::ffi::GDK_MOTION_NOTIFY,
            Mouse::Press => gdk::ffi::GDK_BUTTON_PRESS,
            Mouse::Release => gdk::ffi::GDK_BUTTON_RELEASE,
        };
        let raw = gdk::ffi::gdk_event_new(ty);
        let win_ptr = {
            let p: *mut gdk::ffi::GdkWindow = window.to_glib_none().0;
            gtk::glib::gobject_ffi::g_object_ref(p as *mut _);
            p
        };
        match kind {
            Mouse::Move => {
                let e = &mut (*raw).motion;
                e.window = win_ptr;
                e.send_event = 1;
                e.time = time;
                e.x = wx;
                e.y = wy;
                e.x_root = root_x;
                e.y_root = root_y;
                e.state = 0;
            }
            Mouse::Press | Mouse::Release => {
                let e = &mut (*raw).button;
                e.window = win_ptr;
                e.send_event = 1;
                e.time = time;
                e.x = wx;
                e.y = wy;
                e.x_root = root_x;
                e.y_root = root_y;
                e.button = 1;
                // 放開的那一刻，左鍵還算是按著的狀態。
                e.state = if kind == Mouse::Release {
                    gdk::ffi::GDK_BUTTON1_MASK
                } else {
                    0
                };
            }
        }
        let device: *mut gdk::ffi::GdkDevice = pointer.to_glib_none().0;
        gdk::ffi::gdk_event_set_device(raw, device);
        gdk::ffi::gdk_event_set_source_device(raw, device);
        gdk::Event::from_glib_full(raw)
    };

    widget.event(&event);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_string_result_is_wrapped_like_chromium_does() {
        let v: Value = serde_json::from_str(&evaluate_result("\"{\\\"w\\\":1}\"")).unwrap();
        assert_eq!(v["result"]["type"], "string");
        assert_eq!(v["result"]["value"], "{\"w\":1}");
        assert!(v.get("exceptionDetails").is_none());
    }

    #[test]
    fn numbers_and_booleans_keep_their_type() {
        let v: Value = serde_json::from_str(&evaluate_result("12")).unwrap();
        assert_eq!(
            (v["result"]["type"].as_str(), v["result"]["value"].as_i64()),
            (Some("number"), Some(12))
        );
        let v: Value = serde_json::from_str(&evaluate_result("true")).unwrap();
        assert_eq!(v["result"]["type"], "boolean");
    }

    #[test]
    fn an_empty_answer_means_the_script_failed() {
        let v: Value = serde_json::from_str(&evaluate_result("")).unwrap();
        assert!(v.get("exceptionDetails").is_some());
    }

    #[test]
    fn scaled_size_never_collapses_to_zero() {
        assert_eq!(scaled_size(1000, 500, 1.0), (1000, 500));
        assert_eq!(scaled_size(1000, 500, 0.5), (500, 250));
        assert_eq!(scaled_size(3, 2, 0.01), (1, 1));
    }

    #[test]
    fn pixels_are_reordered_and_composited_over_white() {
        // 兩個像素，stride 比一列的資料多 4 個位元組（要被略過）。
        let data = [
            10, 20, 30, 255, // B G R A：不透明 → R30 G20 B10
            0, 0, 0, 0, // 全透明 → 白色
            9, 9, 9, 9, // padding
        ];
        assert_eq!(
            bgra_to_rgb(&data, 2, 1, 12),
            vec![30, 20, 10, 255, 255, 255]
        );
    }

    #[test]
    fn only_the_three_mouse_events_the_engine_sends_are_known() {
        assert_eq!(parse_mouse("mouseMoved"), Some(Mouse::Move));
        assert_eq!(parse_mouse("mousePressed"), Some(Mouse::Press));
        assert_eq!(parse_mouse("mouseReleased"), Some(Mouse::Release));
        assert_eq!(parse_mouse("mouseWheel"), None);
    }
}
