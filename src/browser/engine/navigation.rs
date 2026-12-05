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

/// 一次 `Page.captureScreenshot` 的參數。`attempt` 從 1 開始，最多重拍一次。
#[derive(Debug, Clone, Copy)]
struct Capture {
    view: View,
    scale: f64,
    quality: u32,
    attempt: u8,
}

#[derive(Debug, Clone, Copy)]
enum VisionStep {
    /// 等 `Runtime.evaluate` 量視窗的結果。
    Measure,
    /// 等 `Page.captureScreenshot`。
    Capture(Capture),
    /// 等第 `next` 個滑鼠事件（mouseMoved、mousePressed、mouseReleased）送完。
    Click {
        next: usize,
        img_x: f64,
        img_y: f64,
        css_x: f64,
        css_y: f64,
    },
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
    LoadUrl {
        id: Option<u64>,
        url: String,
    },
    /// `id` 的意義同 `LoadUrl`。
    Reload {
        id: Option<u64>,
    },
    /// 使用者按了面板的「上一頁」。Claude 的 `go_back` 工具是腳本型（在網頁裡呼叫
    /// `history.back()`），這個則直接叫 WebView2 回上一頁。
    GoBack,
    Eval {
        id: u64,
        js: String,
    },
    /// 對 WebView2 下一個 DevTools 協定指令（截圖、座標點擊用）；結果之後由
    /// `BrowserCore::on_cdp_result` 收。
    Cdp {
        id: u64,
        method: String,
        params: Value,
    },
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
    StartTimer {
        id: u64,
        secs: u64,
    },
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
                    self.finish(
                        id,
                        "No page is open yet. Call navigate first.",
                        true,
                        &mut out,
                    );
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
            self.finish(
                id,
                "The page is still loading. Try again in a moment.",
                true,
                out,
            );
            return;
        }
        let mut click = None;
        if is_click {
            let n = |k: &str| {
                args.get(k)
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
            };
            let (Some(x), Some(y)) = (n("x"), n("y")) else {
                self.finish(
                    id,
                    "x and y are required numbers (pixels in the latest screenshot).",
                    true,
                    out,
                );
                return;
            };
            if self.last_shot.is_none() {
                self.finish(
                    id,
                    "There is no screenshot to click on. Take a screenshot first.",
                    true,
                    out,
                );
                return;
            }
            click = Some((x, y));
        }
        self.vision.insert(
            id,
            VisionJob {
                click,
                step: VisionStep::Measure,
            },
        );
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
                self.finish(
                    id,
                    &format!("The browser could not do that: {e}"),
                    true,
                    &mut out,
                );
                return out;
            }
        };
        let Ok(v) = serde_json::from_str::<Value>(&body) else {
            self.finish(
                id,
                "The browser sent back an answer that could not be read.",
                true,
                &mut out,
            );
            return out;
        };
        match job.step {
            VisionStep::Measure => self.vision_measured(id, job.click, &v, &mut out),
            VisionStep::Capture(capture) => self.vision_captured(id, capture, &v, &mut out),
            VisionStep::Click {
                next,
                img_x,
                img_y,
                css_x,
                css_y,
            } => {
                if next + 1 < MOUSE_EVENTS.len() {
                    out.push(mouse_action(id, next + 1, css_x, css_y));
                    self.vision.insert(
                        id,
                        VisionJob {
                            click: job.click,
                            step: VisionStep::Click {
                                next: next + 1,
                                img_x,
                                img_y,
                                css_x,
                                css_y,
                            },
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

    fn vision_measured(
        &mut self,
        id: u64,
        click: Option<(f64, f64)>,
        v: &Value,
        out: &mut Vec<Action>,
    ) {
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
                    step: VisionStep::Capture(Capture {
                        view,
                        scale,
                        quality: VISION_QUALITY,
                        attempt: 1,
                    }),
                },
            );
            return;
        };

        let Some(shot) = self.last_shot else {
            self.finish(
                id,
                "There is no screenshot to click on. Take a screenshot first.",
                true,
                out,
            );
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
                step: VisionStep::Click {
                    next: 0,
                    img_x,
                    img_y,
                    css_x,
                    css_y,
                },
            },
        );
    }

    fn vision_captured(&mut self, id: u64, capture: Capture, v: &Value, out: &mut Vec<Action>) {
        let Capture {
            view,
            scale,
            quality,
            attempt,
        } = capture;
        let Some(data) = v["data"].as_str().filter(|d| !d.is_empty()) else {
            self.finish(id, "The browser returned no image.", true, out);
            return;
        };
        let Some((img_w, img_h)) = jpeg_size_from_base64(data) else {
            self.finish(
                id,
                "The browser returned an image that could not be read.",
                true,
                out,
            );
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
                    step: VisionStep::Capture(Capture {
                        view,
                        scale: new_scale,
                        quality: new_quality,
                        attempt: 2,
                    }),
                },
            );
            return;
        }
        if too_wide || too_big {
            self.finish(
                id,
                "The screenshot is too large to send, even after shrinking it.",
                true,
                out,
            );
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
mod tests;
