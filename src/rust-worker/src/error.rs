use std::fmt;

#[derive(Debug, Clone)]
pub enum EngErr {
    Msg(String),
    Rate(u16, String),
    Http(u16, String),
    Transient(String),
    TooLarge(String),
}

pub type EResult<T> = Result<T, EngErr>;

impl fmt::Display for EngErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngErr::Msg(s) => write!(f, "{s}"),
            EngErr::Rate(_, s) => write!(f, "{s}"),
            EngErr::Http(_, s) => write!(f, "{s}"),
            EngErr::Transient(s) => write!(f, "{s}"),
            EngErr::TooLarge(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for EngErr {}

impl From<std::io::Error> for EngErr {
    fn from(e: std::io::Error) -> Self {
        EngErr::Msg(e.to_string())
    }
}
impl From<serde_json::Error> for EngErr {
    fn from(e: serde_json::Error) -> Self {
        EngErr::Msg(e.to_string())
    }
}
impl From<String> for EngErr {
    fn from(s: String) -> Self {
        EngErr::Msg(s)
    }
}
impl From<&str> for EngErr {
    fn from(s: &str) -> Self {
        EngErr::Msg(s.to_string())
    }
}

pub fn is_rate_limited(err: &EngErr) -> bool {
    match err {
        EngErr::Rate(_, _) => true,
        _ => {
            let text = err.to_string();
            [
                " 426 ",
                " 429 ",
                " 403 ",
                "Error: 426",
                "Error: 429",
                "Error: 403",
            ]
            .iter()
            .any(|p| text.contains(p))
                || text.contains("Upgrade Required")
                || text.contains("Too Many Requests")
        }
    }
}

pub fn is_checksum_fault(err: &EngErr) -> bool {
    err.to_string()
        .to_ascii_lowercase()
        .contains("md5 mismatch")
}

pub fn is_transient(err: &EngErr) -> bool {
    match err {
        EngErr::Transient(_) => true,
        EngErr::Http(status, _) if matches!(*status, 408 | 425 | 500..=599) => true,
        _ => {
            let text = err.to_string();
            is_checksum_fault(err)
                || [
                    "decoded without an XHTML body",
                    "empty body despite catalog wordCount=",
                    "SSLError",
                    "EOF occurred",
                    "timed out",
                    "Timeout",
                    "Connection aborted",
                ]
                .iter()
                .any(|m| text.contains(m))
        }
    }
}

pub fn error_kind_name(err: &EngErr) -> &'static str {
    match err {
        EngErr::Rate(_, _) => "HTTPError",
        EngErr::Http(_, _) => "HTTPError",
        EngErr::Transient(_) => "ConnectionError",
        EngErr::TooLarge(_) => "RuntimeError",
        EngErr::Msg(_) => "RuntimeError",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_classification() {
        for status in [403u16, 426, 429] {
            let e = EngErr::Rate(status, format!("{status} Client Error: x"));
            assert!(is_rate_limited(&e), "{status}");
        }
        for status in [400u16, 404, 500, 502, 503] {
            let e = EngErr::Http(status, format!("{status} Client Error: x"));
            assert!(!is_rate_limited(&e), "{status}");
        }
        for message in [
            "Shard MD5 mismatch after 4 full fetch attempts",
            "Chapter 2136 has 1 unique underline ranges but only 0 embedded marker(s)",
            "decoded to an empty body despite catalog wordCount=3302",
            "decoded without an XHTML body",
            "this chapter is marked paid",
            "Encoded chapter exceeds safety limit",
            "WeRead session expired (errCode -2010)",
        ] {
            assert!(!is_rate_limited(&EngErr::Msg(message.into())), "{message}");
        }
        assert!(!is_rate_limited(&EngErr::Transient(
            "Timeout: timed out".into()
        )));
        assert!(!is_rate_limited(&EngErr::Transient(
            "ConnectionError: reset".into()
        )));
    }

    #[test]
    fn transient_matrix_covers_gateway_timeouts_and_excludes_client_errors() {
        for status in [408u16, 425, 500, 502, 503, 504] {
            let e = EngErr::Http(status, format!("{status} Client Error: x"));
            assert!(is_transient(&e), "{status}");
            assert!(!is_rate_limited(&e), "{status}");
        }
        for status in [400u16, 401, 404, 410] {
            let e = EngErr::Http(status, format!("{status} Client Error: x"));
            assert!(!is_transient(&e), "{status}");
            assert!(!is_rate_limited(&e), "{status}");
        }
        assert!(!is_transient(&EngErr::TooLarge("too big".into())));
    }

    #[test]
    fn checksum_fault_is_transient_but_not_rate_limited() {
        let err =
            EngErr::Msg("Chapter UID 2 shard MD5 mismatch after 4 full fetch attempts".into());
        assert!(is_checksum_fault(&err));
        assert!(is_transient(&err));
        assert!(!is_rate_limited(&err));
    }
}
