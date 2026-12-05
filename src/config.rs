//! 啟動設定：命令列旗標與環境變數，旗標優先。
//!
//!   --vision / WEBVIEW_BROWSER_VISION=1
//!       提供選配的 browser_screenshot / browser_click_at（截圖與座標點擊），預設不提供。
//!   --data-dir <path> / WEBVIEW_BROWSER_DATA_DIR
//!       瀏覽器的登入狀態 / cookie 資料夾。預設：Windows 是 %LOCALAPPDATA%\webview-browser-mcp\browser-data；
//!       Linux 是 $XDG_DATA_HOME（沒有就用 ~/.local/share）下的 webview-browser-mcp/browser-data。
//!   --stdio
//!       接受並忽略（這個程式本來就只走 stdio；保留是為了不讓舊的 `claude mcp add` 指令壞掉）。
//!
//! 解析邏輯不直接碰 `std::env`（由呼叫端傳入），測試才能在任何平台用任意輸入跑。

use std::ffi::OsString;
use std::path::PathBuf;

use crate::browser::domain::settings::BrowserSettings;

const APP_DIR_NAME: &str = "webview-browser-mcp";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub vision: bool,
    pub data_dir: PathBuf,
}

impl Config {
    /// 瀏覽器模組只認這個結構，不自己讀旗標或環境變數。
    /// 只有 Windows 與 Linux 會開視窗，其他平台沒有人呼叫。
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    pub fn browser_settings(&self) -> BrowserSettings {
        BrowserSettings {
            vision: self.vision,
            ..BrowserSettings::default()
        }
    }
}

/// 解析結果：要嘛是設定，要嘛是使用者要看說明。
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Config),
    Help,
}

pub const USAGE: &str = "\
webview-browser-mcp：內建瀏覽器視窗的瀏覽器 MCP server（stdio）。Windows 用 WebView2，Linux 用 WebKitGTK。

用法：webview-browser-mcp [--vision] [--data-dir <path>]

  --vision           提供 browser_screenshot / browser_click_at（環境變數 WEBVIEW_BROWSER_VISION=1）
  --data-dir <path>  登入狀態 / cookie 資料夾（環境變數 WEBVIEW_BROWSER_DATA_DIR）
  --stdio            接受並忽略
  -h, --help         顯示這段說明

旗標優先於環境變數。";

