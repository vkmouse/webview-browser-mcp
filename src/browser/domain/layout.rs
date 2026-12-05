//! 視窗版面的純計算（單位：邏輯像素）：上方是 Vue 面板，下方是瀏覽器。
//!
//! 這裡不碰 wry，所以 Linux 上也能測；實際轉成 wry 的 `Rect` 在 `shell/layout.rs`。
//!
//! 面板有兩種高度：展開（工具列 + 說明列 + AI 操作紀錄）與折疊（只剩工具列）。
//! 折疊與否由面板（前端）決定、經 IPC 通知 Rust，之後視窗縮放一律用「目前的」高度重算，
//! 不再用固定值。

/// 面板展開時的高度。
pub const EXPANDED_HEIGHT: u32 = 140;

/// 面板折疊時的高度，也就是前端 `StatusBar.vue` 的高度。
pub const COLLAPSED_HEIGHT: u32 = 40;

/// 一塊矩形區域（左上角 + 大小）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// 把視窗切成上下兩塊。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Split {
    /// 上方的 Vue 面板。
    pub ui: Area,
    /// 下方瀏覽網頁的區域。
    pub browser: Area,
}

/// 面板目前該有的高度。
pub fn panel_height(collapsed: bool) -> u32 {
    if collapsed {
        COLLAPSED_HEIGHT
    } else {
        EXPANDED_HEIGHT
    }
}

/// 依視窗內部大小與面板是否折疊，切出 (面板區, 瀏覽器區)。
/// 視窗比面板還矮時，瀏覽器區高度為 0。
pub fn split(width: u32, height: u32, collapsed: bool) -> Split {
    let panel_h = panel_height(collapsed);
    Split {
        ui: Area {
            x: 0,
            y: 0,
            width,
            height: panel_h,
        },
        browser: Area {
            x: 0,
            y: panel_h,
            width,
            height: height.saturating_sub(panel_h),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_panel_is_shorter_than_expanded() {
        assert!(COLLAPSED_HEIGHT < EXPANDED_HEIGHT);
        assert_eq!(panel_height(false), EXPANDED_HEIGHT);
        assert_eq!(panel_height(true), COLLAPSED_HEIGHT);
    }

    #[test]
    fn expanded_split_keeps_the_original_140px_panel() {
        let s = split(1280, 900, false);
        assert_eq!(
            s.ui,
            Area {
                x: 0,
                y: 0,
                width: 1280,
                height: 140
            }
        );
        assert_eq!(
            s.browser,
            Area {
                x: 0,
                y: 140,
                width: 1280,
                height: 760
            }
        );
    }

    #[test]
    fn collapsing_gives_the_freed_height_to_the_browser() {
        let expanded = split(1280, 900, false);
        let collapsed = split(1280, 900, true);
        assert_eq!(collapsed.ui.height, COLLAPSED_HEIGHT);
        assert_eq!(collapsed.browser.y, COLLAPSED_HEIGHT);
        assert_eq!(
            collapsed.browser.height - expanded.browser.height,
            EXPANDED_HEIGHT - COLLAPSED_HEIGHT
        );
    }

    #[test]
    fn the_two_areas_always_fill_the_window_without_a_gap_or_overlap() {
        for collapsed in [false, true] {
            for (w, h) in [(1280, 900), (800, 600), (320, 200), (1920, 1080)] {
                let s = split(w, h, collapsed);
                assert_eq!(s.ui.y, 0);
                assert_eq!(s.browser.y, s.ui.height, "瀏覽器緊接在面板下面");
                assert_eq!(s.ui.height + s.browser.height, h, "上下加起來剛好是視窗高度");
                assert_eq!(s.ui.width, w);
                assert_eq!(s.browser.width, w);
            }
        }
    }

    #[test]
    fn resizing_uses_the_current_panel_height_not_a_fixed_one() {
        // 折疊之後縮放視窗，瀏覽器區的位置與高度都要以折疊的高度計算。
        let s = split(1000, 500, true);
        assert_eq!(s.browser.y, COLLAPSED_HEIGHT);
        assert_eq!(s.browser.height, 500 - COLLAPSED_HEIGHT);
        let s = split(1000, 500, false);
        assert_eq!(s.browser.y, EXPANDED_HEIGHT);
        assert_eq!(s.browser.height, 500 - EXPANDED_HEIGHT);
    }

    #[test]
    fn a_window_shorter_than_the_panel_leaves_the_browser_no_room() {
        let s = split(800, 100, false);
        assert_eq!(s.browser.height, 0);
        // 折疊時同樣的視窗高度還放得下瀏覽器。
        let s = split(800, 100, true);
        assert_eq!(s.browser.height, 100 - COLLAPSED_HEIGHT);
        // 連工具列都放不下也不會減出負數。
        let s = split(800, 10, true);
        assert_eq!(s.browser.height, 0);
    }
}
