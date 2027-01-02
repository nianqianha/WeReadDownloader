// reqwest blocking wrapper with a manual cookie jar, redirect following and
// requests-compatible status messages.
use crate::error::{EResult, EngErr};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Method;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;

pub const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

pub struct HttpClient {
    client: Client,
    pub cookies: BTreeMap<String, String>,
    pub web_base: String,
    pub web_host: String,
}

fn map_send_err(url: &str, e: reqwest::Error) -> EngErr {
    let msg = format!("{e} for {url}");
    if e.is_timeout() {
        EngErr::Transient(format!("Timeout: {msg}"))
    } else if e.is_connect() {
        EngErr::Transient(format!("ConnectionError: {msg}"))
    } else if e.is_request() || e.is_body() || e.is_decode() {
        EngErr::Transient(format!("RequestException: {msg}"))
    } else {
        EngErr::Msg(msg)
    }
}

pub fn status_error(status: u16, url: &str, _body_hint: &str) -> EngErr {
    let reason = match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        410 => "Gone",
        425 => "Too Early",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    };
    let msg = format!("{status} Client Error: {reason} for url: {url}");
    if matches!(status, 403 | 426 | 429) {
        EngErr::Rate(status, msg)
    } else {
        EngErr::Http(status, msg)
    }
}

