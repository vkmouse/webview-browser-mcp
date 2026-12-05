//! 瀏覽器核心：工具呼叫的生命週期 + 換頁狀態機。
//!
//! 這個檔案是「純邏輯」：它不碰 WebView、不寫 stdout、不開執行緒。每個輸入
//! （Claude 呼叫工具、頁面開始/載入完成、逾時……）都回傳一串 `Action`，
//! 由外層（`service.rs`）照順序真的去做，所以整套換頁、排隊、逾時的規則
//! 不需要視窗就能測試（見最下面的測試）。
//!
//! 幾個規則：
//! * 載入中收到的腳本先排隊，載入完成才執行（`Jobs::deferred`）。
//! * 新的換頁會取代舊的：舊的換頁以錯誤結束，排隊中的腳本也一併以錯誤結束。
//! * 同一個呼叫只會回報一次（逾時之後才收到網頁結果會被忽略）。
//! * `go_back` 的腳本只會回 `NAV_ACK`，真正的結果等頁面載入完成才回報。
//! * 會改變頁面的工具（`ToolSpec::auto_snapshot`）做完後不立刻回報，而是接著取一份 snapshot，
//!   兩段結果合在一起才回報（見 `finish` / `start_snapshot`）。動作本身已經成功，所以
//!   snapshot 取不到（出錯、逾時、換頁來不及）時，仍然把動作的結果當成功回報，只加一行說明。

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use super::activity::ActivityLog;
use super::jobs::{Job, Jobs};
use super::page::{is_blank, normalize_url};
use crate::browser::domain::image::jpeg_size_from_base64;
use crate::browser::domain::models::{AppInfo, PageInfo, StateSnapshot};
use crate::browser::domain::settings::BrowserSettings;
use crate::browser::domain::text::limit_text;
use crate::browser::tools::{self, ToolKind};

/// go_back 的腳本回傳這串字，代表換頁已經發出，結果要等載入完成才回報。
/// 要跟 `page_runtime/runtime.js` 的 `NAV_ACK` 一致（`page_runtime` 有測試檢查）。
pub const NAV_ACK: &str = "__navigating__";

/// 截圖的長邊上限（像素）。模型看到的圖片超過這個大小會被平台再縮一次，座標就對不上了，
/// 所以自己先縮到這個大小以內。要跟 `page_runtime/check/vision.mjs` 一致。
pub const VISION_MAX_EDGE: f64 = 1280.0;
const VISION_QUALITY: u32 = 70;
/// 圖片太大時重拍的品質與縮小比例。
const VISION_RETRY_QUALITY: u32 = 50;
const VISION_RETRY_SHRINK: f64 = 0.6;
/// 回給 client 的圖片（base64 字元數）上限。超過就先重拍一次較小的，還是太大才放棄。
pub const VISION_MAX_BASE64: usize = 1_400_000;
/// 量視窗：CSS 像素的大小、螢幕縮放比例與捲動位置。
const MEASURE_JS: &str = "JSON.stringify({w:window.innerWidth,h:window.innerHeight,dpr:window.devicePixelRatio,sx:window.scrollX,sy:window.scrollY})";

/// 截圖當下的視窗（CSS 像素）。
#[derive(Debug, Clone, Copy, PartialEq)]
struct View {
    w: f64,
    h: f64,
    dpr: f64,
    sx: f64,
    sy: f64,
}

impl View {
    fn parse(v: &Value) -> Option<View> {
        let n = |k: &str| v.get(k).and_then(Value::as_f64);
        let view = View {
            w: n("w")?,
            h: n("h")?,
            dpr: n("dpr").filter(|d| *d > 0.0).unwrap_or(1.0),
            sx: n("sx").unwrap_or(0.0),
            sy: n("sy").unwrap_or(0.0),
        };
        (view.w >= 1.0 && view.h >= 1.0).then_some(view)
    }

    /// 同一個畫面（沒有被捲動、沒有被縮放）。差 1 像素以內算同一個，小數捲動位置會有誤差。
    fn same_as(&self, other: &View) -> bool {
        (self.w - other.w).abs() <= 1.0
            && (self.h - other.h).abs() <= 1.0
            && (self.sx - other.sx).abs() <= 1.0
            && (self.sy - other.sy).abs() <= 1.0
    }
}

/// 最近一張截圖：座標點擊要把圖片座標換算回頁面座標，所以要記得當時的視窗與圖片大小。
#[derive(Debug, Clone, Copy)]
struct Shot {
    view: View,
    img_w: u32,
    img_h: u32,
}

#[derive(Debug, Clone, Copy)]
enum VisionStep {
    /// 等 `Runtime.evaluate` 量視窗的結果。
    Measure,
    /// 等 `Page.captureScreenshot`。`attempt` 從 1 開始，最多重拍一次。
    Capture { view: View, scale: f64, quality: u32, attempt: u8 },
    /// 等第 `next` 個滑鼠事件（mouseMoved、mousePressed、mouseReleased）送完。
    Click { next: usize, img_x: f64, img_y: f64, css_x: f64, css_y: f64 },
}

/// 進行中的視覺工具呼叫。`click` 有值代表這是 click_at（圖片座標），沒有就是 screenshot。
struct VisionJob {
    click: Option<(f64, f64)>,
    step: VisionStep,
}

fn cdp(id: u64, method: &str, params: Value) -> Action {
    Action::Cdp {
        id,
        method: method.to_string(),
        params,
    }
}

fn capture_action(id: u64, view: &View, scale: f64, quality: u32) -> Action {
    cdp(
        id,
        "Page.captureScreenshot",
        json!({
            "format": "jpeg",
            "quality": quality,
            "clip": { "x": 0, "y": 0, "width": view.w, "height": view.h, "scale": scale },
        }),
    )
}

const MOUSE_EVENTS: [&str; 3] = ["mouseMoved", "mousePressed", "mouseReleased"];

fn mouse_action(id: u64, index: usize, x: f64, y: f64) -> Action {
    let mut params = json!({ "type": MOUSE_EVENTS[index], "x": x, "y": y });
    if index > 0 {
        params["button"] = json!("left");
        params["clickCount"] = json!(1);
    }
    cdp(id, "Input.dispatchMouseEvent", params)
}

/// 頁面的 runtime.js 沒有啟動時，工具逾時回給 Claude 的訊息。
/// 這時送進頁面的腳本是 `window.__mcp&&...`，會被靜默略過，所以不會有任何回應。
const RUNTIME_MISSING_MSG: &str = "The page runtime did not start on this page, so it cannot be read or controlled here (the site may block injected scripts). Try a different page or site.";

/// 動作結果和附帶的 snapshot 之間的分隔線。
const SNAPSHOT_SEPARATOR: &str = "\n\n--- page snapshot ---\n";

/// 動作已經成功、正在等附帶 snapshot 的呼叫（第二階段）。
struct PendingSnapshot {
    /// 動作本身的結果。snapshot 拿不到時，至少把這個回給 Claude。
    action_text: String,
    /// 取 snapshot 的 JS。`settle` 讓 runtime.js 先等頁面穩定（載入完、畫面不再變動）再取。
    js: String,
    /// JS 已經送進頁面、還沒收到結果。這時如果頁面又開始換頁，結果多半不會回來，要重送。
    sent: bool,
}

/// 核心要求外層去做的事。外層必須「依序」執行。
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// `id` 是發起這次載入的工具呼叫；頁面內的彈出視窗（`target=_blank`）
    /// 與使用者在面板上的操作沒有對應的呼叫，所以是 `None`。
    LoadUrl { id: Option<u64>, url: String },
    /// `id` 的意義同 `LoadUrl`。
    Reload { id: Option<u64> },
    /// 使用者按了面板的「上一頁」。Claude 的 `go_back` 工具是腳本型（在網頁裡呼叫
    /// `history.back()`），這個則直接叫 WebView2 回上一頁。
    GoBack,
    Eval { id: u64, js: String },
    /// 對 WebView2 下一個 DevTools 協定指令（截圖、座標點擊用）；結果之後由
    /// `BrowserCore::on_cdp_result` 收。
    Cdp { id: u64, method: String, params: Value },
    /// 把一個工具呼叫的結果連同一張圖片回給 Claude（`data` 是 base64）。
    RespondImage {
        rpc_id: Value,
        text: String,
        mime: String,
        data: String,
    },
    /// 把一個工具呼叫的結果回給 Claude。
    Respond {
        rpc_id: Value,
        text: String,
        is_error: bool,
    },
    /// `secs` 秒之後要呼叫 `BrowserCore::on_timeout(id)`。
    StartTimer { id: u64, secs: u64 },
    /// 狀態變了，把最新的 `state()` 推給 UI 面板。
    PushState,
}

pub struct BrowserCore {
    settings: BrowserSettings,
    jobs: Jobs,
    loading: bool,
    /// 正在等載入完成才能回報的呼叫（navigate / reload / go_back）。
    nav_waiting: Option<u64>,
    /// 動作做完要附 snapshot 的呼叫（登記時就決定，見 `handle_tool_call`）。
    wants_snapshot: HashSet<u64>,
    /// 動作已經成功、正在等附帶 snapshot 的呼叫。
    snapshots: HashMap<u64, PendingSnapshot>,
    /// 進行中的截圖 / 座標點擊。
    vision: HashMap<u64, VisionJob>,
    /// 最近一張截圖，座標點擊拿它換算座標；換頁後作廢。
    last_shot: Option<Shot>,
    page: PageInfo,
    /// 使用者在工具列輸入的網址被拒絕、或載不起來的原因，給面板顯示（見 `StateSnapshot::nav_error`）。
    nav_error: Option<String>,
    activity: ActivityLog,
    /// 這次載入開始後，頁面裡的 runtime.js 還沒回報過啟動（由 `BrowserService` 維護）。
    /// 為 true 時，「頁面沒有回應」的逾時代表 runtime 根本沒啟動，而不是它卡住了。
    runtime_missing: bool,
}

impl BrowserCore {
    pub fn new(settings: BrowserSettings) -> Self {
        BrowserCore {
            settings,
            jobs: Jobs::default(),
            loading: false,
            nav_waiting: None,
            wants_snapshot: HashSet::new(),
            snapshots: HashMap::new(),
            vision: HashMap::new(),
            last_shot: None,
            page: PageInfo::default(),
            nav_error: None,
            activity: ActivityLog::new(),
            runtime_missing: false,
        }
    }

    /// 外層告知：這次載入之後 runtime.js 有沒有啟動。只影響逾時訊息，不產生 Action。
    pub fn set_runtime_missing(&mut self, missing: bool) {
        self.runtime_missing = missing;
    }

