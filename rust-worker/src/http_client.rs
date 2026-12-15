// reqwest blocking wrapper with a manual cookie jar, redirect following and
// requests-compatible status messages.
use crate::error::{EResult, EngErr};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Method;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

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
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_string()))
            .unwrap_or_default();
        if host.is_empty() || self.web_host.is_empty() {
            return false;
        }
        host == self.web_host || host.ends_with(&format!(".{}", self.web_host))
    }

    fn absorb_cookies(&mut self, headers: &HeaderMap) {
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
        let mut current_url = url.to_string();
        let mut current_method = method;
        let mut send_body = json_body;
        for _hop in 0..11 {
            let mut rb = self.client.request(current_method.clone(), &current_url);
            let mut has_cookie = false;
            for (k, v) in headers {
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
            self.absorb_cookies(&resp_headers);
            if follow && (300..400).contains(&status) {
                if let Some(loc) = resp_headers.get("location").and_then(|v| v.to_str().ok()) {
                    if let Ok(base) = url::Url::parse(&current_url) {
                        if let Ok(next) = base.join(loc) {
                            current_url = next.to_string();
                            if status == 303
                                || ((status == 301 || status == 302)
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
            let body = resp
                .bytes()
                .map_err(|e| {
                    let msg = format!("{e} for {current_url}");
                    if e.is_timeout() {
                        EngErr::Transient(format!("Timeout: {msg}"))
                    } else {
                        EngErr::Transient(format!("ConnectionError: {msg}"))
                    }
                })?
                .to_vec();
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