impl HttpClient {
    pub fn new(web_base: &str, cookies: BTreeMap<String, String>) -> EResult<Self> {
        let mut default_headers = HeaderMap::new();
        default_headers.insert(
            reqwest::header::USER_AGENT,
            HeaderValue::from_static(crate::engine::USER_AGENT),
        );
        default_headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static("application/json, text/plain, */*"),
        );
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .gzip(true)
            .default_headers(default_headers)
            .build()
            .map_err(|e| EngErr::Msg(format!("build http client: {e}")))?;
        let host = url::Url::parse(web_base)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_string()))
            .unwrap_or_default();
        Ok(HttpClient {
            client,
            cookies,
            web_base: web_base.trim_end_matches('/').to_string(),
            web_host: host,
        })
    }

    fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn should_send_cookies(&self, url: &str) -> bool {
        let Ok(url) = url::Url::parse(url) else {
            return false;
        };
        let Ok(base) = url::Url::parse(&self.web_base) else {
            return false;
        };
        same_origin_or_subdomain(&url, &base)
    }

    fn is_base_host(&self, url: &str) -> bool {
        let Ok(url) = url::Url::parse(url) else {
            return false;
        };
        let Some(host) = url.host_str() else {
            return false;
        };
        host.trim_end_matches('.')
            .eq_ignore_ascii_case(&self.web_host)
    }

    fn absorb_cookies(&mut self, headers: &HeaderMap, response_url: &str) {
        // Set-Cookie only from the API host itself; assets/other subdomains must
        // not overwrite session cookies such as wr_skey.
        if !self.is_base_host(response_url) {
            return;
        }
        for value in headers.get_all("set-cookie").iter() {
            if let Ok(raw) = value.to_str() {
                let pair = raw.split(';').next().unwrap_or("").trim();
                if let Some((name, val)) = pair.split_once('=') {
                    let name = name.trim();
                    if !name.is_empty() {
                        self.cookies
                            .insert(name.to_string(), val.trim().to_string());
                    }
                }
            }
        }
    }

    pub fn request(
        &mut self,
        method: Method,
        url: &str,
        headers: &[(String, String)],
        json_body: Option<&Value>,
        timeout: Duration,
        follow: bool,
    ) -> EResult<HttpResponse> {
        self.request_inner(
            method,
            url,
            headers,
            json_body,
            timeout,
            follow,
            None,
            MAX_RESPONSE_BYTES,
        )
    }

    pub fn request_guarded(
        &mut self,
        method: Method,
        url: &str,
        headers: &[(String, String)],
        json_body: Option<&Value>,
        timeout: Duration,
        follow: bool,
        guard: Option<&dyn Fn(&str) -> bool>,
    ) -> EResult<HttpResponse> {
        self.request_inner(
            method,
            url,
            headers,
            json_body,
            timeout,
            follow,
            guard,
            MAX_RESPONSE_BYTES,
        )
    }

    fn request_inner(
        &mut self,
        method: Method,
        url: &str,
        headers: &[(String, String)],
        json_body: Option<&Value>,
        timeout: Duration,
        follow: bool,
        guard: Option<&dyn Fn(&str) -> bool>,
        max_response_bytes: usize,
    ) -> EResult<HttpResponse> {
        let mut current_url = url.to_string();
        let mut current_method = method;
        let mut send_body = json_body;
        let initial_origin = origin_of(url);
        for _hop in 0..11 {
            if let Some(guard) = guard {
                if !guard(&current_url) {
                    return Err(EngErr::Msg(format!("blocked unsafe URL: {current_url}")));
                }
            }
            let mut rb = self.client.request(current_method.clone(), &current_url);
            let current_origin = origin_of(&current_url);
            let cross_host = initial_origin.is_some()
                && current_origin.is_some()
                && current_origin != initial_origin;
            let mut has_cookie = false;
            for (k, v) in headers {
                if cross_host
                    && matches!(
                        k.to_ascii_lowercase().as_str(),
                        "authorization" | "cookie" | "proxy-authorization" | "x-api-key"
                    )
                {
                    continue;
                }
                if k.eq_ignore_ascii_case("cookie") {
                    has_cookie = true;
                }
                rb = rb.header(
                    HeaderName::from_bytes(k.as_bytes()).map_err(|e| EngErr::Msg(e.to_string()))?,
                    HeaderValue::from_str(v).map_err(|e| EngErr::Msg(e.to_string()))?,
                );
            }
            if !has_cookie && self.should_send_cookies(&current_url) {
                let ck = self.cookie_header();
                if !ck.is_empty() {
                    rb = rb.header("Cookie", ck);
                }
            }
            if let Some(body) = send_body {
                let bytes = serde_json::to_vec(body).map_err(|e| EngErr::Msg(e.to_string()))?;
                if !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                {
                    rb = rb.header("Content-Type", "application/json");
                }
                rb = rb.body(bytes);
            }
            rb = rb.timeout(timeout);
            let resp = rb.send().map_err(|e| map_send_err(&current_url, e))?;
            let status = resp.status().as_u16();
            let resp_headers = resp.headers().clone();
            self.absorb_cookies(&resp_headers, &current_url);
            if follow && (300..400).contains(&status) {
                if let Some(loc) = resp_headers.get("location").and_then(|v| v.to_str().ok()) {
                    if let Ok(base) = url::Url::parse(&current_url) {
                        if let Ok(next) = base.join(loc) {
                            let next_origin = origin_of(next.as_str());
                            let next_cross = initial_origin.is_some()
                                && next_origin.is_some()
                                && next_origin != initial_origin;
                            current_url = next.to_string();
                            if status == 303
                                || ((status == 301 || status == 302)
                                    && current_method != Method::GET
                                    && current_method != Method::HEAD)
                                || (next_cross
                                    && current_method != Method::GET
                                    && current_method != Method::HEAD)
                            {
                                current_method = Method::GET;
                                send_body = None;
                            }
                            continue;
                        }
                    }
                }
            }
            if resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .map(|n| n as usize > max_response_bytes)
                .unwrap_or(false)
            {
                return Err(EngErr::TooLarge(format!(
                    "response body exceeds {} bytes for {current_url}",
                    max_response_bytes
                )));
            }
            let mut resp = resp;
            let mut body = Vec::new();
            let mut chunk = [0u8; 65536];
            loop {
                let read = resp.read(&mut chunk).map_err(|e| {
                    let msg = format!("{e} for {current_url}");
                    if e.kind() == std::io::ErrorKind::TimedOut {
                        EngErr::Transient(format!("Timeout: {msg}"))
                    } else {
                        EngErr::Transient(format!("ConnectionError: {msg}"))
                    }
                })?;
                if read == 0 {
                    break;
                }
                if body.len() + read > max_response_bytes {
                    return Err(EngErr::TooLarge(format!(
                        "response body exceeds {} bytes for {current_url}",
                        max_response_bytes
                    )));
                }
                body.extend_from_slice(&chunk[..read]);
            }
            return Ok(HttpResponse {
                status,
                headers: resp_headers,
                body,
            });
        }
        Err(EngErr::Msg(format!("too many redirects for {url}")))
    }

    pub fn get(
        &mut self,
        url: &str,
        headers: &[(String, String)],
        timeout_secs: u64,
        follow: bool,
    ) -> EResult<HttpResponse> {
        self.request(
            Method::GET,
            url,
            headers,
            None,
            Duration::from_secs(timeout_secs.max(1)),
            follow,
        )
    }

    pub fn get_guarded(
        &mut self,
        url: &str,
        headers: &[(String, String)],
        timeout_secs: u64,
        follow: bool,
        guard: &dyn Fn(&str) -> bool,
    ) -> EResult<HttpResponse> {
        self.get_guarded_limited(
            url,
            headers,
            timeout_secs,
            follow,
            guard,
            MAX_RESPONSE_BYTES,
        )
    }

    pub fn get_guarded_limited(
        &mut self,
        url: &str,
        headers: &[(String, String)],
        timeout_secs: u64,
        follow: bool,
        guard: &dyn Fn(&str) -> bool,
        max_bytes: usize,
    ) -> EResult<HttpResponse> {
        self.request_inner(
            Method::GET,
            url,
            headers,
            None,
            Duration::from_secs(timeout_secs.max(1)),
            follow,
            Some(guard),
            max_bytes,
        )
    }

    pub fn post_json(
        &mut self,
        url: &str,
        body: &Value,
        headers: &[(String, String)],
        timeout_secs: u64,
        follow: bool,
    ) -> EResult<HttpResponse> {
        self.request(
            Method::POST,
            url,
            headers,
            Some(body),
            Duration::from_secs(timeout_secs.max(1)),
            follow,
        )
    }

    pub fn post_json_default(
        &mut self,
        url: &str,
        body: &Value,
        headers: &[(String, String)],
        timeout_secs: u64,
    ) -> EResult<HttpResponse> {
        self.post_json(url, body, headers, timeout_secs, false)
    }
}

