use include_dir::{include_dir, Dir};
use std::borrow::Cow;
use wry::http::{Request, Response, StatusCode};
use wry::WebViewId;

/// 前端 build 完的 `dist/` 在編譯期打包進執行檔，所以要先 build 前端，Rust 才編得過。
static WEB_DIR: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/browser-ui/dist");

fn mime_type_for(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") {
        "text/javascript; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".ico") {
        "image/x-icon"
    } else {
        "application/octet-stream"
    }
}

/// UI 面板的 custom protocol handler：從內嵌的 `dist/` 提供檔案。
///
/// Windows 上實際網址是 `http://app.localhost/...`，這裡只看 path，所以不受影響。
pub fn shell_protocol_handler(
    _id: WebViewId,
    request: Request<Vec<u8>>,
) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path();
    let rel_path = path.trim_start_matches('/');
    let rel_path = if rel_path.is_empty() {
        "index.html"
    } else {
        rel_path
    };

    match WEB_DIR.get_file(rel_path) {
        Some(file) => {
            let mime = mime_type_for(rel_path);
            Response::builder()
                .status(StatusCode::OK)
                .header("Content-Type", mime)
                .header("Access-Control-Allow-Origin", "*")
                .body(Cow::Borrowed(file.contents()))
                .unwrap_or_else(|_| {
                    Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .body(Cow::Borrowed(&b""[..]))
                        .unwrap()
                })
        }
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Cow::Borrowed(&b"404 Not Found"[..]))
            .unwrap(),
    }
}