    /// 目前要推給 UI 面板的完整狀態。`can_go_back` 要問 WebView 才知道，這裡先給 `false`，
    /// 由 `BrowserService::push_state` 在推送前補上。
    pub fn state(&self, app: AppInfo) -> StateSnapshot {
        StateSnapshot {
            app,
            page: self.page.clone(),
            loading: self.loading,
            can_go_back: false,
            nav_error: self.nav_error.clone(),
            activity: self.activity.snapshot(),
        }
    }

    pub fn handle_tool_call(&mut self, rpc_id: Value, name: &str, args: &Value) -> Vec<Action> {
        let mut out = Vec::new();

        let Some(spec) = tools::find(name) else {
            out.push(Action::Respond {
                rpc_id,
                text: format!("unknown tool: {name}"),
                is_error: true,
            });
            return out;
        };

        let id = self.jobs.register(rpc_id);
        self.activity.start(id, name, (spec.summary)(args));
        // 每次呼叫的 `snapshot` 參數優先，沒給就照伺服器設定。
        let wants = args
            .get("snapshot")
            .and_then(Value::as_bool)
            .unwrap_or(self.settings.auto_snapshot);
        if spec.auto_snapshot && wants {
            self.wants_snapshot.insert(id);
        }
        out.push(Action::StartTimer {
            id,
            secs: (spec.timeout_secs)(args),
        });
        out.push(Action::PushState);

        match spec.kind {
            ToolKind::Navigate => {
                let raw = args.get("url").and_then(Value::as_str).unwrap_or("");
                match normalize_url(raw) {
                    Ok(url) => {
                        self.begin_navigation(id, Action::LoadUrl { id: Some(id), url }, &mut out)
                    }
                    Err(e) => self.finish(id, &e, true, &mut out),
                }
            }
            ToolKind::Reload => {
                self.begin_navigation(id, Action::Reload { id: Some(id) }, &mut out)
            }
            ToolKind::Screenshot | ToolKind::ClickAt => {
                self.start_vision(id, spec.kind == ToolKind::ClickAt, args, &mut out);
            }
            ToolKind::Script { waits_nav } => {
                if is_blank(&self.page.url) {
                    self.finish(id, "No page is open yet. Call navigate first.", true, &mut out);
                    return out;
                }
                // Value 的 Display 會輸出合法的 JSON，也就是合法的 JS 字面值。
                let js = format!(
                    "window.__mcp&&window.__mcp.run({id},{},{});",
                    Value::from(name),
                    args
                );
                let job = Job { id, js, waits_nav };
                if self.loading {
                    self.jobs.defer(job);
                } else {
                    self.run_job(job, &mut out);
                }
            }
        }
        out
    }

    /// 頁面內的 target=_blank / window.open：在同一個視窗開啟。
    /// 這不是工具呼叫，所以不會登記、也不會影響正在等待的呼叫。
    pub fn open_url(&mut self, raw: &str) -> Vec<Action> {
        match normalize_url(raw) {
            Ok(url) => {
                self.loading = true;
                vec![Action::LoadUrl { id: None, url }, Action::PushState]
            }
            Err(_) => Vec::new(),
        }
    }

    /// 使用者在面板工具列輸入網址、按 Enter。
    ///
    /// 跟頁面內的彈出視窗一樣不是工具呼叫：不登記、不進 AI 操作紀錄，免得跟 Claude 做的事混在一起。
    /// 網址要過 `normalize_url`（補協定、只准 http / https）；被拒絕時完全不碰瀏覽器，
    /// 只把原因放進 `nav_error` 讓面板顯示。
    pub fn user_navigate(&mut self, raw: &str) -> Vec<Action> {
        match normalize_url(raw) {
            Ok(url) => {
                self.nav_error = None;
                let mut out = Vec::new();
                self.begin_user_navigation(Action::LoadUrl { id: None, url }, &mut out);
                out.push(Action::PushState);
                out
            }
            Err(e) => {
                self.nav_error = Some(e);
                vec![Action::PushState]
            }
        }
    }

    /// 使用者按了面板的重新整理。還沒開過任何頁面時沒有東西可以整理，什麼都不做。
    pub fn user_reload(&mut self) -> Vec<Action> {
        if is_blank(&self.page.url) {
            return Vec::new();
        }
        self.nav_error = None;
        let mut out = Vec::new();
        self.begin_user_navigation(Action::Reload { id: None }, &mut out);
        out.push(Action::PushState);
        out
    }

    /// 使用者按了面板的上一頁。呼叫之前外層已經確認 WebView 真的有上一頁（`Host::can_go_back`）。
    ///
    /// 不先把 `loading` 設成 true：真的換頁時，WebView 會自己回報載入開始；
    /// 同一份文件內的上一頁（只改 `#hash`）則不會有載入事件，設了反而永遠等不到結束。
    pub fn user_go_back(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        self.interrupt_for_user(&mut out);
        out.push(Action::GoBack);
        out
    }

    /// `LoadUrl` / `Reload` / `GoBack` 沒辦法啟動（WebView 回錯誤）。
    /// 沒有對應工具呼叫的（彈出視窗、使用者操作）沒人可以回報，改放進 `nav_error` 讓面板顯示。
    pub fn navigation_failed(&mut self, id: Option<u64>, err: &str) -> Vec<Action> {
        let mut out = Vec::new();
        self.loading = false;
        match id {
            Some(id) => self.finish(id, err, true, &mut out),
            None => self.nav_error = Some(err.to_string()),
        }
        out.push(Action::PushState);
        out
    }

    /// `Eval` 沒辦法執行（WebView 回錯誤）。
    pub fn eval_failed(&mut self, id: u64, err: &str) -> Vec<Action> {
        let mut out = Vec::new();
        self.finish(id, err, true, &mut out);
        out
    }

    pub fn on_script_result(&mut self, id: u64, text: &str, is_error: bool) -> Vec<Action> {
        let mut out = Vec::new();
        self.finish(id, text, is_error, &mut out);
        out
    }

    /// 這個呼叫還在等結果嗎？（逾時計時器每個呼叫都會響，已經結束的呼叫不用留紀錄。）
    pub fn has_pending(&self, id: u64) -> bool {
        self.jobs.is_pending(id)
    }

    pub fn on_timeout(&mut self, id: u64) -> Vec<Action> {
        let mut out = Vec::new();
        if !self.jobs.is_pending(id) {
            return out;
        }
        let msg = if self.vision.contains_key(&id) {
            "The browser did not answer the screenshot / click request in time."
        } else if self.snapshots.contains_key(&id) {
            // 動作已經做完了，只是附帶的 snapshot 沒趕上；不能叫 Claude 重做動作。
            if self.jobs.is_deferred(id) {
                self.loading = false;
            }
            "The page did not settle in time. Call snapshot to see it."
        } else if self.jobs.is_deferred(id) {
            // 頁面一直沒載完，之後的指令不要再被它卡住。
            self.loading = false;
            "The page was still loading when the time limit ran out. Try the command again."
        } else if self.nav_waiting == Some(id) {
            // 有些頁面永遠不會觸發載入完成，但通常已經可以用了。
            self.loading = false;
            "The page did not finish loading within the time limit. It may still be usable: try snapshot."
        } else if self.runtime_missing {
            // runtime.js 在這一頁沒有啟動：送進去的腳本（`window.__mcp&&...`）會被靜默略過。
            RUNTIME_MISSING_MSG
        } else {
            "No response from the page within the time limit (it may have failed to load, or it blocks scripts)."
        };
        self.finish(id, msg, true, &mut out);
        self.flush_deferred(&mut out);
        out
    }

    pub fn on_load_started(&mut self, url: &str) -> Vec<Action> {
        self.loading = true;
        self.page.url = url.to_string();
        self.page.title.clear();
        self.nav_error = None;
        // 換頁了，舊截圖上的座標不能再用。
        self.last_shot = None;
        self.requeue_sent_snapshots();
        vec![Action::PushState]
    }

    /// 瀏覽器 WebView 載入完成：回報 navigate / reload / go_back，並執行排隊中的腳本。
    pub fn on_load_finished(&mut self, url: &str) -> Vec<Action> {
        let mut out = Vec::new();
        self.loading = false;
        self.page.url = url.to_string();
        if let Some(id) = self.nav_waiting.take() {
            // 後面會附 snapshot 的話，就不用叫 Claude 再去呼叫 snapshot。
            let text = if self.wants_snapshot.contains(&id) {
                format!("Loaded {url}.")
            } else {
                format!("Loaded {url}. Call snapshot to see the page.")
            };
            self.finish(id, &text, false, &mut out);
        }
        out.push(Action::PushState);
        self.flush_deferred(&mut out);
        out
    }

    pub fn set_page(&mut self, url: &str, title: &str) -> Vec<Action> {
        self.page.url = url.to_string();
        self.page.title = title.to_string();
        vec![Action::PushState]
    }

    fn begin_navigation(&mut self, id: u64, start: Action, out: &mut Vec<Action>) {
        self.abandon_waiting("Interrupted by a newer navigation.", out);
        self.fail_deferred("The page changed before this command could run.", out);
        self.nav_waiting = Some(id);
        self.loading = true;
        out.push(start);
    }

    /// 使用者主動換頁（輸入網址、重新整理）：跟新的換頁取代舊的是同一套規則，
    /// 只是這次沒有工具呼叫可以登記，所以不佔用 `nav_waiting`。
    fn begin_user_navigation(&mut self, start: Action, out: &mut Vec<Action>) {
        self.interrupt_for_user(out);
        self.loading = true;
        out.push(start);
    }

    /// 使用者要換頁了：還在等載入的工具呼叫、排隊中的腳本都跟著這次換頁一起結束，
    /// 讓 Claude 知道頁面被使用者換掉了，而不是對著新頁面空等。
    fn interrupt_for_user(&mut self, out: &mut Vec<Action>) {
        self.abandon_waiting("Interrupted: the user navigated the page.", out);
        self.fail_deferred("The page changed before this command could run.", out);
    }

    fn abandon_waiting(&mut self, reason: &str, out: &mut Vec<Action>) {
        if let Some(old) = self.nav_waiting.take() {
            self.finish(old, reason, true, out);
        }
    }

    fn fail_deferred(&mut self, reason: &str, out: &mut Vec<Action>) {
        for id in self.jobs.drain_deferred() {
            self.finish(id, reason, true, out);
        }
    }

