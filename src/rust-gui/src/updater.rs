// App self-update (ported from weread/updater.py).
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, USER_AGENT};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const REPO_OWNER: &str = "nianqianha";
pub const REPO_NAME: &str = "WeReadDownloader";
pub const REPO_WEB: &str = "https://github.com/nianqianha/WeReadDownloader";
pub const RELEASES_API: &str =
    "https://api.github.com/repos/nianqianha/WeReadDownloader/releases/latest";
pub const RELEASES_PAGE: &str = "https://github.com/nianqianha/WeReadDownloader/releases/latest";
pub const RELEASES_ATOM: &str = "https://github.com/nianqianha/WeReadDownloader/releases.atom";
pub const SETUP_ASSET_NAME: &str = "WeReadDownloader-Setup.exe";
const HEADERS_UA: &str = "WeReadDownloader-SelfUpdate";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub raw_tag: String,
    pub setup_url: String,
    pub notes: String,
    pub prerelease: bool,
    pub draft: bool,
    pub source: String,
}

fn normalize(tag: &str) -> Option<(u64, u64, u64)> {
    let re = Regex::new(r"v?(\d+)\.(\d+)\.(\d+)").unwrap();
    let cap = re.captures(tag)?;
    Some((
        cap[1].parse().ok()?,
        cap[2].parse().ok()?,
        cap[3].parse().ok()?,
    ))
}

pub fn is_newer(current: &str, latest: &str) -> bool {
    match (normalize(current), normalize(latest)) {
        (Some(a), Some(b)) => b > a,
        _ => false,
    }
}

pub fn setup_url_for(tag: &str) -> String {
    match normalize(tag) {
        Some((a, b, c)) => format!("{REPO_WEB}/releases/download/v{a}.{b}.{c}/{SETUP_ASSET_NAME}"),
        None => String::new(),
    }
}

pub fn tag_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim_end_matches('/');
    let tail = match trimmed.rsplit_once("/tag/") {
        Some((_, t)) => t,
        None => trimmed,
    };
    let re = Regex::new(r"^v?\d+\.\d+\.\d+$").unwrap();
    if re.is_match(tail) {
        Some(tail.to_string())
    } else {
        None
    }
}

pub fn parse_release(payload: &serde_json::Value) -> Option<Release> {
    let obj = payload.as_object()?;
    let tag = obj
        .get("tag_name")
        .and_then(|v| v.as_str())
        .or_else(|| obj.get("name").and_then(|v| v.as_str()))
        .unwrap_or("");
    let version = normalize(tag)?;
    let mut setup_url = String::new();
    if let Some(assets) = obj.get("assets").and_then(|v| v.as_array()) {
        for asset in assets {
            let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.eq_ignore_ascii_case(SETUP_ASSET_NAME) {
                setup_url = asset
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                break;
            }
        }
    }
    if setup_url.is_empty() {
        return None;
    }
    Some(Release {
        version: format!("{}.{}.{}", version.0, version.1, version.2),
        raw_tag: tag.to_string(),
        setup_url,
        notes: obj
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        prerelease: obj
            .get("prerelease")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        draft: obj.get("draft").and_then(|v| v.as_bool()).unwrap_or(false),
        source: String::new(),
    })
}

fn client(timeout: f64) -> Option<Client> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(HEADERS_UA));
    Client::builder()
        .timeout(Duration::from_secs_f64(timeout))
        .connect_timeout(Duration::from_secs_f64(timeout))
        .default_headers(headers)
        .build()
        .ok()
}

fn asset_missing(client: &Client, url: &str) -> bool {
    match client.head(url).send() {
        Ok(resp) => resp.status().as_u16() == 404,
        Err(_) => false,
    }
}

fn fetch_via_api(timeout: f64) -> Option<Release> {
    let c = client(timeout)?;
    let resp = c
        .get(RELEASES_API)
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let payload: serde_json::Value = resp.json().ok()?;
    let mut release = parse_release(&payload)?;
    if release.prerelease || release.draft {
        return None;
    }
    release.source = "api".into();
    Some(release)
}

fn fetch_via_page(timeout: f64) -> Option<Release> {
    let c = client(timeout)?;
    let resp = c.get(RELEASES_PAGE).send().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let tag = tag_from_url(resp.url().as_str())?;
    let setup_url = setup_url_for(&tag);
    if setup_url.is_empty() || asset_missing(&c, &setup_url) {
        return None;
    }
    let v = normalize(&tag)?;
    Some(Release {
        version: format!("{}.{}.{}", v.0, v.1, v.2),
        raw_tag: tag,
        setup_url,
        notes: String::new(),
        prerelease: false,
        draft: false,
        source: "web".into(),
    })
}