/// `args` 不含程式名稱；`env` 查環境變數，沒有或是空字串都回 `None`。
pub fn parse<I, F>(args: I, env: F) -> Result<Parsed, String>
where
    I: IntoIterator<Item = OsString>,
    F: Fn(&str) -> Option<OsString>,
{
    let env = |key: &str| env(key).filter(|v| !v.to_string_lossy().trim().is_empty());

    let mut vision_flag = false;
    let mut data_dir_flag: Option<PathBuf> = None;

    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let arg = arg.to_string_lossy().into_owned();
        match arg.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--stdio" => {}
            "--vision" => vision_flag = true,
            "--data-dir" => match it.next() {
                Some(v) if !v.is_empty() => data_dir_flag = Some(PathBuf::from(v)),
                _ => return Err("--data-dir 後面要接資料夾路徑。".into()),
            },
            other => {
                if let Some(v) = other.strip_prefix("--data-dir=") {
                    if v.is_empty() {
                        return Err("--data-dir 後面要接資料夾路徑。".into());
                    }
                    data_dir_flag = Some(PathBuf::from(v));
                } else {
                    return Err(format!("不認得的參數：{other}（用 --help 看可用的旗標）"));
                }
            }
        }
    }

    // 只有明確設成 1 才開啟，和舊的 MCP_BROWSER_VISION 一樣。
    let vision = vision_flag
        || env("WEBVIEW_BROWSER_VISION")
            .map(|v| v.to_string_lossy().trim() == "1")
            .unwrap_or(false);

    let data_dir = data_dir_flag
        .or_else(|| env("WEBVIEW_BROWSER_DATA_DIR").map(PathBuf::from))
        .or_else(|| {
            env("LOCALAPPDATA")
                .map(|base| PathBuf::from(base).join(APP_DIR_NAME).join("browser-data"))
        })
        // Linux：照 XDG 規範放在 $XDG_DATA_HOME，沒有的話用 ~/.local/share。
        .or_else(|| {
            env("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    env("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
                })
                .map(|base| base.join(APP_DIR_NAME).join("browser-data"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join(APP_DIR_NAME).join("browser-data"));

    Ok(Parsed::Run(Config { vision, data_dir }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn run(args: &[&str], env: &[(&str, &str)]) -> Result<Parsed, String> {
        let env: HashMap<String, OsString> = env
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        parse(args.iter().map(OsString::from), |k| env.get(k).cloned())
    }

    fn cfg(args: &[&str], env: &[(&str, &str)]) -> Config {
        match run(args, env).unwrap() {
            Parsed::Run(c) => c,
            Parsed::Help => panic!("expected a config"),
        }
    }

    #[test]
    fn defaults_are_vision_off_and_a_folder_under_localappdata() {
        let c = cfg(&[], &[("LOCALAPPDATA", "C:\\Users\\me\\AppData\\Local")]);
        assert!(!c.vision);
        assert_eq!(
            c.data_dir,
            PathBuf::from("C:\\Users\\me\\AppData\\Local")
                .join("webview-browser-mcp")
                .join("browser-data")
        );
    }

    #[test]
    fn without_localappdata_the_data_dir_falls_back_to_the_temp_folder() {
        let c = cfg(&[], &[]);
        assert_eq!(
            c.data_dir,
            std::env::temp_dir()
                .join("webview-browser-mcp")
                .join("browser-data")
        );
    }

    #[test]
    fn on_linux_the_data_dir_follows_xdg_then_home() {
        let c = cfg(&[], &[("XDG_DATA_HOME", "/x/share"), ("HOME", "/home/me")]);
        assert_eq!(
            c.data_dir,
            PathBuf::from("/x/share/webview-browser-mcp/browser-data")
        );
        let c = cfg(&[], &[("HOME", "/home/me")]);
        assert_eq!(
            c.data_dir,
            PathBuf::from("/home/me/.local/share/webview-browser-mcp/browser-data")
        );
    }

    #[test]
    fn localappdata_wins_over_xdg_and_home() {
        let c = cfg(
            &[],
            &[
                ("LOCALAPPDATA", "C:\\L"),
                ("XDG_DATA_HOME", "/x"),
                ("HOME", "/h"),
            ],
        );
        assert_eq!(
            c.data_dir,
            PathBuf::from("C:\\L")
                .join("webview-browser-mcp")
                .join("browser-data")
        );
    }

    #[test]
    fn vision_can_come_from_the_flag_or_from_the_environment() {
        assert!(cfg(&["--vision"], &[]).vision);
        assert!(cfg(&[], &[("WEBVIEW_BROWSER_VISION", "1")]).vision);
        assert!(cfg(&[], &[("WEBVIEW_BROWSER_VISION", " 1 ")]).vision);
    }

    #[test]
    fn only_the_exact_value_1_turns_vision_on_through_the_environment() {
        for v in ["0", "true", "yes", "on", ""] {
            assert!(!cfg(&[], &[("WEBVIEW_BROWSER_VISION", v)]).vision, "{v:?}");
        }
    }

    #[test]
    fn the_flag_wins_over_the_environment_for_the_data_dir() {
        let c = cfg(
            &["--data-dir", "D:\\flag"],
            &[
                ("WEBVIEW_BROWSER_DATA_DIR", "D:\\env"),
                ("LOCALAPPDATA", "C:\\L"),
            ],
        );
        assert_eq!(c.data_dir, PathBuf::from("D:\\flag"));
    }

    #[test]
    fn the_environment_wins_over_the_default_for_the_data_dir() {
        let c = cfg(
            &[],
            &[
                ("WEBVIEW_BROWSER_DATA_DIR", "D:\\env"),
                ("LOCALAPPDATA", "C:\\L"),
            ],
        );
        assert_eq!(c.data_dir, PathBuf::from("D:\\env"));
    }

    #[test]
    fn data_dir_accepts_the_equals_form() {
        assert_eq!(
            cfg(&["--data-dir=D:\\x"], &[]).data_dir,
            PathBuf::from("D:\\x")
        );
    }

    #[test]
    fn an_empty_environment_value_counts_as_unset() {
        let c = cfg(
            &[],
            &[
                ("WEBVIEW_BROWSER_DATA_DIR", "  "),
                ("LOCALAPPDATA", "C:\\L"),
            ],
        );
        assert_eq!(
            c.data_dir,
            PathBuf::from("C:\\L")
                .join("webview-browser-mcp")
                .join("browser-data")
        );
    }

    #[test]
    fn the_old_stdio_flag_is_accepted_and_ignored() {
        assert_eq!(cfg(&["--stdio"], &[]), cfg(&[], &[]));
        assert!(cfg(&["--stdio", "--vision"], &[]).vision);
    }

    #[test]
    fn the_old_mcp_browser_variables_are_not_read_any_more() {
        let c = cfg(
            &[],
            &[
                ("MCP_BROWSER_VISION", "1"),
                ("MCP_BROWSER_DATA_DIR", "D:\\old"),
            ],
        );
        assert!(!c.vision);
        assert_ne!(c.data_dir, PathBuf::from("D:\\old"));
    }

    #[test]
    fn unknown_flags_and_a_missing_data_dir_value_are_errors() {
        assert!(run(&["--bogus"], &[]).unwrap_err().contains("--bogus"));
        assert!(run(&["--data-dir"], &[]).is_err());
        assert!(run(&["--data-dir="], &[]).is_err());
    }

    #[test]
    fn help_is_recognised() {
        assert_eq!(run(&["--help"], &[]).unwrap(), Parsed::Help);
        assert_eq!(run(&["-h"], &[]).unwrap(), Parsed::Help);
    }

    #[test]
    fn browser_settings_carry_the_vision_switch_only() {
        let c = cfg(&["--vision"], &[]);
        assert_eq!(
            c.browser_settings(),
            BrowserSettings {
                vision: true,
                ..BrowserSettings::default()
            }
        );
    }
}
