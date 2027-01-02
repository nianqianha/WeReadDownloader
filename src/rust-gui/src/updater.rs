// App self-update (ported from weread/updater.py).
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, USER_AGENT};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const REPO_OWNER: &str = "nianqianha";
pub const REPO_NAME: &str = "WeReadDownloader";
pub const REPO_WEB: &str = "https://github.com/nianqianha/WeReadDownloader";
pub const RELEASES_WEB: &str = "https://github.com/nianqianha/WeReadDownloader/releases";
pub const RELEASES_API: &str =
    "https://api.github.com/repos/nianqianha/WeReadDownloader/releases/latest";
pub const SETUP_ASSET_NAME: &str = "WeReadDownloader-Setup.exe";
const HEADERS_UA: &str = "WeReadDownloader-SelfUpdate";
const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub raw_tag: String,
    pub setup_url: String,
    pub setup_sha256: String,
    pub notes: String,
    pub prerelease: bool,
    pub draft: bool,
    pub source: String,
}

fn normalize(tag: &str) -> Option<(u64, u64, u64)> {
    let re = Regex::new(r"^v?(\d+)\.(\d+)\.(\d+)$").unwrap();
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

pub fn releases_page_url() -> &'static str {
    RELEASES_WEB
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

pub fn is_trusted_setup_url(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    if u.scheme() != "https"
        || u.host_str() != Some("github.com")
        || !u.username().is_empty()
        || u.password().is_some()
        || u.port_or_known_default() != Some(443)
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return false;
    }
    let prefix = format!("/{REPO_OWNER}/{REPO_NAME}/releases/download/");
    let suffix = format!("/{SETUP_ASSET_NAME}");
    let Some(rest) = u.path().strip_prefix(&prefix) else {
        return false;
    };
    let Some(tag) = rest.strip_suffix(&suffix) else {
        return false;
    };
    !tag.is_empty() && !tag.contains('/') && normalize(tag).is_some()
}

fn is_allowed_setup_redirect(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    if u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.port_or_known_default() != Some(443)
    {
        return false;
    }
    matches!(
        u.host_str(),
        Some("github.com")
            | Some("objects.githubusercontent.com")
            | Some("release-assets.githubusercontent.com")
    )
}