fn fetch_via_atom(timeout: f64) -> Option<Release> {
    let c = client(timeout)?;
    let resp = c.get(RELEASES_ATOM).send().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let text = resp.text().ok()?;
    let re = Regex::new(r#"releases/tag/([^<"'\s]+)"#).unwrap();
    for cap in re.captures_iter(&text) {
        let raw = &cap[1];
        let Some(tag) = tag_from_url(&format!("releases/tag/{raw}")) else {
            continue;
        };
        let setup_url = setup_url_for(&tag);
        if setup_url.is_empty() || asset_missing(&c, &setup_url) {
            continue;
        }
        let v = normalize(&tag)?;
        return Some(Release {
            version: format!("{}.{}.{}", v.0, v.1, v.2),
            raw_tag: tag,
            setup_url,
            notes: String::new(),
            prerelease: false,
            draft: false,
            source: "atom".into(),
        });
    }
    None
}

pub fn fetch_latest(timeout: f64) -> Option<Release> {
    let per_source = timeout.clamp(2.0, 6.0);
    for fetch in [
        fetch_via_api as fn(f64) -> Option<Release>,
        fetch_via_page,
        fetch_via_atom,
    ] {
        if let Some(r) = fetch(per_source) {
            return Some(r);
        }
    }
    None
}

pub fn download_setup<F: FnMut(u64, u64)>(
    url: &str,
    dest: Option<&Path>,
    mut on_progress: F,
    timeout: f64,
) -> Option<PathBuf> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(HEADERS_UA));
    let c = Client::builder()
        .timeout(Duration::from_secs_f64(timeout))
        .connect_timeout(Duration::from_secs_f64(timeout))
        .default_headers(headers)
        .build()
        .ok()?;
    let mut resp = c.get(url).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let dest = dest
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(SETUP_ASSET_NAME));
    let mut file = File::create(&dest).ok()?;
    let mut done = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = resp.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).ok()?;
        done += n as u64;
        on_progress(done, total);
    }
    let _ = file.flush();
    if dest.exists() && dest.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        Some(dest)
    } else {
        None
    }
}

pub fn is_installed_under_program_files(exe_path: &Path) -> bool {
    let resolved = exe_path
        .canonicalize()
        .unwrap_or_else(|_| exe_path.to_path_buf());
    let parts: Vec<String> = resolved
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let triggers = ["program files", "programfiles", "program files (x86)"];
    if parts.len() >= 2 && triggers.contains(&parts[1].as_str()) {
        return true;
    }
    let lowered = resolved.to_string_lossy().to_lowercase().replace('\\', "/");
    triggers
        .iter()
        .any(|t| lowered.contains(&format!("/{t}/")) || lowered.ends_with(t))
}

#[cfg(windows)]
pub fn apply_update(setup_path: &Path) -> bool {
    use std::ffi::c_void;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let setup = wide(&setup_path.to_string_lossy());
    let params = wide("/SILENT");
    let dir = setup_path
        .parent()
        .map(|p| wide(&p.to_string_lossy()))
        .unwrap_or_else(|| wide("."));
    let exe = std::env::current_exe().unwrap_or_default();
    let operation = if is_installed_under_program_files(&exe) {
        wide("runas")
    } else {
        wide("open")
    };
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            setup.as_ptr(),
            params.as_ptr(),
            dir.as_ptr(),
            1,
        )
    };
    result > 32
}

#[cfg(not(windows))]
pub fn apply_update(_setup_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_and_links() {
        assert!(is_newer("1.0.12", "1.0.13"));
        assert!(is_newer("1.0.12", "1.1.0"));
        assert!(!is_newer("1.0.12", "v1.0.12"));
        assert_eq!(
            setup_url_for("v1.2.3"),
            "https://github.com/nianqianha/WeReadDownloader/releases/download/v1.2.3/WeReadDownloader-Setup.exe"
        );
        assert_eq!(
            tag_from_url("https://github.com/x/y/releases/tag/v1.0.12").as_deref(),
            Some("v1.0.12")
        );
        assert!(tag_from_url("https://github.com/x/y/releases/tag/v1.1.0-beta").is_none());
    }

    #[test]
    fn parse_release_picks_setup_asset() {
        let payload = serde_json::json!({
            "tag_name": "v1.0.13",
            "body": " notes ",
            "prerelease": false,
            "draft": false,
            "assets": [
                {"name": "WeReadDownloader-Setup.exe", "browser_download_url": "https://example/setup.exe"}
            ]
        });
        let r = parse_release(&payload).unwrap();
        assert_eq!(r.version, "1.0.13");
        assert_eq!(r.setup_url, "https://example/setup.exe");
        assert_eq!(r.notes, "notes");
        let missing = serde_json::json!({"tag_name": "v1.0.13", "assets": []});
        assert!(parse_release(&missing).is_none());
        assert!(parse_release(&serde_json::json!({"tag_name": "nightly"})).is_none());
    }

    #[test]
    fn program_files_judgement() {
        assert!(is_installed_under_program_files(Path::new(
            r"C:\Program Files\WeReadDownloader\WeReadDesktop\WeReadDesktop.exe"
        )));
        assert!(!is_installed_under_program_files(Path::new(
            r"C:\Users\me\AppData\Local\Programs\WeReadDownloader\WeReadDesktop.exe"
        )));
    }
}
