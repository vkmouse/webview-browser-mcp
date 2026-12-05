//! 文字小工具（純函式）。

/// 回給 Claude 的單一結果文字上限（以字元計）。
pub const MAX_RESULT_CHARS: usize = 100_000;

/// 壓成單行並截斷（以字元計，不會切壞中文）。
pub fn one_line(s: &str, max: usize) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > max {
        let mut cut: String = joined.chars().take(max).collect();
        cut.push('…');
        cut
    } else {
        joined
    }
}

/// 超過 `MAX_RESULT_CHARS` 就截斷，並在結尾註明。
pub fn limit_text(text: &str) -> String {
    if text.chars().count() <= MAX_RESULT_CHARS {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(MAX_RESULT_CHARS).collect();
    cut.push_str("\n… [truncated]");
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_collapses_whitespace() {
        assert_eq!(one_line("  a \n\t b   c ", 100), "a b c");
    }

    #[test]
    fn one_line_truncates_by_chars_not_bytes() {
        // 每個中文字 3 bytes；若用 bytes 切會 panic 或切壞字。
        assert_eq!(one_line("你好世界再見", 4), "你好世界…");
    }

    #[test]
    fn one_line_keeps_text_at_exact_limit() {
        assert_eq!(one_line("abcd", 4), "abcd");
    }

    #[test]
    fn limit_text_keeps_short_text() {
        assert_eq!(limit_text("hello"), "hello");
    }

    #[test]
    fn limit_text_truncates_long_text_with_marker() {
        let long = "字".repeat(MAX_RESULT_CHARS + 10);
        let out = limit_text(&long);
        assert!(out.ends_with("… [truncated]"));
        assert_eq!(
            out.chars().count(),
            MAX_RESULT_CHARS + "\n… [truncated]".chars().count()
        );
    }

    #[test]
    fn limit_text_does_not_truncate_at_exact_limit() {
        let exact = "a".repeat(MAX_RESULT_CHARS);
        assert_eq!(limit_text(&exact), exact);
    }
}
