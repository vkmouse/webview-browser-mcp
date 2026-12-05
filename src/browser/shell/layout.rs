//! 把 `domain::layout` 算出的版面轉成 wry 的 `Rect`（單位：邏輯像素）。
//!
//! 版面怎麼切（面板展開 / 折疊的高度、視窗太矮時怎麼辦）都在 `domain::layout`，那邊有測試；
//! 這裡只做型別轉換。

use wry::dpi::{LogicalPosition, LogicalSize};
use wry::Rect;

use crate::browser::domain::layout::{self, Area};

fn to_rect(area: Area) -> Rect {
    Rect {
        position: LogicalPosition::new(area.x, area.y).into(),
        size: LogicalSize::new(area.width, area.height).into(),
    }
}

/// 依視窗內部大小與面板是否折疊，切出 (面板區, 瀏覽器區)。
pub fn split(width: u32, height: u32, collapsed: bool) -> (Rect, Rect) {
    let s = layout::split(width, height, collapsed);
    (to_rect(s.ui), to_rect(s.browser))
}
