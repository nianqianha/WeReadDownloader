// QR login protocol mirroring weread_login.py / weread_worker.run_login().
use crate::creds;
use crate::http_client::HttpClient;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const LOGIN_SESSION_TIMEOUT: f64 = 300.0;
const NO_SKILL_MESSAGE: &str = "这个微信读书账号还没有开启「微信读书技能」，因此拿不到官方 API Key。\n\n请在手机微信读书里打开：我 → 设置 → 微信读书技能 → 获取 API Key，然后再重新扫码。";
const CANCEL_WORDS: [&str; 3] = ["cancel", "quit", "exit"];

fn sanitize_protocol_line(line: &str) -> String {
    line.chars()
        .map(|c| if c.is_control() && c != '\t' { ' ' } else { c })
        .collect()
}

fn emit(line: &str) {
    println!("{}", sanitize_protocol_line(line));
    let _ = std::io::stdout().flush();
}

fn quote_url(value: &str) -> String {
    let mut out = String::new();
    for b in value.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn web_base() -> String {
    std::env::var("WEREAD_WEB_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://weread.qq.com".to_string())
        .trim_end_matches('/')
        .to_string()
}

fn cookie_header(cookies: &BTreeMap<String, String>) -> String {
    cookies
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn write_qr_png(text: &str) -> Result<PathBuf, String> {
    let code = qrcode::QrCode::new(text.as_bytes()).map_err(|e| e.to_string())?;
    let colors = code.to_colors();
    let width = code.width();
    let border = 3usize;
    let box_size = 6usize;
    let modules = width + 2 * border;
    let size = modules * box_size;
    let mut rgb = vec![255u8; size * size * 3];
    for y in 0..width {
        for x in 0..width {
            if colors[y * width + x] == qrcode::Color::Dark {
                for dy in 0..box_size {
                    for dx in 0..box_size {
                        let px = (x + border) * box_size + dx;
                        let py = (y + border) * box_size + dy;
                        let idx = (py * size + px) * 3;
                        rgb[idx] = 0;
                        rgb[idx + 1] = 0;
                        rgb[idx + 2] = 0;
                    }
                }
            }
        }
    }
    let dir = std::env::temp_dir();
    let mut path = None;
    for attempt in 0..100 {
        let n = crate::util::now_unix();
        let candidate = dir.join(format!(
            "weread-login-{}-{}-{}.png",
            std::process::id(),
            n,
            attempt
        ));
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(f) => {
                let w = BufWriter::new(f);
                let mut encoder = png::Encoder::new(w, size as u32, size as u32);
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
                writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
                path = Some(candidate);
                break;
            }
            Err(_) => continue,
        }
    }
    path.ok_or_else(|| "cannot create qr png".to_string())
}

fn json_from_http(status: u16, body: &[u8], stage: &str) -> Result<Value, String> {
    if !(200..300).contains(&status) {
        return Err(format!("{stage} 失败：HTTP {status}"));
    }
    let data: Value =
        serde_json::from_slice(body).map_err(|_| "微信读书返回了无法解析的内容".to_string())?;
    if !data.is_object() {
        return Err("微信读书返回了无法解析的内容".to_string());
    }
    Ok(data)
}

fn interpret_poll(result: &Value) -> (&'static str, String) {
    let obj = match result.as_object() {
        Some(o) => o,
        None => return ("failed", "微信读书返回了无法解析的内容".into()),
    };
    if matches!(obj.get("succeed"), Some(Value::Bool(true))) {
        return ("ok", String::new());
    }
    let code = match obj.get("logicCode") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    match code.as_str() {
        "NEED_OTP" => ("otp", "请输入手机上显示的 4 位验证码。".into()),
        "OTP_NOT_MATCH" => ("otp", "验证码不正确，请重新输入。".into()),
        "OTP_EXPIRED" => (
            "otp_expired",
            "验证码已过期，请点击“重新获取二维码”。".into(),
        ),
        "LOGIN_TIMEOUT" => ("expired", "二维码已过期，请点击“重新获取二维码”。".into()),
        "" => ("failed", "微信读书没有返回可识别的登录状态。".into()),
        other => ("failed", format!("扫码登录失败：{other}")),
    }
}

fn authenticated_get(
    http: &mut HttpClient,
    url: &str,
    cookies: &BTreeMap<String, String>,
    vid: &str,
    access_token: &str,
    stage: &str,
    base: &str,
) -> Result<Value, String> {
    let mut last: Option<String> = None;
    for attempt in 0..3 {
        let headers = vec![
            (
                "Accept".to_string(),
                "application/json, text/plain, */*".to_string(),
            ),
            ("Referer".to_string(), format!("{base}/r/weread-skills")),
            ("X-Vid".to_string(), vid.to_string()),
            ("X-Skey".to_string(), access_token.to_string()),
            ("Cookie".to_string(), cookie_header(cookies)),
        ];
        let resp = http
            .get(url, &headers, 20, true)
            .map_err(|e| e.to_string())?;
        if resp.status == 401 {
            last = Some(format!("{stage} 暂时未授权，正在重试"));
            if attempt < 2 {
                std::thread::sleep(Duration::from_millis(500));
            }
            continue;
        }
        return json_from_http(resp.status, &resp.body, stage);
    }
    Err(last.unwrap_or_else(|| format!("{stage} 失败")))
}

fn complete_login(
    http: &mut HttpClient,
    base: &str,
    result: &Value,
) -> Result<(BTreeMap<String, String>, String, Value), String> {
    let obj = match result.as_object() {
        Some(o) => o,
        None => return Err("扫码登录没有成功".into()),
    };
    if !matches!(obj.get("succeed"), Some(Value::Bool(true))) {
        return Err("扫码登录没有成功".into());
    }
    let str_field = |key: &str| -> String {
        match obj.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(v) => v.to_string(),
        }
    };
    let vid = str_field("webLoginVid");
    let access_token = str_field("accessToken");
    let refresh_token = str_field("refreshToken");
    if vid.is_empty() || access_token.is_empty() {
        return Err("扫码结果里缺少账号凭证".into());
    }
    let mut cookies = http.cookies.clone();
    cookies.insert("wr_vid".into(), vid.clone());
    cookies.insert("wr_skey".into(), access_token.clone());
    cookies.insert("wr_ql".into(), "0".into());
    if !refresh_token.is_empty() {
        cookies.insert("wr_rt".into(), quote_url(&refresh_token));
    }
    let user_url = format!("{base}/api/userInfo?userVid={}", quote_url(&vid));
    let user_info = authenticated_get(
        http,
        &user_url,
        &cookies,
        &vid,
        &access_token,
        "读取账号信息",
        base,
    )?;
    let mut api_key = String::new();
    for attempt in 0..3 {
        let api_result = authenticated_get(
            http,
            &format!("{base}/api/skills/apikeyGet?only_show=1"),
            &cookies,
            &vid,
            &access_token,
            "获取 API Key",
            base,
        )?;
        if let Some(k) = api_result.get("apikey").and_then(|v| v.as_str()) {
            if !k.is_empty() {
                api_key = k.to_string();
                break;
            }
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    if api_key.is_empty() {
        return Err(NO_SKILL_MESSAGE.to_string());
    }
    let account_name = user_info
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let account = json!({
        "name": account_name,
        "user_vid": vid,
        "login_method": "qr",
        "login_time": crate::util::now_unix(),
    });
    Ok((cookies, api_key, account))
}

struct QrCleanup(PathBuf);
impl Drop for QrCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn run_login() -> i32 {
    let base = web_base();
    let mut http = match HttpClient::new(&base, BTreeMap::new()) {
        Ok(h) => h,
        Err(e) => {
            emit(&format!("LOGIN_FAIL {e}"));
            return 1;
        }
    };
    let skills_page = format!("{base}/r/weread-skills");
    let page_headers = vec![
        (
            "Accept".to_string(),
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
        ),
        ("Referer".to_string(), format!("{base}/")),
    ];
    let page = match http.get(&skills_page, &page_headers, 20, true) {
        Ok(r) => r,
        Err(e) => {
            emit(&format!("LOGIN_FAIL 获取二维码失败：{}", e));
            return 1;
        }
    };
    if !(200..300).contains(&page.status) {
        emit(&format!(
            "LOGIN_FAIL 无法打开微信读书登录页（HTTP {}）",
            page.status
        ));
        return 1;
    }
    let uid_headers = vec![
        (
            "Accept".to_string(),
            "application/json, text/plain, */*".to_string(),
        ),
        ("Referer".to_string(), skills_page.clone()),
    ];
    let uid_resp = match http.get(
        &format!("{base}/api/auth/getLoginUid"),
        &uid_headers,
        20,
        true,
    ) {
        Ok(r) => r,
        Err(e) => {
            emit(&format!("LOGIN_FAIL 获取二维码失败：{}", e));
            return 1;
        }
    };
    let uid_data = match json_from_http(uid_resp.status, &uid_resp.body, "获取登录标识") {
        Ok(v) => v,
        Err(e) => {
            emit(&format!("LOGIN_FAIL {e}"));
            return 1;
        }
    };
    let uid = match uid_data.get("uid").and_then(|v| v.as_str()) {
        Some(u) if !u.is_empty() => u.to_string(),
        _ => {
            emit("LOGIN_FAIL 微信读书没有返回有效的登录标识");
            return 1;
        }
    };
    let confirm = format!("{base}/web/confirm?uid={}", quote_url(&uid));
    let qr_path = match write_qr_png(&confirm) {
        Ok(p) => p,
        Err(e) => {
            emit(&format!("LOGIN_FAIL 二维码生成失败：{e}"));
            return 1;
        }
    };
    let _qr_cleanup = QrCleanup(qr_path.clone());
    emit(&format!("LOGIN_QR {}", qr_path.display()));
    let deadline = Instant::now() + Duration::from_secs_f64(LOGIN_SESSION_TIMEOUT);
    let mut otp = String::new();
    while Instant::now() < deadline {
        let mut url = format!("{base}/api/auth/getLoginInfo?uid={}&otp", quote_url(&uid));
        if !otp.is_empty() {
            url.push('=');
            url.push_str(&quote_url(&otp));
        }
        let headers = vec![
            (
                "Accept".to_string(),
                "application/json, text/plain, */*".to_string(),
            ),
            ("Referer".to_string(), skills_page.clone()),
        ];
        let resp = match http.get(&url, &headers, 9, true) {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string().to_lowercase();
                if msg.contains("timeout")
                    || msg.contains("timed out")
                    || msg.contains("request failed")
                    || msg.contains("connection")
                {
                    continue;
                }
                emit("LOGIN_FAIL 无法连接微信读书，请检查网络后重试");
                return 1;
            }
        };
        let data = match json_from_http(resp.status, &resp.body, "查询扫码状态") {
            Ok(v) => v,
            Err(e) => {
                emit(&format!("LOGIN_FAIL {e}"));
                return 1;
            }
        };
        let (state, detail) = interpret_poll(&data);
        match state {
            "ok" => match complete_login(&mut http, &base, &data) {
                Ok((cookies, api_key, account)) => {
                    let name = account
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if let Err(e) =
                        creds::save_credentials(&cookies, &api_key, "", "", Some(account))
                    {
                        emit(&format!("LOGIN_FAIL {e}"));
                        return 1;
                    }
                    emit(&format!("LOGIN_OK {name}"));
                    return 0;
                }
                Err(e) => {
                    emit(&format!("LOGIN_FAIL {e}"));
                    return 1;
                }
            },
            "otp" | "otp_expired" => {
                otp.clear();
                emit(&format!("LOGIN_OTP {detail}"));
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                let answer = line.trim().to_string();
                if CANCEL_WORDS.contains(&answer.to_lowercase().as_str()) {
                    emit("LOGIN_FAIL 已取消登录。");
                    return 1;
                }
                otp = answer;
            }
            _ => {
                emit(&format!(
                    "LOGIN_FAIL {}",
                    if detail.is_empty() {
                        "扫码登录没有成功。"
                    } else {
                        &detail
                    }
                ));
                return 1;
            }
        }
    }
    emit("LOGIN_FAIL 二维码已过期，请点击“重新获取二维码”。");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_lines_are_sanitized_to_one_line() {
        assert_eq!(
            sanitize_protocol_line("LOGIN_OK bad\nLOGIN_FAIL injected\rX"),
            "LOGIN_OK bad LOGIN_FAIL injected X"
        );
    }

    #[test]
    fn interpret_poll_maps_all_states() {
        assert_eq!(interpret_poll(&json!({"succeed": true})).0, "ok");
        assert_eq!(interpret_poll(&json!({"logicCode": "NEED_OTP"})).0, "otp");
        assert_eq!(
            interpret_poll(&json!({"logicCode": "OTP_NOT_MATCH"})).0,
            "otp"
        );
        assert_eq!(
            interpret_poll(&json!({"logicCode": "OTP_EXPIRED"})).0,
            "otp_expired"
        );
        assert_eq!(
            interpret_poll(&json!({"logicCode": "LOGIN_TIMEOUT"})).0,
            "expired"
        );
        assert_eq!(
            interpret_poll(&json!({"logicCode": "SOMETHING"})).0,
            "failed"
        );
        assert_eq!(interpret_poll(&json!([])).0, "failed");
    }
}
