//! 圖片小工具（純函式）：從 JPEG 的檔頭讀出像素大小。
//!
//! 截圖後要知道「實際」的像素大小，才能把模型給的圖片座標換算回頁面座標（螢幕縮放比例
//! 不同時，圖片大小不一定等於頁面的 CSS 像素大小）。

use base64::Engine;

/// 從 JPEG 的 SOF 區段讀出 `(寬, 高)`；不是 JPEG 或檔頭壞掉回 `None`。
pub fn jpeg_size(buf: &[u8]) -> Option<(u32, u32)> {
    if buf.len() < 4 || buf[0] != 0xff || buf[1] != 0xd8 {
        return None;
    }
    let mut i = 2;
    while i + 9 < buf.len() {
        if buf[i] != 0xff {
            return None;
        }
        let marker = buf[i + 1];
        let len = u16::from_be_bytes([buf[i + 2], buf[i + 3]]) as usize;
        // SOF0..SOF15，但 C4（DHT）、C8（JPG）、CC（DAC）不是。
        let is_sof = (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker);
        if is_sof {
            let h = u16::from_be_bytes([buf[i + 5], buf[i + 6]]) as u32;
            let w = u16::from_be_bytes([buf[i + 7], buf[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

/// base64 字串解碼後，讀出 JPEG 的 `(寬, 高)`。
pub fn jpeg_size_from_base64(data: &str) -> Option<(u32, u32)> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    jpeg_size(&bytes)
}

/// 測試用：最小的 JPEG 檔頭（SOI + APP0 + SOF0），其他測試也會用到。
#[cfg(test)]
pub fn fake_jpeg(w: u16, h: u16) -> Vec<u8> {
    let mut v = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
    v.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    v.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&[0x03, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_width_and_height_from_the_sof_segment() {
        assert_eq!(jpeg_size(&fake_jpeg(1280, 720)), Some((1280, 720)));
        assert_eq!(jpeg_size(&fake_jpeg(7, 9)), Some((7, 9)));
    }

    #[test]
    fn skips_the_dht_marker_that_looks_like_a_sof() {
        // 在 SOF 前面放一個 DHT（FFC4）區段，不能把它當成 SOF。
        let mut v = vec![0xff, 0xd8, 0xff, 0xc4, 0x00, 0x04, 0, 0];
        v.extend_from_slice(&fake_jpeg(100, 50)[2..]);
        assert_eq!(jpeg_size(&v), Some((100, 50)));
    }

    #[test]
    fn rejects_things_that_are_not_jpeg() {
        assert_eq!(jpeg_size(&[]), None);
        assert_eq!(jpeg_size(b"\x89PNG\r\n\x1a\n...."), None);
        assert_eq!(jpeg_size(&[0xff, 0xd8, 0xff, 0xe0, 0x00]), None);
    }

    #[test]
    fn decodes_base64_first() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(fake_jpeg(640, 360));
        assert_eq!(jpeg_size_from_base64(&b64), Some((640, 360)));
        assert_eq!(jpeg_size_from_base64("!!!not base64!!!"), None);
    }
}