pub fn same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str()
            .map(|s| s.trim_end_matches('.').to_ascii_lowercase())
            == b.host_str()
                .map(|s| s.trim_end_matches('.').to_ascii_lowercase())
        && a.port_or_known_default() == b.port_or_known_default()
}

pub fn same_origin_or_subdomain(a: &url::Url, b: &url::Url) -> bool {
    if !a.scheme().eq_ignore_ascii_case(b.scheme())
        || a.port_or_known_default() != b.port_or_known_default()
    {
        return false;
    }
    let Some(base_host) = b.host_str() else {
        return false;
    };
    let Some(host) = a.host_str() else {
        return false;
    };
    let base_host = base_host.trim_end_matches('.').to_ascii_lowercase();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if base_host.is_empty() {
        return false;
    }
    host == base_host || host.ends_with(&format!(".{base_host}"))
}

fn origin_of(raw: &str) -> Option<(String, String, Option<u16>)> {
    let u = url::Url::parse(raw).ok()?;
    Some((
        u.scheme().to_ascii_lowercase(),
        u.host_str()?.trim_end_matches('.').to_ascii_lowercase(),
        u.port_or_known_default(),
    ))
}

pub fn is_allowed_asset_url(raw: &str, web_base: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    let Ok(base) = url::Url::parse(web_base) else {
        return false;
    };
    let base_host = base
        .host_str()
        .map(|s| s.trim_end_matches('.').to_ascii_lowercase())
        .unwrap_or_default();
    if base_host.is_empty() {
        return false;
    }
    let port = url.port_or_known_default();
    if host == base_host {
        return url.scheme() == base.scheme() && port == base.port_or_known_default();
    }
    if host.parse::<std::net::IpAddr>().is_ok() || url.scheme() != "https" || port != Some(443) {
        return false;
    }
    const ALLOWED: &[&str] = &[
        "weread.qq.com",
        "qq.com",
        "qpic.cn",
        "myqcloud.com",
        "qcloud.com",
        "gtimg.cn",
        "gfp.tencent-cloud.com",
    ];
    ALLOWED
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

pub fn json_value(resp: &HttpResponse, url: &str) -> EResult<Value> {
    if !(200..300).contains(&resp.status) {
        return Err(status_error(resp.status, url, ""));
    }
    serde_json::from_slice(&resp.body)
        .map_err(|e| EngErr::Msg(format!("invalid JSON from {url}: {e}")))
}

pub fn json_at(path: &Value, keys: &[&str]) -> Value {
    for key in keys {
        if let Some(v) = path.get(*key) {
            if !v.is_null() {
                return v.clone();
            }
        }
    }
    Value::Null
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_sent_to_weread_subdomains_only() {
        let client = HttpClient::new("https://weread.qq.com", BTreeMap::new()).unwrap();
        assert!(client.should_send_cookies("https://weread.qq.com/web/a"));
        assert!(client.should_send_cookies("https://res.weread.qq.com/wrco/tar_CB_1_0"));
        assert!(!client.should_send_cookies("http://res.weread.qq.com/wrco/tar_CB_1_0"));
        assert!(!client.should_send_cookies("https://evil.example/wrco/tar_CB_1_0"));
        assert!(!client.should_send_cookies("https://weread.qq.com.evil.example/wrco/tar_CB_1_0"));
    }

    #[test]
    fn oversized_response_is_reported_as_too_large() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        for with_length in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let response = if with_length {
                    "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789"
                } else {
                    "HTTP/1.0 200 OK\r\nConnection: close\r\n\r\n0123456789"
                };
                let _ = stream.write_all(response.as_bytes());
            });
            let base = format!("http://{}", addr);
            let mut client = HttpClient::new(&base, BTreeMap::new()).unwrap();
            let err = client
                .get_guarded_limited(&format!("{base}/image"), &[], 5, false, &|_| true, 4)
                .unwrap_err();
            assert!(matches!(err, EngErr::TooLarge(_)), "{err}");
            server.join().unwrap();
        }
    }

    #[test]
    fn subdomain_set_cookie_cannot_overwrite_session_cookies() {
        let mut client = HttpClient::new("https://weread.qq.com", BTreeMap::new()).unwrap();
        client.cookies.insert("wr_skey".into(), "original".into());
        let mut headers = HeaderMap::new();
        headers.insert(
            "set-cookie",
            HeaderValue::from_static("wr_skey=injected; Path=/"),
        );
        client.absorb_cookies(&headers, "https://res.weread.qq.com/a.png");
        assert_eq!(client.cookies["wr_skey"], "original");
        client.absorb_cookies(&headers, "https://weread.qq.com/web/a");
        assert_eq!(client.cookies["wr_skey"], "injected");
    }

    #[test]
    fn asset_allowlist_covers_tencent_cloud_cdn_only() {
        let base = "https://weread.qq.com";
        assert!(is_allowed_asset_url(
            "https://wrco-40036.sh.gfp.tencent-cloud.com/a.png",
            base
        ));
        assert!(!is_allowed_asset_url(
            "https://gfp.tencent-cloud.com.evil.example/a.png",
            base
        ));
        assert!(!is_allowed_asset_url(
            "https://evil.tencent-cloud.com/a.png",
            base
        ));
    }
}