    fn run_job(&mut self, job: Job, out: &mut Vec<Action>) {
        if !self.jobs.is_pending(job.id) {
            return; // 已經逾時或被取消了
        }
        if job.waits_nav {
            self.abandon_waiting("Interrupted by a newer navigation.", out);
            self.nav_waiting = Some(job.id);
        }
        if let Some(pending) = self.snapshots.get_mut(&job.id) {
            pending.sent = true;
        }
        out.push(Action::Eval {
            id: job.id,
            js: job.js,
        });
    }

    fn flush_deferred(&mut self, out: &mut Vec<Action>) {
        while !self.loading {
            match self.jobs.pop_deferred() {
                Some(job) => self.run_job(job, out),
                None => break,
            }
        }
    }

    /// 一個工具呼叫結束了（網頁回報結果、載入完成、出錯或逾時都走這裡）。
    ///
    /// 要附 snapshot 的呼叫分兩段：動作成功時先不回報，改去取 snapshot（`start_snapshot`），
    /// snapshot 的結果來了再合在一起回報。動作失敗就直接回報錯誤，不用取 snapshot。
    fn finish(&mut self, id: u64, text: &str, is_error: bool, out: &mut Vec<Action>) {
        // go_back 的 JS 只會回「正在換頁」的暗號，真正的結果等載入完成再回報。
        if !is_error && text == NAV_ACK && self.nav_waiting == Some(id) {
            return;
        }
        if self.nav_waiting == Some(id) {
            self.nav_waiting = None;
        }

        // 第二段：附帶的 snapshot 回來了（或失敗、逾時了）。動作本身已經成功，所以一律當成功回報。
        if let Some(pending) = self.snapshots.remove(&id) {
            let full = if is_error {
                format!(
                    "{}\n\n(The page snapshot could not be attached: {text})",
                    pending.action_text
                )
            } else {
                format!("{}{SNAPSHOT_SEPARATOR}{text}", pending.action_text)
            };
            self.complete(id, &pending.action_text, &full, false, out);
            return;
        }

        let wants = self.wants_snapshot.remove(&id);
        if wants && !is_error && self.jobs.is_pending(id) {
            self.start_snapshot(id, text, out);
            return;
        }
        self.complete(id, text, text, is_error, out);
    }

    /// 截圖 / 座標點擊的第一步：量視窗。檢查都在這裡做，沒過就不碰瀏覽器。
    fn start_vision(&mut self, id: u64, is_click: bool, args: &Value, out: &mut Vec<Action>) {
        if !self.settings.vision {
            self.finish(id, "The screenshot tools are disabled on this server (pass --vision or set WEBVIEW_BROWSER_VISION=1 to enable them).", true, out);
            return;
        }
        if is_blank(&self.page.url) {
            self.finish(id, "No page is open yet. Call navigate first.", true, out);
            return;
        }
        if self.loading {
            self.finish(id, "The page is still loading. Try again in a moment.", true, out);
            return;
        }
        let mut click = None;
        if is_click {
            let n = |k: &str| args.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
            let (Some(x), Some(y)) = (n("x"), n("y")) else {
                self.finish(id, "x and y are required numbers (pixels in the latest screenshot).", true, out);
                return;
            };
            if self.last_shot.is_none() {
                self.finish(id, "There is no screenshot to click on. Take a screenshot first.", true, out);
                return;
            }
            click = Some((x, y));
        }
        self.vision.insert(id, VisionJob { click, step: VisionStep::Measure });
        out.push(cdp(
            id,
            "Runtime.evaluate",
            json!({ "expression": MEASURE_JS, "returnByValue": true }),
        ));
    }

