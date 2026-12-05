//! webview-browser-mcp：一個內建瀏覽器視窗的 MCP server，**只走 stdio**。
//! Windows 用 WebView2、Linux 用 WebKitGTK（需要 X11 顯示；沒有桌面時可用 Xvfb）。
//!
//! 它只是一個普通的 stdio MCP server：誰來啟動都一樣（`claude mcp add`、其他 MCP client，
//! 或是被某個匯整器當成子行程）。程式本身不認得任何其他專案。
//!
//! 視窗只能在主執行緒操作，所以主執行緒跑視窗的事件迴圈，stdio 的 MCP 迴圈跑在另一條執行緒
//! （見 `browser::window`）；stdin 關閉後視窗跟著收工。
//! 只有 Windows 與 Linux 能開視窗；其他平台只編純邏輯與測試，執行時直接報錯離開。
//!
//! 刻意保留 console subsystem（不加 windows_subsystem = "windows"），
//! 這樣執行時可以直接看到 log（log 一律走 stderr，stdout 只留給協定）。

/// 簡單的 log 巨集：必須定義在 `mod` 宣告之前，子模組才用得到。
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("[{}] {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), format!($($arg)*))
    };
}

mod browser;
mod config;
mod models;
mod stdio;

fn main() {
    #[cfg(target_os = "linux")]
    browser::platform::prepare_process();

    let cfg = match config::parse(std::env::args_os().skip(1), |k| std::env::var_os(k)) {
        Ok(config::Parsed::Run(c)) => c,
        Ok(config::Parsed::Help) => {
            println!("{}", config::USAGE);
            return;
        }
        Err(e) => {
            eprintln!("[startup] {e}");
            std::process::exit(1);
        }
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("cannot start the tokio runtime");

    run(cfg, rt)
}

/// 視窗在主執行緒，stdio 的 MCP 迴圈在另一條執行緒；stdin 關閉後視窗跟著收工。
/// 這個程式只提供瀏覽器工具，視窗建不起來就直接失敗（不要裝作成功）。
/// `run` 不會返回（視窗關閉或 stdio 結束時整個程式結束）。
#[cfg(any(windows, target_os = "linux"))]
fn run(cfg: config::Config, rt: tokio::runtime::Runtime) -> ! {
    log!(
        "webview-browser-mcp 啟動（資料夾 {}，截圖/座標點擊 {}）",
        cfg.data_dir.display(),
        if cfg.vision { "開" } else { "關" }
    );
    #[cfg(target_os = "linux")]
    if let Err(e) = browser::platform::check_display() {
        eprintln!("[startup] {e}");
        std::process::exit(1);
    }
    match browser::window::BrowserApp::create(cfg.browser_settings(), cfg.data_dir.clone()) {
        Ok(app) => app.run(move |bridge| rt.block_on(stdio::serve(bridge))),
        Err(e) => {
            eprintln!("[startup] 瀏覽器視窗無法建立：{e}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn run(_cfg: config::Config, _rt: tokio::runtime::Runtime) -> ! {
    eprintln!("[startup] webview-browser-mcp 只支援 Windows（WebView2）與 Linux（WebKitGTK）。");
    std::process::exit(1);
}