fn parse_sha256_digest(raw: &str) -> Option<String> {
    let hex = raw.strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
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
    let mut setup_sha256 = String::new();
    if let Some(assets) = obj.get("assets").and_then(|v| v.as_array()) {
        for asset in assets {
            let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.eq_ignore_ascii_case(SETUP_ASSET_NAME) {
                let url = asset
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let digest = asset
                    .get("digest")
                    .and_then(|v| v.as_str())
                    .and_then(parse_sha256_digest);
                if let Some(d) = digest {
                    if is_trusted_setup_url(url) {
                        setup_url = url.to_string();
                        setup_sha256 = d;
                        break;
                    }
                }
            }
        }
    }
    if setup_url.is_empty() || setup_sha256.is_empty() {
        return None;
    }
    Some(Release {
        version: format!("{}.{}.{}", version.0, version.1, version.2),
        raw_tag: tag.to_string(),
        setup_url,
        setup_sha256,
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

fn read_limited_bytes(resp: reqwest::blocking::Response) -> Option<Vec<u8>> {
    if resp
        .content_length()
        .map(|n| n > MAX_METADATA_BYTES as u64)
        .unwrap_or(false)
    {
        return None;
    }
    let mut body = Vec::new();
    resp.take(MAX_METADATA_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() > MAX_METADATA_BYTES {
        None
    } else {
        Some(body)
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
    let body = read_limited_bytes(resp)?;
    let payload: serde_json::Value = serde_json::from_slice(&body).ok()?;
    let mut release = parse_release(&payload)?;
    if release.prerelease || release.draft {
        return None;
    }
    release.source = "api".into();
    Some(release)
}

pub fn fetch_latest(timeout: f64) -> Option<Release> {
    // Only the GitHub Release API exposes an asset digest; page/atom fallbacks
    // cannot be integrity-verified, so they are deliberately not accepted.
    fetch_via_api(timeout.clamp(2.0, 6.0))
}

const MAX_SETUP_BYTES: u64 = 256 * 1024 * 1024;

fn create_installer_file(dest: Option<&Path>) -> Option<(PathBuf, File)> {
    if let Some(path) = dest {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .ok()?;
        return Some((path.to_path_buf(), file));
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let dir = std::env::temp_dir();
    for attempt in 0..64 {
        let path = dir.join(format!(
            "WeReadDownloader-Setup-{}-{}-{}.exe",
            std::process::id(),
            nanos,
            attempt
        ));
        if let Ok(file) = OpenOptions::new().write(true).create_new(true).open(&path) {
            return Some((path, file));
        }
    }
    None
}

pub fn is_valid_sha256_hex(value: &str) -> bool {
    let value = value.trim();
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn release_is_verified(release: &Release) -> bool {
    is_trusted_setup_url(&release.setup_url) && is_valid_sha256_hex(&release.setup_sha256)
}

pub fn download_setup<F: FnMut(u64, u64)>(
    url: &str,
    expected_sha256: &str,
    dest: Option<&Path>,
    mut on_progress: F,
    timeout: f64,
) -> Option<PathBuf> {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&expected) {
        return None;
    }
    if !is_trusted_setup_url(url) {
        return None;
    }
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(HEADERS_UA));
    let c = Client::builder()
        .timeout(Duration::from_secs_f64(timeout))
        .connect_timeout(Duration::from_secs_f64(timeout))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 8 || !is_allowed_setup_redirect(attempt.url().as_str()) {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .default_headers(headers)
        .build()
        .ok()?;
    let mut resp = c.get(url).send().ok()?;
    if !resp.status().is_success() || !is_allowed_setup_redirect(resp.url().as_str()) {
        return None;
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if total > MAX_SETUP_BYTES {
        return None;
    }
    let (dest_path, mut file) = create_installer_file(dest)?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = match resp.read(&mut buf) {
            Ok(n) => n,
            Err(_) => {
                drop(file);
                let _ = fs::remove_file(&dest_path);
                return None;
            }
        };
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > MAX_SETUP_BYTES || file.write_all(&buf[..n]).is_err() {
            drop(file);
            let _ = fs::remove_file(&dest_path);
            return None;
        }
        hasher.update(&buf[..n]);
        on_progress(done, total);
    }
    if file.flush().is_err() {
        drop(file);
        let _ = fs::remove_file(&dest_path);
        return None;
    }
    drop(file);
    let actual = format!("{:x}", hasher.finalize());
    if !actual.eq_ignore_ascii_case(&expected) {
        let _ = fs::remove_file(&dest_path);
        return None;
    }
    Some(dest_path)
}

pub fn verify_file_sha256(path: &Path, expected_sha256: &str) -> bool {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(&expected)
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
fn open_locked_readonly(path: &Path) -> Option<File> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *mut c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut c_void,
        ) -> *mut c_void;
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // GENERIC_READ | FILE_SHARE_READ | OPEN_EXISTING | FILE_ATTRIBUTE_NORMAL.
    // Denying write/delete sharing freezes the bytes until the handle is dropped.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0x8000_0000,
            0x0000_0001,
            std::ptr::null_mut(),
            3,
            0x80,
            std::ptr::null_mut(),
        )
    };
    if handle.is_null() || handle as isize == -1 {
        return None;
    }
    Some(unsafe { File::from_raw_handle(handle as _) })
}

#[cfg(windows)]
pub fn apply_update(setup_path: &Path, expected_sha256: &str) -> bool {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&expected) {
        return false;
    }
    let Some(mut installer) = open_locked_readonly(setup_path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        match installer.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    if !format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(&expected) {
        return false;
    }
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
    let per_user = !is_installed_under_program_files(&std::env::current_exe().unwrap_or_default());
    let params = wide(if per_user {
        "/SILENT /CURRENTUSER"
    } else {
        "/SILENT"
    });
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
    // installer stays open (no write/delete sharing) through ShellExecuteW.
    let launched = result > 32;
    drop(installer);
    launched
}

#[cfg(not(windows))]
pub fn apply_update(_setup_path: &Path, _expected_sha256: &str) -> bool {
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
        assert!(releases_page_url().starts_with(REPO_WEB));
        assert!(releases_page_url().ends_with("/releases"));
        assert!(releases_page_url().starts_with("https://"));
        assert_eq!(
            tag_from_url("https://github.com/x/y/releases/tag/v1.0.12").as_deref(),
            Some("v1.0.12")
        );
        assert!(tag_from_url("https://github.com/x/y/releases/tag/v1.1.0-beta").is_none());
    }

    #[test]
    fn parse_release_picks_verified_setup_asset() {
        let digest = "a".repeat(64);
        let payload = serde_json::json!({
            "tag_name": "v1.0.13",
            "body": " notes ",
            "prerelease": false,
            "draft": false,
            "assets": [
                {"name": "WeReadDownloader-Setup.exe",
                 "browser_download_url": "https://github.com/nianqianha/WeReadDownloader/releases/download/v1.0.13/WeReadDownloader-Setup.exe",
                 "digest": format!("sha256:{digest}")}
            ]
        });
        let r = parse_release(&payload).unwrap();
        assert_eq!(r.version, "1.0.13");
        assert_eq!(r.setup_sha256, digest);
        assert_eq!(r.notes, "notes");
        let missing = serde_json::json!({"tag_name": "v1.0.13", "assets": []});
        assert!(parse_release(&missing).is_none());
        assert!(parse_release(&serde_json::json!({"tag_name": "nightly"})).is_none());
    }

    #[test]
    fn parse_release_rejects_untrusted_url_or_missing_digest() {
        let digest = "b".repeat(64);
        let bad_url = serde_json::json!({
            "tag_name": "v1.0.13",
            "assets": [{
                "name": "WeReadDownloader-Setup.exe",
                "browser_download_url": "https://evil.example/WeReadDownloader-Setup.exe",
                "digest": format!("sha256:{digest}")
            }]
        });
        assert!(parse_release(&bad_url).is_none());
        let no_digest = serde_json::json!({
            "tag_name": "v1.0.13",
            "assets": [{
                "name": "WeReadDownloader-Setup.exe",
                "browser_download_url": "https://github.com/nianqianha/WeReadDownloader/releases/download/v1.0.13/WeReadDownloader-Setup.exe"
            }]
        });
        assert!(parse_release(&no_digest).is_none());
        assert!(!is_trusted_setup_url("https://example.test/setup.exe"));
        assert!(is_trusted_setup_url(&setup_url_for("v1.2.3")));
    }

    #[test]
    fn setup_url_and_version_validation_rejects_ambiguous_forms() {
        assert!(!is_newer("1.0.12", "v1.0.12-beta"));
        assert!(!is_newer("1.0.12", "v1.0.12.4"));
        let valid = setup_url_for("v1.0.13");
        assert!(is_trusted_setup_url(&valid));
        assert!(!is_trusted_setup_url(
            "https://evil@github.com/nianqianha/WeReadDownloader/releases/download/v1.0.13/WeReadDownloader-Setup.exe"
        ));
        assert!(!is_trusted_setup_url(
            "https://github.com:8443/nianqianha/WeReadDownloader/releases/download/v1.0.13/WeReadDownloader-Setup.exe"
        ));
        assert!(!is_trusted_setup_url(
            "https://github.com/nianqianha/WeReadDownloader/releases/download/not-a-tag/WeReadDownloader-Setup.exe"
        ));
        assert!(is_allowed_setup_redirect(
            "https://release-assets.githubusercontent.com/github-production-release-asset/x"
        ));
        assert!(!is_allowed_setup_redirect(
            "http://release-assets.githubusercontent.com/x"
        ));
        assert!(!is_allowed_setup_redirect("https://evil.example/x"));
    }

    #[test]
    fn verify_file_sha256_rejects_wrong_or_malformed_hash() {
        let path =
            std::env::temp_dir().join(format!("weread-updater-hash-{}.bin", std::process::id()));
        fs::write(&path, b"installer-bytes").unwrap();
        let mut h = Sha256::new();
        h.update(b"installer-bytes");
        let digest = format!("{:x}", h.finalize());
        assert!(verify_file_sha256(&path, &digest));
        assert!(!verify_file_sha256(&path, &"0".repeat(64)));
        assert!(!verify_file_sha256(&path, "not-a-digest"));
        let _ = fs::remove_file(&path);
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
