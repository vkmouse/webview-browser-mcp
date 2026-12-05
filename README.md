# webview-browser-mcp

一個內建瀏覽器視窗（Windows 用 WebView2、Linux 用 WebKitGTK）的 MCP server，**只走 stdio**。讓 AI 能看見並操作一個真實的瀏覽器：
開網頁、讀頁面、點擊、輸入、截圖。登入狀態會保留，所以可以操作需要登入的網站。

它只是一個普通的 stdio MCP server，不認得任何其他專案：誰來啟動它都一樣
（`claude mcp add`、其他 MCP client，或被某個匯整器當成子行程）。

- 支援 **Windows**（WebView2）與 **Linux**（WebKitGTK，需要 X11 顯示；沒有桌面時可用 Xvfb）。
  其他平台（例如 macOS）只能編純邏輯與跑測試，執行時會直接報錯離開。
- 由 client 啟動、client 結束（stdin 關閉）時視窗一起關閉。
- stdout 只放協定訊息，log 全部走 stderr。

## 建置

**Windows**（Docker 跨編譯）：

```powershell
build.bat      # 建 UI → Docker 跨編譯 → target\x86_64-pc-windows-gnu\release\webview-browser-mcp.exe
```

`WebView2Loader.dll` 要和 exe 放在一起（`build.bat` 會複製）。

