//! 網址相關的純函式。

/// 只允許 http / https（和 about:blank）。沒寫 scheme 時補上：localhost 與 127.0.0.1 用 http，其餘用 https。
pub fn normalize_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("url is required".to_string());
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower == "about:blank" {
        return Ok(raw.to_string());
    }
    if lower.contains("://")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("file:")
        || lower.starts_with("about:")
    {
        return Err("only http:// and https:// URLs are allowed".to_string());
    }
    if is_local_host(&lower) {
        return Ok(format!("http://{raw}"));
    }
    Ok(format!("https://{raw}"))
}

/// 主機名稱（不含連接埠與路徑）剛好是 localhost 或 127.0.0.1。
/// 要完整比對：`localhost.evil.com` 這種長得像的網域不能被當成本機而退成不加密的 http。
fn is_local_host(lower: &str) -> bool {
    let authority = lower.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    host == "localhost" || host == "127.0.0.1"
}

/// 還沒開過任何頁面（網址是空的或 about:blank）。
pub fn is_blank(url: &str) -> bool {
    url.is_empty() || url == "about:blank"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_https_when_scheme_is_missing() {
        assert_eq!(normalize_url("example.com").unwrap(), "https://example.com");
        assert_eq!(
            normalize_url("example.com/a?b=1#c").unwrap(),
            "https://example.com/a?b=1#c"
        );
    }

    #[test]
    fn adds_http_for_localhost() {
        assert_eq!(
            normalize_url("localhost:3000").unwrap(),
            "http://localhost:3000"
        );
        assert_eq!(
            normalize_url("127.0.0.1:8080/x").unwrap(),
            "http://127.0.0.1:8080/x"
        );
        assert_eq!(normalize_url("LOCALHOST").unwrap(), "http://LOCALHOST");
    }

    #[test]
    fn keeps_http_and_https_as_typed() {
        assert_eq!(normalize_url("http://a.com").unwrap(), "http://a.com");
        assert_eq!(normalize_url("HTTPS://A.com/X").unwrap(), "HTTPS://A.com/X");
    }

    #[test]
    fn trims_surrounding_whitespace() {
        assert_eq!(
            normalize_url("  example.com \n").unwrap(),
            "https://example.com"
        );
    }

    #[test]
    fn allows_about_blank_only() {
        assert_eq!(normalize_url("about:blank").unwrap(), "about:blank");
        assert!(normalize_url("about:config").is_err());
    }

    #[test]
    fn rejects_empty_input() {
        assert_eq!(normalize_url("").unwrap_err(), "url is required");
        assert_eq!(normalize_url("   ").unwrap_err(), "url is required");
    }

    #[test]
    fn rejects_dangerous_or_unsupported_schemes() {
        for bad in [
            "file:///c:/x",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<h1>x</h1>",
            "ftp://example.com",
            "chrome://settings",
            "edge://flags",
            "ws://example.com",
        ] {
            assert_eq!(
                normalize_url(bad).unwrap_err(),
                "only http:// and https:// URLs are allowed",
                "{bad} should be rejected"
            );
        }
    }

    #[test]
    fn lookalike_hosts_are_not_treated_as_local() {
        assert_eq!(
            normalize_url("localhost.evil.com").unwrap(),
            "https://localhost.evil.com"
        );
        assert_eq!(
            normalize_url("localhost-x.com/a").unwrap(),
            "https://localhost-x.com/a"
        );
        assert_eq!(
            normalize_url("127.0.0.1.evil.com").unwrap(),
            "https://127.0.0.1.evil.com"
        );
        assert_eq!(
            normalize_url("localhost/a?b=c").unwrap(),
            "http://localhost/a?b=c"
        );
        assert_eq!(
            normalize_url("localhost?x=1").unwrap(),
            "http://localhost?x=1"
        );
    }

    #[test]
    fn odd_scheme_spellings_never_become_a_dangerous_address() {
        // 沒有被明確擋下的寫法，補上 https:// 之後主機名稱 / 連接埠會不合法，不會變成可執行的網址。
        for odd in [
            "java\tscript:alert(1)",
            "vbscript:x",
            "blob:https://a.com/x",
            "view-source:https://a.com",
        ] {
            match normalize_url(odd) {
                Err(_) => {}
                Ok(url) => assert!(url.starts_with("https://"), "{odd} -> {url}"),
            }
        }
    }

    #[test]
    fn user_typed_addresses_keep_their_path_query_and_fragment() {
        assert_eq!(
            normalize_url("example.com:8443/a/b?q=1&r=2#top").unwrap(),
            "https://example.com:8443/a/b?q=1&r=2#top"
        );
    }

    #[test]
    fn blank_detection() {
        assert!(is_blank(""));
        assert!(is_blank("about:blank"));
        assert!(!is_blank("https://example.com/"));
    }
}
