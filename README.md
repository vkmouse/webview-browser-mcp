# webview-browser-mcp

內建瀏覽器視窗的 **stdio** MCP server，讓 AI 開網頁、讀頁面、點擊、輸入與截圖。
登入狀態會保留，可以操作需要登入的網站。

支援 Windows（WebView2）與 Linux（WebKitGTK，需要 X11 顯示，沒有桌面可用 Xvfb）。

## 建置

Windows（需要 `wsl`、`wslc`）：

```powershell
build.bat     # → target\x86_64-pc-windows-gnu\release\webview-browser-mcp.exe
```

`WebView2Loader.dll` 要和 exe 放在一起。

Linux（Ubuntu 22.04 以上；需要 Node.js，以及 `libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`libsoup-3.0-dev` 等編譯依賴）：

```bash
(cd browser-ui && npm ci && npm run build)
cargo build --release     # → target/release/webview-browser-mcp
```

## 使用

加到 Claude Code：

```bash
claude mcp add --scope user browser -- /path/to/webview-browser-mcp --vision
```

其他 MCP client：

```json
{ "command": "/path/to/webview-browser-mcp", "args": ["--vision"] }
```

要提供給遠端 connector，搭配 [mcp-hub](https://github.com/vkmouse/mcp-hub)。

## 設定

| 旗標 | 環境變數 | 說明 |
|---|---|---|
| `--vision` | `WEBVIEW_BROWSER_VISION=1` | 啟用截圖與座標點擊 |
| `--data-dir <path>` | `WEBVIEW_BROWSER_DATA_DIR` | 登入狀態資料夾 |

資料夾預設在 `%LOCALAPPDATA%\webview-browser-mcp\browser-data`（Windows）或
`~/.local/share/webview-browser-mcp/browser-data`（Linux，有 `XDG_DATA_HOME` 時以它為準）。
同時開兩個實例要用不同的資料夾。

## 工具

名稱以 `browser_` 為前綴：

- 瀏覽：`navigate`、`go_back`、`reload`
- 讀取：`snapshot`、`find`、`get_text`、`wait_for`
- 操作：`click`、`type_text`、`press_key`、`scroll`
- 需要 `--vision`：`screenshot`、`click_at`

操作元素用 `snapshot` 或 `find` 回傳的 `ref`。動作類工具傳 `snapshot: true` 才會附上最新頁面內容。

## 開發

```bash
(cd browser-ui && npm run build && npm run type-check)
cargo test
cargo clippy --all-targets && cargo fmt --check
```