**Linux**（Ubuntu 22.04 以上；需要 `libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`libsoup-3.0-dev` 等編譯依賴）：

```bash
(cd browser-ui && npm ci && npm run build)   # 先建 UI；cargo 編譯時會把 browser-ui/dist 內嵌進去
cargo build --release                        # → target/release/webview-browser-mcp
```

## 使用

給本機的 `claude` CLI：

```
claude mcp add --scope user browser -- "D:\tools\webview-browser-mcp.exe" --vision
```

工具名稱在 claude 裡會是 `mcp__browser__browser_navigate` 之類。其他 client 照該 client 的 stdio server 設定方式寫即可：

```json
{ "command": "D:\\tools\\webview-browser-mcp.exe", "args": ["--vision"] }
```

## 設定

旗標優先於環境變數。

| 旗標 | 環境變數 | 預設 | 說明 |
|---|---|---|---|
| `--vision` | `WEBVIEW_BROWSER_VISION=1` | 關 | 提供選配的 `browser_screenshot` / `browser_click_at`。環境變數只有值恰好是 `1` 才算開 |
| `--data-dir <path>` | `WEBVIEW_BROWSER_DATA_DIR` | Windows：`%LOCALAPPDATA%\webview-browser-mcp\browser-data`；Linux：`$XDG_DATA_HOME`（沒有就用 `~/.local/share`）下的 `webview-browser-mcp/browser-data` | 登入狀態 / cookie 資料夾（以上都沒有時用暫存資料夾） |
| `--stdio` | — | — | 接受並忽略（本來就只走 stdio；保留是為了不讓舊的 `claude mcp add` 指令壞掉） |
| `-h`, `--help` | — | — | 顯示說明 |

不認得的旗標會直接報錯，不會默默忽略。

### 從 claude-code-mcp-server 搬過來

| 舊 | 新 |
|---|---|
| `claude-code-mcp-server.exe --stdio` | `webview-browser-mcp.exe` |
| `MCP_BROWSER_VISION=1` | `--vision` 或 `WEBVIEW_BROWSER_VISION=1` |
| `MCP_BROWSER_DATA_DIR` | `--data-dir` 或 `WEBVIEW_BROWSER_DATA_DIR` |
| `MCP_BROWSER_DISABLED=1` | 取消：不想要瀏覽器就不要啟動這個 exe |
| `MCP_TRANSPORT=stdio` | 取消（不需要） |
| 預設資料夾 `%LOCALAPPDATA%\claude-code-mcp-server\browser-data` | `%LOCALAPPDATA%\webview-browser-mcp\browser-data`（要保留登入狀態就用 `--data-dir` 指向舊資料夾，或把舊資料夾搬過來） |

舊的 `MCP_BROWSER_*` 變數**不再讀取**。

**同時開兩個實例**時，請各給不同的 `--data-dir`，否則兩個視窗會搶同一個登入資料夾。

## 工具

同一時間只有一個呼叫進得去瀏覽器，其他的排隊。工具名稱以 `browser_` 為前綴（例如 `browser_snapshot`）。

| 工具 | 用途 |
|---|---|
| `navigate` | 開啟網址，等載入完成 |
| `snapshot` | 把頁面讀成文字：可見文字 + 有編號 `[ref]` 的可互動元素。`depth` 回傳大綱（深度以區塊 nav / main / section / form / list / table 計，更深的摺成一行並給編號）；`target` 只讀某個 ref 底下的內容；輸出被截斷時，最上面會有 `Truncated:` 一行說明少了什麼 |
| `find` | 在目前頁面搜尋文字（不分大小寫、純文字），回傳片段與 ref。查詢最長 200 字、`max_results` 預設 10、上限 30 |
| `click` / `type_text` / `press_key` / `scroll` | 用 ref 操作元素 |
| `go_back` / `reload` | 上一頁 / 重新整理 |
| `get_text` / `wait_for` | 讀長文字 / 等文字出現或消失 |
| `screenshot`、`click_at` | **選配**，需要 `--vision`，預設不出現在工具清單 |

**編號（ref）規則**：整頁 snapshot 會重建全部編號；`target`、`find` 沿用已發出去的編號、只往後新增，
所以先前拿到的 ref 不會悄悄指到別的元素。大綱模式只有被摺起來的區塊和互動元素有編號，不替所有節點編號（避免增加 token）。

**動作後附 snapshot**：navigate / click / type_text / press_key / scroll / go_back / reload 都有 `snapshot` 參數。
**預設不附**（只回傳動作結果，省 token）；傳 `snapshot: true` 才會附上最新的 snapshot，附之前會先等頁面穩定
（載入完成且畫面約 0.3 秒沒變動，上限 2.5 秒）。

### 截圖與座標點擊（選配）

給文字 snapshot 描述不了的頁面（canvas、地圖、圖表、自訂元件）。

- `screenshot`：回傳目前視窗畫面，JPEG（品質 70），長邊最多 1280 像素；超過大小上限（base64 約 1.4 MB）時會自動降畫質、縮小重拍一次，還是太大就回錯誤。
- `click_at(x, y)`：座標是**最近一張截圖的像素**，左上角為原點；送出的是真正的滑鼠事件。
  沒拍過截圖、座標超出圖片、或截圖之後頁面被捲動 / 視窗縮放過，都會拒絕並要求重拍。
- **螢幕縮放（DPI）**：不用猜縮放比例。截圖前先量視窗的 CSS 大小與 `devicePixelRatio`，截圖後從圖片檔頭讀出實際像素大小，
  用「圖片像素 → CSS 像素」的比例換算；DevTools 的滑鼠座標本來就是 CSS 像素。
  `node src/browser/page_runtime/check/vision.mjs` 會在 100% / 150% / 200% 縮放下驗證這件事。
- 回應是 MCP 的 `image` content（base64 + mimeType）；大小由引擎限制。工具逾時 30 秒，橋接層再多等 20 秒。
  client 端自己對圖片的限制不在這個程式控制範圍內。
- 瀏覽器視窗被最小化或完全遮住時，截圖可能拿不到畫面或逾時。

## 程式結構

```
src/
├── main.rs        視窗（主執行緒）+ stdio（另一條執行緒）
├── stdio.rs       stdio MCP 迴圈：initialize / ping / tools/list / tools/call
├── config.rs      旗標與環境變數
├── models.rs      JSON-RPC 小工具
└── browser/
    ├── bridge.rs  stdio 執行緒 ↔ 視窗主迴圈的橋（ToolBridge）
    ├── tools.rs   工具註冊表（唯一來源）
    ├── engine/    引擎：工具邏輯（純邏輯，不碰 WebView）
    ├── host.rs    engine 對外的真實實作（WebView、計時執行緒）
    ├── window.rs  視窗與事件迴圈
    ├── platform/  Windows（WebView2）與 Linux（WebKitGTK）的差異
    └── …          domain/、page_runtime/、shell/、ui_bridge.rs（各層用途見 browser/mod.rs 開頭的文件註解）
browser-ui/        Vue 狀態面板（build 後內嵌進 exe）
```

行數較多的單元測試放在各模組旁的 `<模組>/tests.rs`（例如 `engine/navigation/tests.rs`），其餘留在檔案內的 `mod tests`。

## 開發

- 測試：`cargo test`（Linux / Windows 都能跑；要先 `npm run build` 產生 `browser-ui/dist`）。
- 靜態檢查：`cargo clippy --all-targets`、`cargo fmt --check`、`(cd browser-ui && npm run type-check)`。
- Windows 專用的部分在 Linux 上可用 `cargo check --target x86_64-pc-windows-gnu --tests` 檢查
  （需要先 `npm run build` 產生 `browser-ui/dist`，`include_dir!` 要用）。
- 頁面內的 `runtime.js` 有用 Edge 實測的檢查：`node src/browser/page_runtime/check/run.mjs`（找不到 Edge 時設 `BROWSER_PATH`）。