    /// DevTools 協定指令有結果了（`Ok` 是協定回的 JSON）。
    pub fn on_cdp_result(&mut self, id: u64, result: Result<String, String>) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(job) = self.vision.remove(&id) else {
            return out; // 已經逾時或結束了
        };
        if !self.jobs.is_pending(id) {
            return out;
        }
        let body = match result {
            Ok(b) => b,
            Err(e) => {
                self.finish(id, &format!("The browser could not do that: {e}"), true, &mut out);
                return out;
            }
        };
        let Ok(v) = serde_json::from_str::<Value>(&body) else {
            self.finish(id, "The browser sent back an answer that could not be read.", true, &mut out);
            return out;
        };
        match job.step {
            VisionStep::Measure => self.vision_measured(id, job.click, &v, &mut out),
            VisionStep::Capture { view, scale, quality, attempt } => {
                self.vision_captured(id, view, scale, quality, attempt, &v, &mut out)
            }
            VisionStep::Click { next, img_x, img_y, css_x, css_y } => {
                if next + 1 < MOUSE_EVENTS.len() {
                    out.push(mouse_action(id, next + 1, css_x, css_y));
                    self.vision.insert(
                        id,
                        VisionJob {
                            click: job.click,
                            step: VisionStep::Click { next: next + 1, img_x, img_y, css_x, css_y },
                        },
                    );
                } else {
                    let text = format!(
                        "Clicked at ({}, {}) in the screenshot.",
                        img_x.round(),
                        img_y.round()
                    );
                    self.finish(id, &text, false, &mut out);
                }
            }
        }
        out
    }

    fn vision_measured(&mut self, id: u64, click: Option<(f64, f64)>, v: &Value, out: &mut Vec<Action>) {
        let value = v["result"]["value"].as_str();
        let view = value
            .and_then(|t| serde_json::from_str::<Value>(t).ok())
            .and_then(|j| View::parse(&j));
        let (Some(view), None) = (view, v.get("exceptionDetails")) else {
            self.finish(id, "Could not measure the browser window.", true, out);
            return;
        };

        let Some((img_x, img_y)) = click else {
            // 螢幕縮放（dpr）會讓圖片比 CSS 像素大，所以長邊要算進 dpr。
            let scale = (VISION_MAX_EDGE / (view.w.max(view.h) * view.dpr)).min(1.0);
            out.push(capture_action(id, &view, scale, VISION_QUALITY));
            self.vision.insert(
                id,
                VisionJob {
                    click: None,
                    step: VisionStep::Capture { view, scale, quality: VISION_QUALITY, attempt: 1 },
                },
            );
            return;
        };

        let Some(shot) = self.last_shot else {
            self.finish(id, "There is no screenshot to click on. Take a screenshot first.", true, out);
            return;
        };
        if !view.same_as(&shot.view) {
            self.finish(
                id,
                "The page was scrolled or the window was resized since the last screenshot, so its positions no longer match. Take a new screenshot first.",
                true,
                out,
            );
            return;
        }
        let (iw, ih) = (shot.img_w as f64, shot.img_h as f64);
        if img_x < 0.0 || img_y < 0.0 || img_x > iw || img_y > ih {
            let text = format!(
                "({}, {}) is outside the screenshot, which is {}x{} pixels.",
                img_x.round(),
                img_y.round(),
                shot.img_w,
                shot.img_h
            );
            self.finish(id, &text, true, out);
            return;
        }
        // 圖片像素 → CSS 像素：用「視窗大小 / 圖片大小」的比例，不管螢幕縮放與縮圖比例是多少都對。
        let css_x = img_x * view.w / iw;
        let css_y = img_y * view.h / ih;
        out.push(mouse_action(id, 0, css_x, css_y));
        self.vision.insert(
            id,
            VisionJob {
                click,
                step: VisionStep::Click { next: 0, img_x, img_y, css_x, css_y },
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn vision_captured(
        &mut self,
        id: u64,
        view: View,
        scale: f64,
        quality: u32,
        attempt: u8,
        v: &Value,
        out: &mut Vec<Action>,
    ) {
        let Some(data) = v["data"].as_str().filter(|d| !d.is_empty()) else {
            self.finish(id, "The browser returned no image.", true, out);
            return;
        };
        let Some((img_w, img_h)) = jpeg_size_from_base64(data) else {
            self.finish(id, "The browser returned an image that could not be read.", true, out);
            return;
        };

        // 圖片比預期大（螢幕縮放的算法跟預期不同）或編碼後太大：縮小重拍一次。
        let long_edge = img_w.max(img_h) as f64;
        let too_wide = long_edge > VISION_MAX_EDGE + 2.0;
        let too_big = data.len() > VISION_MAX_BASE64;
        if attempt == 1 && (too_wide || too_big) {
            let (new_scale, new_quality) = if too_wide {
                (scale * VISION_MAX_EDGE / long_edge, quality)
            } else {
                (scale * VISION_RETRY_SHRINK, VISION_RETRY_QUALITY)
            };
            out.push(capture_action(id, &view, new_scale, new_quality));
            self.vision.insert(
                id,
                VisionJob {
                    click: None,
                    step: VisionStep::Capture { view, scale: new_scale, quality: new_quality, attempt: 2 },
                },
            );
            return;
        }
        if too_wide || too_big {
            self.finish(id, "The screenshot is too large to send, even after shrinking it.", true, out);
            return;
        }

        self.last_shot = Some(Shot { view, img_w, img_h });
        let text = format!(
            "Screenshot {img_w}x{img_h} px (JPEG). Positions for browser_click_at are pixels in this image, with the origin at its top-left corner."
        );
        self.complete_image(id, &text, data, out);
    }

    /// 動作成功之後接著取 snapshot：頁面還在載入就先排隊，載入完成再取。
    fn start_snapshot(&mut self, id: u64, action_text: &str, out: &mut Vec<Action>) {
        let js = format!("window.__mcp&&window.__mcp.run({id},\"snapshot\",{{\"settle\":true}});");
        self.snapshots.insert(
            id,
            PendingSnapshot {
                action_text: action_text.to_string(),
                js: js.clone(),
                sent: false,
            },
        );
        let job = Job {
            id,
            js,
            waits_nav: false,
        };
        if self.loading {
            self.jobs.defer(job);
        } else {
            self.run_job(job, out);
        }
    }

    /// 頁面又開始換頁了：已經送進舊頁面的 snapshot 腳本多半不會有結果（頁面被換掉了），
    /// 改成排隊，等新頁面載入完成再重送。
    fn requeue_sent_snapshots(&mut self) {
        let mut ids: Vec<u64> = self
            .snapshots
            .iter()
            .filter(|(_, p)| p.sent)
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(pending) = self.snapshots.get_mut(&id) {
                pending.sent = false;
                self.jobs.defer(Job {
                    id,
                    js: pending.js.clone(),
                    waits_nav: false,
                });
            }
        }
    }

    /// 結束一個帶圖片的呼叫（截圖）。活動紀錄只記文字說明，不放圖片。
    fn complete_image(&mut self, id: u64, text: &str, data: &str, out: &mut Vec<Action>) {
        let Some(rpc_id) = self.jobs.complete(id) else {
            return;
        };
        self.activity.finish(id, true, text);
        out.push(Action::RespondImage {
            rpc_id,
            text: text.to_string(),
            mime: "image/jpeg".to_string(),
            data: data.to_string(),
        });
        out.push(Action::PushState);
    }

    /// 真正結束一個呼叫：交給 Claude 的是 `text`，活動紀錄只記 `log_text`（不把整份 snapshot 放進去）。
    fn complete(
        &mut self,
        id: u64,
        log_text: &str,
        text: &str,
        is_error: bool,
        out: &mut Vec<Action>,
    ) {
        self.vision.remove(&id);
        let Some(rpc_id) = self.jobs.complete(id) else {
            return; // 已經回報過了（例如逾時之後才收到網頁的結果）
        };

        self.activity.finish(id, !is_error, log_text);
        out.push(Action::Respond {
            rpc_id,
            text: limit_text(text),
            is_error,
        });
        out.push(Action::PushState);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::domain::models::ActivityStatus;
    use crate::browser::domain::text::MAX_RESULT_CHARS;
    use serde_json::json;

    fn rpc(n: i64) -> Value {
        json!(n)
    }

    /// 原有的測試都在檢查「沒有附 snapshot」時的行為，所以用關掉自動 snapshot 的核心。
    fn core_without_auto_snapshot() -> BrowserCore {
        BrowserCore::new(BrowserSettings {
            auto_snapshot: false,
            ..BrowserSettings::default()
        })
    }

    /// 自動 snapshot 開的核心（伺服器預設是關，所以要明確打開）。
    fn core_with_auto_snapshot() -> BrowserCore {
        BrowserCore::new(BrowserSettings {
            auto_snapshot: true,
            ..BrowserSettings::default()
        })
    }

    fn app() -> AppInfo {
        AppInfo {
            name: "test".into(),
            version: "0".into(),
            data_dir: String::new(),
        }
    }

    fn responses(actions: &[Action]) -> Vec<(Value, String, bool)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Respond {
                    rpc_id,
                    text,
                    is_error,
                } => Some((rpc_id.clone(), text.clone(), *is_error)),
                _ => None,
            })
            .collect()
    }

    fn evals(actions: &[Action]) -> Vec<(u64, String)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Eval { id, js } => Some((*id, js.clone())),
                _ => None,
            })
            .collect()
    }

    fn loads(actions: &[Action]) -> Vec<(Option<u64>, String)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::LoadUrl { id, url } => Some((*id, url.clone())),
                _ => None,
            })
            .collect()
    }

    fn timers(actions: &[Action]) -> Vec<(u64, u64)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::StartTimer { id, secs } => Some((*id, *secs)),
                _ => None,
            })
            .collect()
    }

    /// 開一個頁面並等它載入完成（用掉一個內部請求 id，rpc id 固定給 1000）。
    fn open_page(core: &mut BrowserCore, url: &str) {
        core.handle_tool_call(rpc(1000), "navigate", &json!({ "url": url }));
        core.on_load_started(url);
        core.on_load_finished(url);
    }

    fn loaded(url: &str) -> String {
        format!("Loaded {url}. Call snapshot to see the page.")
    }

    #[test]
    fn unknown_tool_is_rejected_without_being_registered() {
        let mut core = core_without_auto_snapshot();
        let actions = core.handle_tool_call(rpc(7), "nope", &json!({}));
        assert_eq!(
            actions,
            vec![Action::Respond {
                rpc_id: rpc(7),
                text: "unknown tool: nope".into(),
                is_error: true
            }]
        );
        // 沒有佔用內部 id：下一個正常呼叫仍是 id 1，也沒有留下活動紀錄。
        assert!(core.state(app()).activity.is_empty());
        let next = core.handle_tool_call(rpc(8), "navigate", &json!({ "url": "a.com" }));
        assert_eq!(timers(&next), vec![(1, tools::DEFAULT_TIMEOUT_SECS)]);
    }

    #[test]
    fn every_call_starts_a_timer_with_the_registry_timeout() {
        let mut core = core_without_auto_snapshot();
        let a = core.handle_tool_call(rpc(1), "wait_for", &json!({ "timeout": 20 }));
        assert_eq!(timers(&a), vec![(1, 35)]);
        let b = core.handle_tool_call(rpc(2), "get_text", &json!({}));
        assert_eq!(timers(&b), vec![(2, tools::DEFAULT_TIMEOUT_SECS)]);
    }

    #[test]
    fn script_tool_on_a_blank_page_fails_without_touching_the_webview() {
        let mut core = core_without_auto_snapshot();
        let actions = core.handle_tool_call(rpc(5), "snapshot", &json!({}));
        assert_eq!(
            responses(&actions),
            vec![(rpc(5), "No page is open yet. Call navigate first.".into(), true)]
        );
        assert!(evals(&actions).is_empty());
    }

    #[test]
    fn navigate_normalizes_the_url_and_starts_loading() {
        let mut core = core_without_auto_snapshot();
        let actions = core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "example.com" }));
        assert_eq!(loads(&actions), vec![(Some(1), "https://example.com".into())]);
        assert!(responses(&actions).is_empty(), "結果要等載入完成才回報");
        assert!(core.loading);
        assert_eq!(core.nav_waiting, Some(1));
    }

    #[test]
    fn navigate_rejects_unsupported_schemes_immediately() {
        let mut core = core_without_auto_snapshot();
        let actions =
            core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "file:///c:/x" }));
        assert_eq!(
            responses(&actions),
            vec![(rpc(1), "only http:// and https:// URLs are allowed".into(), true)]
        );
        assert!(loads(&actions).is_empty());
        assert!(!core.loading);
        assert_eq!(core.nav_waiting, None);
    }

    #[test]
    fn navigate_without_url_is_an_error() {
        let mut core = core_without_auto_snapshot();
        let actions = core.handle_tool_call(rpc(1), "navigate", &json!({}));
        assert_eq!(responses(&actions), vec![(rpc(1), "url is required".into(), true)]);
    }

    #[test]
    fn navigate_is_answered_when_the_page_finishes_loading() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "example.com" }));
        core.on_load_started("https://example.com/");
        let actions = core.on_load_finished("https://example.com/");
        assert_eq!(
            responses(&actions),
            vec![(rpc(1), loaded("https://example.com/"), false)]
        );
        assert!(!core.loading);
        assert_eq!(core.nav_waiting, None);
        assert_eq!(core.page.url, "https://example.com/");
    }

    #[test]
    fn load_finished_without_a_waiting_call_only_refreshes_the_ui() {
        let mut core = core_without_auto_snapshot();
        let actions = core.on_load_finished("https://example.com/");
        assert_eq!(actions, vec![Action::PushState]);
    }

    #[test]
    fn page_info_follows_load_events_and_runtime_reports() {
        let mut core = core_without_auto_snapshot();
        core.set_page("https://a.com/", "Title A");
        assert_eq!(core.page.title, "Title A");
        core.on_load_started("https://b.com/");
        assert_eq!(core.page.url, "https://b.com/");
        assert_eq!(core.page.title, "", "換頁開始時舊標題要清掉");
        assert!(core.loading);
        assert_eq!(core.set_page("https://b.com/", "Title B"), vec![Action::PushState]);
    }

    #[test]
    fn reload_is_a_navigation_that_waits_for_the_load() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        let actions = core.handle_tool_call(rpc(9), "reload", &json!({}));
        assert!(actions.contains(&Action::Reload { id: Some(2) }));
        assert!(core.loading);
        let done = core.on_load_finished("https://a.com/");
        assert_eq!(responses(&done), vec![(rpc(9), loaded("https://a.com/"), false)]);
    }

    #[test]
    fn script_runs_immediately_when_the_page_is_idle() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        let actions = core.handle_tool_call(rpc(5), "click", &json!({ "ref": 3 }));
        assert_eq!(
            evals(&actions),
            vec![(2, r#"window.__mcp&&window.__mcp.run(2,"click",{"ref":3});"#.into())]
        );
        assert!(responses(&actions).is_empty());
    }

    #[test]
    fn script_arguments_are_embedded_as_valid_json() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        let tricky = "引號\" 反斜線\\ 換行\n </script>";
        let actions = core.handle_tool_call(rpc(5), "type_text", &json!({ "ref": 1, "text": tricky }));
        let (_, js) = &evals(&actions)[0];
        let args = js
            .strip_prefix(r#"window.__mcp&&window.__mcp.run(2,"type_text","#)
            .and_then(|s| s.strip_suffix(");"))
            .expect("unexpected js shape");
        let parsed: Value = serde_json::from_str(args).expect("args must be valid JSON");
        assert_eq!(parsed["text"], tricky);
    }

    #[test]
    fn script_is_deferred_while_loading_and_runs_after_the_load() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/"); // id 1
        core.handle_tool_call(rpc(20), "navigate", &json!({ "url": "https://b.com/" })); // id 2
        let queued = core.handle_tool_call(rpc(21), "click", &json!({ "ref": 1 })); // id 3
        assert!(evals(&queued).is_empty(), "載入中不能執行腳本");
        assert!(responses(&queued).is_empty());

        let done = core.on_load_finished("https://b.com/");
        assert_eq!(responses(&done), vec![(rpc(20), loaded("https://b.com/"), false)]);
        let ran = evals(&done);
        assert_eq!(ran.len(), 1);
        assert_eq!(ran[0].0, 3);
        // 順序：先回報換頁結果，再執行排隊的腳本。
        let respond_pos = done.iter().position(|a| matches!(a, Action::Respond { .. })).unwrap();
        let eval_pos = done.iter().position(|a| matches!(a, Action::Eval { .. })).unwrap();
        assert!(respond_pos < eval_pos);
    }

    #[test]
    fn deferred_scripts_run_in_the_order_they_arrived() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/"); // id 1
        core.handle_tool_call(rpc(20), "navigate", &json!({ "url": "https://b.com/" })); // id 2
        core.handle_tool_call(rpc(21), "click", &json!({ "ref": 1 })); // id 3
        core.handle_tool_call(rpc(22), "scroll", &json!({})); // id 4
        let done = core.on_load_finished("https://b.com/");
        assert_eq!(evals(&done).iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![3, 4]);
    }

    #[test]
    fn script_result_completes_the_call_exactly_once() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(50), "snapshot", &json!({})); // id 2

        let first = core.on_script_result(2, "page text", false);
        assert_eq!(first, vec![
            Action::Respond { rpc_id: rpc(50), text: "page text".into(), is_error: false },
            Action::PushState,
        ]);
        assert!(core.on_script_result(2, "again", false).is_empty());
        assert!(core.on_timeout(2).is_empty(), "完成後才到的逾時要被忽略");
    }

    #[test]
    fn script_errors_are_reported_as_errors() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(50), "click", &json!({ "ref": 9 }));
        let actions = core.on_script_result(2, "ref 9 is not valid any more.", true);
        assert_eq!(
            responses(&actions),
            vec![(rpc(50), "ref 9 is not valid any more.".into(), true)]
        );
    }

    #[test]
    fn concurrent_calls_are_answered_to_the_right_rpc_ids() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(70), "get_text", &json!({})); // id 2
        core.handle_tool_call(rpc(71), "snapshot", &json!({})); // id 3
        let b = core.on_script_result(3, "B", false);
        let a = core.on_script_result(2, "A", false);
        assert_eq!(responses(&b), vec![(rpc(71), "B".into(), false)]);
        assert_eq!(responses(&a), vec![(rpc(70), "A".into(), false)]);
    }

    #[test]
    fn huge_results_are_truncated() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(50), "snapshot", &json!({}));
        let big = "x".repeat(MAX_RESULT_CHARS + 500);
        let actions = core.on_script_result(2, &big, false);
        let (_, text, _) = &responses(&actions)[0];
        assert!(text.ends_with("… [truncated]"));
        assert!(text.chars().count() < big.chars().count());
    }

    #[test]
    fn go_back_is_answered_only_after_the_page_has_loaded() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        let start = core.handle_tool_call(rpc(60), "go_back", &json!({})); // id 2
        assert_eq!(evals(&start).len(), 1);
        assert_eq!(core.nav_waiting, Some(2));

        // 腳本回「正在換頁」的暗號：不能當成結果回報。
        let ack = core.on_script_result(2, NAV_ACK, false);
        assert!(responses(&ack).is_empty());
        assert_eq!(core.nav_waiting, Some(2));

        core.on_load_started("https://prev.com/");
        let done = core.on_load_finished("https://prev.com/");
        assert_eq!(responses(&done), vec![(rpc(60), loaded("https://prev.com/"), false)]);
    }

    #[test]
    fn go_back_that_fails_in_the_page_is_reported_as_an_error() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(60), "go_back", &json!({}));
        let actions = core.on_script_result(2, "No earlier page.", true);
        assert_eq!(responses(&actions), vec![(rpc(60), "No earlier page.".into(), true)]);
        assert_eq!(core.nav_waiting, None);
    }

    #[test]
    fn nav_ack_from_a_tool_that_is_not_waiting_is_just_a_result() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(50), "snapshot", &json!({}));
        let actions = core.on_script_result(2, NAV_ACK, false);
        assert_eq!(responses(&actions).len(), 1);
    }

    #[test]
    fn a_new_navigation_interrupts_the_one_still_loading() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" })); // id 1
        let second = core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
        assert_eq!(
            responses(&second),
            vec![(rpc(1), "Interrupted by a newer navigation.".into(), true)]
        );
        assert_eq!(core.nav_waiting, Some(2));

        let done = core.on_load_finished("https://b.com/");
        assert_eq!(responses(&done), vec![(rpc(2), loaded("https://b.com/"), false)]);
    }

    #[test]
    fn a_new_navigation_fails_the_scripts_that_were_queued() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
        core.handle_tool_call(rpc(3), "click", &json!({ "ref": 1 })); // id 3, 排隊
        core.handle_tool_call(rpc(4), "scroll", &json!({})); // id 4, 排隊
        let actions = core.handle_tool_call(rpc(5), "navigate", &json!({ "url": "https://c.com/" })); // id 5
        assert_eq!(
            responses(&actions),
            vec![
                (rpc(2), "Interrupted by a newer navigation.".into(), true),
                (rpc(3), "The page changed before this command could run.".into(), true),
                (rpc(4), "The page changed before this command could run.".into(), true),
            ]
        );
        // 被取消的腳本之後不會再被執行。
        let done = core.on_load_finished("https://c.com/");
        assert!(evals(&done).is_empty());
        assert_eq!(responses(&done), vec![(rpc(5), loaded("https://c.com/"), false)]);
    }

    #[test]
    fn go_back_interrupts_a_navigation_that_is_waiting() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(2), "reload", &json!({})); // id 2, 等載入
        core.on_load_finished("https://a.com/"); // 讓 reload 結束，頁面閒置
        core.handle_tool_call(rpc(3), "navigate", &json!({ "url": "https://b.com/" })); // id 3
        core.on_load_finished("https://b.com/");
        // 第一個 go_back 還在等載入，第二個會取代它。
        core.handle_tool_call(rpc(4), "go_back", &json!({})); // id 4
        let second = core.handle_tool_call(rpc(5), "go_back", &json!({})); // id 5
        assert_eq!(
            responses(&second),
            vec![(rpc(4), "Interrupted by a newer navigation.".into(), true)]
        );
        assert_eq!(core.nav_waiting, Some(5));
    }

    #[test]
    fn timeout_while_a_navigation_never_finishes() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
        let actions = core.on_timeout(1);
        assert_eq!(
            responses(&actions),
            vec![(
                rpc(1),
                "The page did not finish loading within the time limit. It may still be usable: try snapshot.".into(),
                true
            )]
        );
        assert!(!core.loading, "逾時後不能一直卡在載入中");
        assert_eq!(core.nav_waiting, None);
    }

    #[test]
    fn timeout_of_a_queued_script() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
        core.handle_tool_call(rpc(3), "click", &json!({ "ref": 1 })); // id 3, 排隊
        let actions = core.on_timeout(3);
        assert_eq!(
            responses(&actions),
            vec![(
                rpc(3),
                "The page was still loading when the time limit ran out. Try the command again.".into(),
                true
            )]
        );
        assert!(!core.loading);
    }

    #[test]
    fn timeout_of_a_script_the_page_never_answered() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(50), "snapshot", &json!({})); // id 2
        let actions = core.on_timeout(2);
        assert_eq!(
            responses(&actions),
            vec![(
                rpc(50),
                "No response from the page within the time limit (it may have failed to load, or it blocks scripts).".into(),
                true
            )]
        );
        // 逾時之後網頁才回結果：不能重複回報。
        assert!(core.on_script_result(2, "late", false).is_empty());
    }

    #[test]
    fn timeout_of_a_script_on_a_page_whose_runtime_never_started_says_so() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.set_runtime_missing(true);
        core.handle_tool_call(rpc(50), "snapshot", &json!({})); // id 2
        let actions = core.on_timeout(2);
        assert_eq!(
            responses(&actions),
            vec![(rpc(50), RUNTIME_MISSING_MSG.into(), true)]
        );
    }

    #[test]
    fn timeout_keeps_the_generic_message_once_the_runtime_has_started() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.set_runtime_missing(true);
        core.set_runtime_missing(false); // runtime.js 回報啟動了
        core.handle_tool_call(rpc(50), "snapshot", &json!({})); // id 2
        let actions = core.on_timeout(2);
        let (_, text, is_error) = &responses(&actions)[0];
        assert!(*is_error);
        assert!(text.starts_with("No response from the page"), "{text}");
    }

    #[test]
    fn runtime_missing_does_not_change_the_messages_of_other_timeouts() {
        // 載入逾時等其他分支有自己的說明，不能被「runtime 沒啟動」蓋掉。
        let mut core = core_without_auto_snapshot();
        core.set_runtime_missing(true);
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
        let actions = core.on_timeout(1);
        let (_, text, _) = &responses(&actions)[0];
        assert!(text.contains("did not finish loading"), "{text}");
    }

    #[test]
    fn timeout_of_a_finished_call_is_ignored() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
        core.on_load_finished("https://a.com/");
        assert!(core.on_timeout(1).is_empty());
    }

    #[test]
    fn timeout_of_a_stuck_navigation_releases_the_queued_scripts() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
        core.handle_tool_call(rpc(3), "click", &json!({ "ref": 1 })); // id 3, 排隊
        core.handle_tool_call(rpc(4), "scroll", &json!({})); // id 4, 排隊
        let actions = core.on_timeout(2);
        assert_eq!(responses(&actions).len(), 1);
        assert_eq!(evals(&actions).iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![3, 4]);
    }

    #[test]
    fn navigation_that_cannot_start_is_reported_and_stops_loading() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
        let actions = core.navigation_failed(Some(1), "webview gone");
        assert_eq!(responses(&actions), vec![(rpc(1), "webview gone".into(), true)]);
        assert!(!core.loading);
        assert_eq!(core.nav_waiting, None);
        assert!(actions.contains(&Action::PushState));
    }

    #[test]
    fn script_that_cannot_run_is_reported() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(50), "snapshot", &json!({}));
        let actions = core.eval_failed(2, "browser webview not ready");
        assert_eq!(
            responses(&actions),
            vec![(rpc(50), "browser webview not ready".into(), true)]
        );
    }

    #[test]
    fn go_back_that_cannot_run_is_not_left_waiting() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(60), "go_back", &json!({})); // id 2
        assert_eq!(core.nav_waiting, Some(2));
        core.eval_failed(2, "boom");
        assert_eq!(core.nav_waiting, None);
    }

    #[test]
    fn popup_opens_in_the_same_window_without_a_tool_call() {
        let mut core = core_without_auto_snapshot();
        let actions = core.open_url("example.org");
        assert_eq!(
            actions,
            vec![
                Action::LoadUrl { id: None, url: "https://example.org".into() },
                Action::PushState,
            ]
        );
        assert!(core.loading);
        assert_eq!(core.nav_waiting, None, "彈出視窗不是工具呼叫，不能佔用等待");
    }

    #[test]
    fn popup_with_a_bad_scheme_is_ignored() {
        let mut core = core_without_auto_snapshot();
        assert!(core.open_url("javascript:alert(1)").is_empty());
        assert!(!core.loading);
    }

    #[test]
    fn popup_does_not_interrupt_a_waiting_navigation() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
        let actions = core.open_url("https://popup.com/");
        assert!(responses(&actions).is_empty());
        assert_eq!(core.nav_waiting, Some(1));
    }

    #[test]
    fn popup_that_cannot_start_only_stops_loading() {
        let mut core = core_without_auto_snapshot();
        core.open_url("https://popup.com/");
        let actions = core.navigation_failed(None, "boom");
        assert!(responses(&actions).is_empty());
        assert_eq!(actions, vec![Action::PushState]);
        assert!(!core.loading);
    }

    #[test]
    fn state_reflects_page_loading_and_activity() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "example.com" }));
        let during = core.state(app());
        assert!(during.loading);
        assert_eq!(during.activity.len(), 1);
        assert_eq!(during.activity[0].tool, "navigate");
        assert_eq!(during.activity[0].summary, "example.com");
        assert_eq!(during.activity[0].status, ActivityStatus::Running);

        core.on_load_started("https://example.com/");
        core.on_load_finished("https://example.com/");
        let after = core.state(app());
        assert!(!after.loading);
        assert_eq!(after.page.url, "https://example.com/");
        assert_eq!(after.activity[0].status, ActivityStatus::Ok);
        assert_eq!(after.activity[0].message.as_deref(), Some("Loaded https://example.com/. Call snapshot to see the page."));
    }

    #[test]
    fn activity_marks_failures_as_errors() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "ftp://x" }));
        assert_eq!(core.state(app()).activity[0].status, ActivityStatus::Error);
    }

    #[test]
    fn typed_text_never_shows_up_in_the_activity_log() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "type_text", &json!({ "ref": 2, "text": "s3cret-pass" }));
        let summary = core.state(app()).activity[0].summary.clone();
        assert!(!summary.contains("s3cret"));
        assert_eq!(summary, "ref 2 (11 chars)");
    }

    #[test]
    fn finishing_a_call_responds_first_and_then_refreshes_the_ui() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "snapshot", &json!({}));
        let actions = core.on_script_result(2, "ok", false);
        assert!(matches!(actions[0], Action::Respond { .. }));
        assert_eq!(actions[1], Action::PushState);
    }

    // ---- 動作做完自動附上最新 snapshot ----

    /// 開頁面但不附 snapshot（同時順便驗證每次呼叫的 `snapshot` 參數會蓋過設定）。
    fn open_page_quietly(core: &mut BrowserCore, url: &str) {
        core.handle_tool_call(rpc(1000), "navigate", &json!({ "url": url, "snapshot": false }));
        core.on_load_started(url);
        core.on_load_finished(url);
    }

    fn snapshot_js(id: u64) -> String {
        format!(r#"window.__mcp&&window.__mcp.run({id},"snapshot",{{"settle":true}});"#)
    }

    fn with_snapshot(action: &str, snapshot: &str) -> String {
        format!("{action}\n\n--- page snapshot ---\n{snapshot}")
    }

    #[test]
    fn a_successful_action_is_answered_only_after_its_snapshot_arrives() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/"); // id 1
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 3 })); // id 2

        let acted = core.on_script_result(2, "Clicked ref 3.", false);
        assert!(responses(&acted).is_empty(), "snapshot 還沒到，不能回報");
        assert_eq!(evals(&acted), vec![(2, snapshot_js(2))]);

        let done = core.on_script_result(2, "Title: A", false);
        assert_eq!(
            responses(&done),
            vec![(rpc(5), with_snapshot("Clicked ref 3.", "Title: A"), false)]
        );
        // 同一個呼叫只會回報一次。
        assert!(core.on_script_result(2, "again", false).is_empty());
        assert!(core.on_timeout(2).is_empty());
    }

    #[test]
    fn every_page_changing_tool_gets_a_snapshot_and_the_read_tools_do_not() {
        for tool in ["click", "type_text", "scroll", "press_key"] {
            let mut core = core_with_auto_snapshot();
            open_page_quietly(&mut core, "https://a.com/");
            core.handle_tool_call(rpc(5), tool, &json!({ "ref": 1, "text": "x", "key": "a" }));
            let acted = core.on_script_result(2, "done", false);
            assert_eq!(evals(&acted), vec![(2, snapshot_js(2))], "{tool}");
        }
        for tool in ["snapshot", "get_text", "wait_for"] {
            let mut core = core_with_auto_snapshot();
            open_page_quietly(&mut core, "https://a.com/");
            core.handle_tool_call(rpc(5), tool, &json!({ "seconds": 0 }));
            let acted = core.on_script_result(2, "done", false);
            assert_eq!(responses(&acted), vec![(rpc(5), "done".into(), false)], "{tool}");
            assert!(evals(&acted).is_empty(), "{tool}");
        }
    }

    #[test]
    fn the_snapshot_argument_overrides_the_server_setting_in_both_directions() {
        // 設定開、這次呼叫關。
        let mut on = core_with_auto_snapshot();
        open_page_quietly(&mut on, "https://a.com/");
        on.handle_tool_call(rpc(5), "click", &json!({ "ref": 1, "snapshot": false }));
        let acted = on.on_script_result(2, "Clicked.", false);
        assert_eq!(responses(&acted), vec![(rpc(5), "Clicked.".into(), false)]);

        // 設定關、這次呼叫開。
        let mut off = core_without_auto_snapshot();
        open_page_quietly(&mut off, "https://a.com/");
        off.handle_tool_call(rpc(5), "click", &json!({ "ref": 1, "snapshot": true }));
        let acted = off.on_script_result(2, "Clicked.", false);
        assert_eq!(evals(&acted), vec![(2, snapshot_js(2))]);
        assert!(responses(&acted).is_empty());

        // 沒給參數就照設定（關）。
        let mut off = core_without_auto_snapshot();
        open_page_quietly(&mut off, "https://a.com/");
        off.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 }));
        let acted = off.on_script_result(2, "Clicked.", false);
        assert_eq!(responses(&acted), vec![(rpc(5), "Clicked.".into(), false)]);
    }

    #[test]
    fn a_failed_action_is_reported_at_once_without_a_snapshot() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 9 }));
        let acted = core.on_script_result(2, "ref 9 is not valid any more.", true);
        assert_eq!(
            responses(&acted),
            vec![(rpc(5), "ref 9 is not valid any more.".into(), true)]
        );
        assert!(evals(&acted).is_empty());
    }

    #[test]
    fn navigate_takes_its_snapshot_right_after_the_load() {
        let mut core = core_with_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "b.com" })); // id 1
        core.on_load_started("https://b.com/");
        let loaded_actions = core.on_load_finished("https://b.com/");
        assert!(responses(&loaded_actions).is_empty());
        assert_eq!(evals(&loaded_actions), vec![(1, snapshot_js(1))]);

        let done = core.on_script_result(1, "Title: B", false);
        let (_, text, is_error) = &responses(&done)[0];
        assert!(!is_error);
        // 已經附了 snapshot，就不用再叫 Claude 去呼叫 snapshot。
        assert_eq!(text, &with_snapshot("Loaded https://b.com/.", "Title: B"));
    }

    #[test]
    fn reload_and_go_back_also_take_a_snapshot_after_the_load() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");

        core.handle_tool_call(rpc(9), "reload", &json!({})); // id 2
        let loaded_actions = core.on_load_finished("https://a.com/");
        assert_eq!(evals(&loaded_actions), vec![(2, snapshot_js(2))]);
        let done = core.on_script_result(2, "S1", false);
        assert_eq!(
            responses(&done),
            vec![(rpc(9), with_snapshot("Loaded https://a.com/.", "S1"), false)]
        );

        core.handle_tool_call(rpc(10), "go_back", &json!({})); // id 3
        assert!(responses(&core.on_script_result(3, NAV_ACK, false)).is_empty());
        core.on_load_started("https://prev.com/");
        let loaded_actions = core.on_load_finished("https://prev.com/");
        assert_eq!(evals(&loaded_actions), vec![(3, snapshot_js(3))]);
        let done = core.on_script_result(3, "S2", false);
        assert_eq!(
            responses(&done),
            vec![(rpc(10), with_snapshot("Loaded https://prev.com/.", "S2"), false)]
        );
    }

    #[test]
    fn a_navigation_that_never_loads_is_still_an_error_without_a_snapshot() {
        let mut core = core_with_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
        let actions = core.on_timeout(1);
        let (_, text, is_error) = &responses(&actions)[0];
        assert!(*is_error);
        assert!(text.contains("did not finish loading"));
        assert!(evals(&actions).is_empty());
    }

    #[test]
    fn the_snapshot_waits_while_the_page_is_loading() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        // 點擊造成換頁：點擊的結果回來時，新頁面已經在載入。
        core.on_load_started("https://a.com/next");
        let acted = core.on_script_result(2, "Clicked.", false);
        assert!(evals(&acted).is_empty(), "載入中不能取 snapshot");
        assert!(responses(&acted).is_empty());

        let loaded_actions = core.on_load_finished("https://a.com/next");
        assert_eq!(evals(&loaded_actions), vec![(2, snapshot_js(2))]);
        let done = core.on_script_result(2, "Title: Next", false);
        assert_eq!(
            responses(&done),
            vec![(rpc(5), with_snapshot("Clicked.", "Title: Next"), false)]
        );
    }

    #[test]
    fn a_snapshot_already_sent_to_a_page_that_is_leaving_is_sent_again_after_the_new_load() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        let acted = core.on_script_result(2, "Clicked.", false);
        assert_eq!(evals(&acted), vec![(2, snapshot_js(2))]); // 已經送進舊頁面

        // 頁面在 snapshot 回來之前換頁了：舊頁面不會再回結果。
        let started = core.on_load_started("https://a.com/next");
        assert!(evals(&started).is_empty());
        let loaded_actions = core.on_load_finished("https://a.com/next");
        assert_eq!(evals(&loaded_actions), vec![(2, snapshot_js(2))], "新頁面載入完成後重送");

        let done = core.on_script_result(2, "Title: Next", false);
        assert_eq!(
            responses(&done),
            vec![(rpc(5), with_snapshot("Clicked.", "Title: Next"), false)]
        );
    }

    #[test]
    fn a_snapshot_that_was_not_sent_yet_is_not_queued_twice_on_a_new_load() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_load_started("https://a.com/next");
        core.on_script_result(2, "Clicked.", false); // 排隊中
        core.on_load_started("https://a.com/next2"); // 又換頁一次
        let loaded_actions = core.on_load_finished("https://a.com/next2");
        assert_eq!(evals(&loaded_actions), vec![(2, snapshot_js(2))], "只送一次");
    }

    #[test]
    fn a_snapshot_that_fails_does_not_turn_a_successful_action_into_an_error() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_script_result(2, "Clicked.", false);
        let done = core.on_script_result(2, "blocked by the page", true);
        assert_eq!(
            responses(&done),
            vec![(
                rpc(5),
                "Clicked.\n\n(The page snapshot could not be attached: blocked by the page)".into(),
                false
            )]
        );
    }

    #[test]
    fn a_snapshot_script_that_cannot_run_keeps_the_action_result() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_script_result(2, "Clicked.", false);
        let done = core.eval_failed(2, "browser webview not ready");
        let (_, text, is_error) = &responses(&done)[0];
        assert!(!is_error);
        assert!(text.starts_with("Clicked."), "{text}");
        assert!(text.contains("browser webview not ready"), "{text}");
    }

    #[test]
    fn timeout_while_waiting_for_the_snapshot_keeps_the_action_result() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_script_result(2, "Clicked.", false);

        let actions = core.on_timeout(2);
        let (_, text, is_error) = &responses(&actions)[0];
        assert!(!is_error, "動作已經成功，不能因為 snapshot 沒趕上就變成錯誤");
        assert!(text.starts_with("Clicked."), "{text}");
        assert!(text.contains("did not settle"), "{text}");
        assert!(!text.contains("Try the command again"), "不能叫 Claude 重做已經成功的動作");
        // 逾時之後 snapshot 才回來：不能重複回報。
        assert!(core.on_script_result(2, "late", false).is_empty());
    }

    #[test]
    fn timeout_of_a_snapshot_stuck_behind_a_load_releases_the_loading_flag() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_load_started("https://a.com/next");
        core.on_script_result(2, "Clicked.", false); // snapshot 排隊中
        assert!(core.loading);

        let actions = core.on_timeout(2);
        assert!(!responses(&actions)[0].2);
        assert!(!core.loading, "逾時後不能一直卡在載入中");
    }

    #[test]
    fn a_new_navigation_ends_a_call_that_was_waiting_to_take_its_snapshot() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_load_started("https://a.com/next");
        core.on_script_result(2, "Clicked.", false); // snapshot 排隊中

        let actions = core.handle_tool_call(rpc(6), "navigate", &json!({ "url": "https://c.com/" }));
        let (id, text, is_error) = &responses(&actions)[0];
        assert_eq!(id, &rpc(5));
        assert!(!is_error);
        assert!(text.starts_with("Clicked."), "{text}");
        assert!(text.contains("The page changed before this command could run."), "{text}");
    }

    #[test]
    fn the_activity_log_keeps_only_the_action_result_not_the_snapshot() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_script_result(2, "Clicked.", false);
        // 還在等 snapshot：面板上還是「進行中」。
        assert_eq!(core.state(app()).activity[0].status, ActivityStatus::Running);

        core.on_script_result(2, "Title: A\n== lots of page text ==", false);
        let entry = &core.state(app()).activity[0];
        assert_eq!(entry.status, ActivityStatus::Ok);
        assert_eq!(entry.message.as_deref(), Some("Clicked."));
    }

    #[test]
    fn the_action_and_snapshot_together_are_still_capped() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_script_result(2, "Clicked.", false);
        let big = "x".repeat(MAX_RESULT_CHARS + 500);
        let done = core.on_script_result(2, &big, false);
        let (_, text, _) = &responses(&done)[0];
        assert!(text.starts_with("Clicked."));
        assert!(text.ends_with("… [truncated]"));
    }

    #[test]
    fn a_call_that_needs_no_snapshot_leaves_nothing_behind() {
        let mut core = core_with_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(5), "click", &json!({ "ref": 1 })); // id 2
        core.on_script_result(2, "Clicked.", false);
        core.on_script_result(2, "S", false);
        assert!(core.wants_snapshot.is_empty());
        assert!(core.snapshots.is_empty());

        core.handle_tool_call(rpc(6), "click", &json!({ "ref": 1 })); // id 3
        core.on_script_result(3, "no such element", true);
        assert!(core.wants_snapshot.is_empty());
        assert!(core.snapshots.is_empty());
    }

    // ---------- 視覺工具：截圖與座標點擊 ----------

    fn core_with_vision() -> BrowserCore {
        BrowserCore::new(BrowserSettings {
            vision: true,
            ..BrowserSettings::default()
        })
    }

    fn cdps(actions: &[Action]) -> Vec<(u64, String, Value)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Cdp { id, method, params } => Some((*id, method.clone(), params.clone())),
                _ => None,
            })
            .collect()
    }

    fn image_responses(actions: &[Action]) -> Vec<(Value, String, String, String)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::RespondImage { rpc_id, text, mime, data } => {
                    Some((rpc_id.clone(), text.clone(), mime.clone(), data.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// `Runtime.evaluate` 量視窗的協定結果。
    fn measured(w: f64, h: f64, dpr: f64, sx: f64, sy: f64) -> Result<String, String> {
        let value = json!({ "w": w, "h": h, "dpr": dpr, "sx": sx, "sy": sy }).to_string();
        Ok(json!({ "result": { "type": "string", "value": value } }).to_string())
    }

    fn jpeg_b64(w: u16, h: u16, padding: usize) -> String {
        use base64::Engine;
        let mut bytes = crate::browser::domain::image::fake_jpeg(w, h);
        bytes.extend(std::iter::repeat(0u8).take(padding));
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn captured(data: &str) -> Result<String, String> {
        Ok(json!({ "data": data }).to_string())
    }

    /// 開好頁面並完成一次截圖（視窗 1000x700、dpr 1、沒捲動，圖片 1000x700）。呼叫 id：1 開頁、2 截圖。
    fn core_after_screenshot() -> BrowserCore {
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(10), "screenshot", &json!({}));
        core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        core.on_cdp_result(2, captured(&jpeg_b64(1000, 700, 0)));
        core
    }

    #[test]
    fn vision_tools_are_refused_when_the_server_has_them_off() {
        let mut core = core_without_auto_snapshot();
        open_page_quietly(&mut core, "https://a.com/");
        let actions = core.handle_tool_call(rpc(5), "screenshot", &json!({}));
        let (_, text, is_error) = &responses(&actions)[0];
        assert!(*is_error);
        assert!(text.contains("WEBVIEW_BROWSER_VISION"), "{text}");
        assert!(cdps(&actions).is_empty());
    }

    #[test]
    fn screenshot_needs_an_open_page_that_is_not_loading() {
        let mut core = core_with_vision();
        let blank = core.handle_tool_call(rpc(1), "screenshot", &json!({}));
        assert_eq!(
            responses(&blank),
            vec![(rpc(1), "No page is open yet. Call navigate first.".into(), true)]
        );

        open_page_quietly(&mut core, "https://a.com/");
        core.on_load_started("https://a.com/next");
        let loading = core.handle_tool_call(rpc(2), "screenshot", &json!({}));
        assert!(responses(&loading)[0].1.contains("still loading"));
        assert!(cdps(&loading).is_empty());
    }

    #[test]
    fn screenshot_measures_then_captures_and_answers_with_an_image() {
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/"); // id 1
        let start = core.handle_tool_call(rpc(10), "screenshot", &json!({})); // id 2
        let c = cdps(&start);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].1, "Runtime.evaluate");
        assert!(responses(&start).is_empty());

        let measure = core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        let c = cdps(&measure);
        assert_eq!(c[0].1, "Page.captureScreenshot");
        assert_eq!(c[0].2["format"], "jpeg");
        assert_eq!(c[0].2["quality"], 70);
        assert_eq!(c[0].2["clip"]["width"], 1000.0);
        assert_eq!(c[0].2["clip"]["scale"], 1.0);

        let done = core.on_cdp_result(2, captured(&jpeg_b64(1000, 700, 0)));
        let img = image_responses(&done);
        assert_eq!(img.len(), 1);
        assert_eq!(img[0].0, rpc(10));
        assert!(img[0].1.contains("1000x700"), "{}", img[0].1);
        assert_eq!(img[0].2, "image/jpeg");
        assert_eq!(img[0].3, jpeg_b64(1000, 700, 0));
        assert!(responses(&done).is_empty());
        assert_eq!(core.state(app()).activity[0].status, ActivityStatus::Ok);
    }

    #[test]
    fn a_big_or_scaled_screen_is_shrunk_so_the_long_edge_fits() {
        // 1920x1080 的視窗、螢幕縮放 150%：圖片原本會是 2880 像素寬，所以 scale 要壓到 1280/2880。
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(10), "screenshot", &json!({}));
        let measure = core.on_cdp_result(2, measured(1920.0, 1080.0, 1.5, 0.0, 0.0));
        let scale = cdps(&measure)[0].2["clip"]["scale"].as_f64().unwrap();
        assert!((scale - 1280.0 / 2880.0).abs() < 1e-9, "{scale}");

        // 小視窗不放大。
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(10), "screenshot", &json!({}));
        let measure = core.on_cdp_result(2, measured(800.0, 600.0, 1.0, 0.0, 0.0));
        assert_eq!(cdps(&measure)[0].2["clip"]["scale"], 1.0);
    }

    #[test]
    fn an_image_wider_than_expected_is_taken_again_smaller() {
        // 瀏覽器實際給的圖比預期大（螢幕縮放的算法不同）：照實際大小再縮一次，不能把超大圖送出去。
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(10), "screenshot", &json!({}));
        core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        let retry = core.on_cdp_result(2, captured(&jpeg_b64(2560, 1792, 0)));
        assert!(image_responses(&retry).is_empty());
        let c = cdps(&retry);
        assert_eq!(c[0].1, "Page.captureScreenshot");
        assert!((c[0].2["clip"]["scale"].as_f64().unwrap() - 0.5).abs() < 1e-9);
        assert_eq!(c[0].2["quality"], 70);

        let done = core.on_cdp_result(2, captured(&jpeg_b64(1280, 896, 0)));
        assert_eq!(image_responses(&done).len(), 1);
    }

    #[test]
    fn an_encoded_image_that_is_too_big_is_retried_once_with_lower_quality() {
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(10), "screenshot", &json!({}));
        core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        let big = jpeg_b64(1000, 700, 1_100_000);
        assert!(big.len() > VISION_MAX_BASE64);

        let retry = core.on_cdp_result(2, captured(&big));
        let c = cdps(&retry);
        assert_eq!(c[0].2["quality"], 50);
        assert!((c[0].2["clip"]["scale"].as_f64().unwrap() - 0.6).abs() < 1e-9);

        // 還是太大：放棄，回錯誤，不送圖。
        let giveup = core.on_cdp_result(2, captured(&big));
        assert!(image_responses(&giveup).is_empty());
        let (_, text, is_error) = &responses(&giveup)[0];
        assert!(*is_error);
        assert!(text.contains("too large"), "{text}");
    }

    #[test]
    fn browser_errors_and_garbage_answers_become_tool_errors() {
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(10), "screenshot", &json!({}));
        let a = core.on_cdp_result(2, Err("boom".into()));
        assert!(responses(&a)[0].1.contains("boom"));
        assert!(responses(&a)[0].2);

        core.handle_tool_call(rpc(11), "screenshot", &json!({}));
        let b = core.on_cdp_result(3, Ok("not json".into()));
        assert!(responses(&b)[0].2);

        core.handle_tool_call(rpc(12), "screenshot", &json!({}));
        core.on_cdp_result(4, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        let c = core.on_cdp_result(4, captured("!!!"));
        assert!(responses(&c)[0].2);
        assert!(image_responses(&c).is_empty());
    }

    #[test]
    fn a_late_protocol_answer_after_the_timeout_is_ignored() {
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(10), "screenshot", &json!({}));
        let timeout = core.on_timeout(2);
        assert!(responses(&timeout)[0].1.contains("did not answer"));
        assert!(core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0)).is_empty());
    }

    #[test]
    fn click_at_needs_a_screenshot_and_valid_numbers() {
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        let none = core.handle_tool_call(rpc(5), "click_at", &json!({ "x": 1, "y": 2 }));
        assert!(responses(&none)[0].1.contains("Take a screenshot first"));

        let mut core = core_after_screenshot();
        let bad = core.handle_tool_call(rpc(6), "click_at", &json!({ "x": 1 }));
        assert!(responses(&bad)[0].1.contains("x and y"));
        assert!(cdps(&bad).is_empty());
    }

    #[test]
    fn click_at_converts_image_pixels_to_page_pixels_and_sends_a_real_click() {
        // 圖片 1000x700 對應視窗 1000x700：座標一樣。換一張縮小的圖（500x350）時座標要放大 2 倍。
        let mut core = core_with_vision();
        open_page_quietly(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(10), "screenshot", &json!({}));
        core.on_cdp_result(2, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        core.on_cdp_result(2, captured(&jpeg_b64(500, 350, 0)));

        core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 100, "y": 50 })); // id 3
        let moved = core.on_cdp_result(3, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        let c = cdps(&moved);
        assert_eq!(c[0].1, "Input.dispatchMouseEvent");
        assert_eq!(c[0].2["type"], "mouseMoved");
        assert_eq!(c[0].2["x"], 200.0);
        assert_eq!(c[0].2["y"], 100.0);

        let pressed = core.on_cdp_result(3, Ok("{}".into()));
        let c = cdps(&pressed);
        assert_eq!(c[0].2["type"], "mousePressed");
        assert_eq!(c[0].2["button"], "left");
        assert_eq!(c[0].2["clickCount"], 1);
        assert!(responses(&pressed).is_empty());

        let released = core.on_cdp_result(3, Ok("{}".into()));
        assert_eq!(cdps(&released)[0].2["type"], "mouseReleased");

        let done = core.on_cdp_result(3, Ok("{}".into()));
        assert_eq!(
            responses(&done),
            vec![(rpc(11), "Clicked at (100, 50) in the screenshot.".into(), false)]
        );
    }

    #[test]
    fn click_at_refuses_when_the_page_was_scrolled_or_resized_since_the_screenshot() {
        for (w, h, sy) in [(1000.0, 700.0, 300.0), (800.0, 700.0, 0.0), (1000.0, 600.0, 0.0)] {
            let mut core = core_after_screenshot();
            core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 10, "y": 10 }));
            let actions = core.on_cdp_result(3, measured(w, h, 1.0, 0.0, sy));
            let (_, text, is_error) = &responses(&actions)[0];
            assert!(*is_error);
            assert!(text.contains("Take a new screenshot"), "{text}");
            assert!(cdps(&actions).is_empty(), "不能送出滑鼠事件");
        }
    }

    #[test]
    fn click_at_allows_sub_pixel_scroll_differences() {
        let mut core = core_after_screenshot();
        core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 10, "y": 10 }));
        let actions = core.on_cdp_result(3, measured(1000.0, 700.0, 1.0, 0.0, 0.4));
        assert_eq!(cdps(&actions)[0].2["type"], "mouseMoved");
    }

    #[test]
    fn click_at_outside_the_image_is_refused() {
        let mut core = core_after_screenshot();
        core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 1001, "y": 10 }));
        let actions = core.on_cdp_result(3, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        let (_, text, is_error) = &responses(&actions)[0];
        assert!(*is_error);
        assert!(text.contains("outside the screenshot"), "{text}");
        assert!(text.contains("1000x700"), "{text}");
    }

    #[test]
    fn a_new_page_makes_the_old_screenshot_unusable() {
        let mut core = core_after_screenshot();
        core.on_load_started("https://b.com/");
        core.on_load_finished("https://b.com/");
        let actions = core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 10, "y": 10 }));
        assert!(responses(&actions)[0].1.contains("Take a screenshot first"));
    }

    #[test]
    fn a_click_that_fails_halfway_is_reported_and_forgotten() {
        let mut core = core_after_screenshot();
        core.handle_tool_call(rpc(11), "click_at", &json!({ "x": 10, "y": 10 }));
        core.on_cdp_result(3, measured(1000.0, 700.0, 1.0, 0.0, 0.0));
        let failed = core.on_cdp_result(3, Err("target closed".into()));
        assert!(responses(&failed)[0].2);
        assert!(core.on_cdp_result(3, Ok("{}".into())).is_empty());
    }

    #[test]
    fn vision_limits_match_the_real_browser_check_script() {
        // check/vision.mjs 是用真的 Edge 驗證截圖大小的腳本；兩邊的上限不一致，
        // 腳本驗的就不是實際會送出去的東西。
        const VISION_MJS: &str = include_str!("../page_runtime/check/vision.mjs");
        assert_eq!(VISION_MAX_EDGE, 1280.0);
        assert!(VISION_MJS.contains("const MAX_EDGE = 1280;"));
        assert_eq!(VISION_MAX_BASE64, 1_400_000);
        assert!(VISION_MJS.contains("1_400_000"));
    }

    // ---- 使用者在面板上的操作（不是工具呼叫） ----

    #[test]
    fn user_navigate_loads_without_registering_a_call_or_logging_activity() {
        let mut core = core_without_auto_snapshot();
        let actions = core.user_navigate("example.com");
        assert_eq!(
            actions,
            vec![
                Action::LoadUrl { id: None, url: "https://example.com".into() },
                Action::PushState,
            ]
        );
        assert!(timers(&actions).is_empty());
        assert!(core.loading);
        assert_eq!(core.nav_waiting, None);
        assert!(core.state(app()).activity.is_empty());
        // 使用者的操作沒佔用內部 id：Claude 的第一個呼叫還是 id 1。
        let next = core.handle_tool_call(rpc(8), "navigate", &json!({ "url": "a.com" }));
        assert_eq!(timers(&next), vec![(1, tools::DEFAULT_TIMEOUT_SECS)]);
    }

    #[test]
    fn user_navigate_rejects_bad_schemes_and_only_reports_the_reason() {
        for bad in ["file:///c:/x", "javascript:alert(1)", "data:text/html,x", "ftp://a.com"] {
            let mut core = core_without_auto_snapshot();
            let actions = core.user_navigate(bad);
            assert_eq!(actions, vec![Action::PushState], "{bad}");
            assert!(!core.loading, "{bad}");
            assert_eq!(
                core.state(app()).nav_error.as_deref(),
                Some("only http:// and https:// URLs are allowed"),
                "{bad}"
            );
        }
        let mut core = core_without_auto_snapshot();
        core.user_navigate("  ");
        assert_eq!(core.state(app()).nav_error.as_deref(), Some("url is required"));
    }

    #[test]
    fn user_navigate_interrupts_a_waiting_call_and_queued_scripts() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        core.handle_tool_call(rpc(2), "navigate", &json!({ "url": "https://b.com/" })); // id 2
        core.handle_tool_call(rpc(3), "click", &json!({ "ref": 1 })); // id 3, 排隊
        let actions = core.user_navigate("c.com");
        assert_eq!(
            responses(&actions),
            vec![
                (rpc(2), "Interrupted: the user navigated the page.".into(), true),
                (rpc(3), "The page changed before this command could run.".into(), true),
            ]
        );
        assert_eq!(loads(&actions), vec![(None, "https://c.com".into())]);
        assert_eq!(core.nav_waiting, None);
        // 使用者的頁面載入完成時，不會回覆已經結束的呼叫，排隊的腳本也不會再跑。
        let done = core.on_load_finished("https://c.com/");
        assert!(responses(&done).is_empty());
        assert!(evals(&done).is_empty());
    }

    #[test]
    fn user_reload_needs_an_open_page_and_does_not_register_a_call() {
        let mut core = core_without_auto_snapshot();
        assert!(core.user_reload().is_empty());
        assert!(!core.loading);

        open_page(&mut core, "https://a.com/");
        let actions = core.user_reload();
        assert_eq!(actions, vec![Action::Reload { id: None }, Action::PushState]);
        assert!(core.loading);
        assert!(core.state(app()).activity.iter().all(|e| e.tool == "navigate"));
        assert_eq!(core.state(app()).activity.len(), 1, "只有 open_page 那一筆");
    }

    #[test]
    fn user_go_back_asks_for_the_native_back_and_leaves_loading_to_the_webview() {
        let mut core = core_without_auto_snapshot();
        open_page(&mut core, "https://a.com/");
        let actions = core.user_go_back();
        assert_eq!(actions, vec![Action::GoBack]);
        assert!(!core.loading);
        assert_eq!(core.state(app()).activity.len(), 1);
    }

    #[test]
    fn user_go_back_interrupts_a_waiting_navigation() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
        let actions = core.user_go_back();
        assert_eq!(
            responses(&actions),
            vec![(rpc(1), "Interrupted: the user navigated the page.".into(), true)]
        );
        assert_eq!(actions.last(), Some(&Action::GoBack));
    }

    #[test]
    fn a_failed_user_action_is_shown_and_the_next_load_clears_it() {
        let mut core = core_without_auto_snapshot();
        core.user_navigate("a.com");
        let actions = core.navigation_failed(None, "webview gone");
        assert_eq!(actions, vec![Action::PushState]);
        assert!(!core.loading);
        assert_eq!(core.state(app()).nav_error.as_deref(), Some("webview gone"));
        core.on_load_started("https://b.com/");
        assert_eq!(core.state(app()).nav_error, None);
    }

    #[test]
    fn a_failed_tool_navigation_goes_to_claude_not_to_the_panel() {
        let mut core = core_without_auto_snapshot();
        core.handle_tool_call(rpc(1), "navigate", &json!({ "url": "https://a.com/" }));
        core.navigation_failed(Some(1), "webview gone");
        assert_eq!(core.state(app()).nav_error, None);
    }
}
