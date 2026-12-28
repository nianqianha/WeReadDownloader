// Background processes and network workers for the GUI. The UI thread only
// consumes Events; every blocking call happens on a thread owned here.
use crate::updater;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub type Waker = Arc<dyn Fn() + Send + Sync>;
const MAX_COVER_BYTES: usize = 16 * 1024 * 1024;
const MAX_WORKER_LINE_BYTES: usize = 4 * 1024 * 1024;

fn read_limited_line<R: BufRead>(reader: &mut R, max: usize) -> std::io::Result<Option<String>> {
    let mut out: Vec<u8> = Vec::new();
    let mut overflow = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if out.is_empty() && !overflow {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if !overflow {
                if out.len() + pos > max {
                    overflow = true;
                    out.clear();
                } else {
                    out.extend_from_slice(&buf[..pos]);
                }
            }
            reader.consume(pos + 1);
            break;
        }
        let len = buf.len();
        if !overflow {
            if out.len() + len > max {
                overflow = true;
                out.clear();
            } else {
                out.extend_from_slice(buf);
            }
        }
        reader.consume(len);
    }
    if overflow {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "worker line exceeds size limit",
        ));
    }
    Ok(Some(
        String::from_utf8_lossy(&out)
            .trim_end_matches('\r')
            .to_string(),
    ))
}

const COVER_HOST_SUFFIXES: &[&str] = &[
    "weread.qq.com",
    "qq.com",
    "qpic.cn",
    "myqcloud.com",
    "qcloud.com",
    "gtimg.cn",
];

pub fn is_allowed_cover_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    COVER_HOST_SUFFIXES
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

#[derive(Debug, Clone)]
pub enum LoginEvent {
    Qr(PathBuf),
    Otp(String),
    Ok(String),
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum Event {
    JobStarted {
        job: u64,
        pid: u32,
    },
    JobLine {
        job: u64,
        line: String,
    },
    JobEnd {
        job: u64,
        code: i32,
    },
    Login(LoginEvent),
    Cover {
        book_id: String,
        bytes: Option<Vec<u8>>,
    },
    UpdateChecked {
        latest: Option<updater::Release>,
        silent: bool,
    },
    SetupDownloaded {
        path: Option<PathBuf>,
        version: String,
        sha256: String,
    },
}

struct ServiceRequest {
    id: u64,
    cmd: String,
    args: Value,
}

pub struct Backend {
    tx: Sender<Event>,
    service_tx: Sender<ServiceRequest>,
    waker: Waker,
    kills: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
}

pub fn create_backend(waker: Waker) -> (Backend, std::sync::mpsc::Receiver<Event>) {
    let (tx, rx) = channel();
    let (service_tx, service_rx) = channel::<ServiceRequest>();
    let tx_thread = tx.clone();
    let waker_thread = waker.clone();
    let kills: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    thread::spawn(move || service_loop(service_rx, tx_thread, waker_thread));
    (
        Backend {
            tx,
            service_tx,
            waker,
            kills,
        },
        rx,
    )
}

/// 离屏截图工具专用：不启动服务线程、不访问网络与 worker 的空后端。
pub fn dry_backend() -> Backend {
    let (tx, _rx) = channel();
    let (service_tx, _service_rx) = channel::<ServiceRequest>();
    Backend {
        tx,
        service_tx,
        waker: Arc::new(|| {}),
        kills: Arc::new(Mutex::new(HashMap::new())),
    }
}

fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

fn worker_env(cmd: &mut Command) {
    cmd.env("PYTHONIOENCODING", "utf-8");
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
}

impl Backend {
    pub fn service_request(&self, id: u64, cmd: &str, args: Value) {
        let _ = self.service_tx.send(ServiceRequest {
            id,
            cmd: cmd.to_string(),
            args,
        });
    }

    pub fn spawn_job(&self, job: u64, command: Vec<String>) {
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        let kill = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.kills.lock() {
            map.insert(job, kill.clone());
        }
        let kills = self.kills.clone();
        thread::spawn(move || {
            run_command_job(job, command, tx, waker, kill);
            if let Ok(mut map) = kills.lock() {
                map.remove(&job);
            }
        });
    }

    pub fn kill_job(&self, job: u64) {
        if let Ok(map) = self.kills.lock() {
            if let Some(flag) = map.get(&job) {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn fetch_cover(&self, book_id: String, url: String) {
        if url.trim().is_empty() {
            return;
        }
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let bytes = if !is_allowed_cover_url(&url) {
                None
            } else {
                reqwest::blocking::Client::builder()
                    .timeout(Duration::from_secs(12))
                    .connect_timeout(Duration::from_secs(6))
                    .redirect(reqwest::redirect::Policy::custom(|attempt| {
                        if attempt.previous().len() >= 3
                            || !is_allowed_cover_url(attempt.url().as_str())
                        {
                            attempt.stop()
                        } else {
                            attempt.follow()
                        }
                    }))
                    .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0")
                    .build()
                    .ok()
                    .and_then(|c| c.get(&url).send().ok())
                    .and_then(|resp| {
                        if !resp.status().is_success() {
                            return None;
                        }
                        if !is_allowed_cover_url(resp.url().as_str()) {
                            return None;
                        }
                        if resp
                            .content_length()
                            .map(|n| n > MAX_COVER_BYTES as u64)
                            .unwrap_or(false)
                        {
                            return None;
                        }
                        let mut body = Vec::new();
                        resp.take(MAX_COVER_BYTES as u64 + 1)
                            .read_to_end(&mut body)
                            .ok()?;
                        if body.len() > MAX_COVER_BYTES {
                            None
                        } else {
                            Some(body)
                        }
                    })
            };
            let _ = tx.send(Event::Cover { book_id, bytes });
            waker();
        });
    }

    pub fn check_update(&self, silent: bool) {
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let latest = updater::fetch_latest(8.0);
            let _ = tx.send(Event::UpdateChecked { latest, silent });
            waker();
        });
    }

    pub fn download_update(&self, url: String, version: String, sha256: String) {
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        let verified = updater::is_trusted_setup_url(&url) && updater::is_valid_sha256_hex(&sha256);
        thread::spawn(move || {
            let path = if verified {
                updater::download_setup(&url, &sha256, None, |_, _| {}, 120.0)
            } else {
                None
            };
            let _ = tx.send(Event::SetupDownloaded {
                path,
                version,
                sha256,
            });
            waker();
        });
    }

    pub fn start_login(&self, worker: &[String]) -> Option<LoginHandle> {
        spawn_login(worker, self.tx.clone(), self.waker.clone())
    }
}

pub struct LoginHandle {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
}

impl LoginHandle {
    pub fn send_otp(&self, otp: &str) {
        if let Ok(mut guard) = self.stdin.lock() {
            if let Some(stdin) = guard.as_mut() {
                let _ = writeln!(stdin, "{}", otp.trim());
                let _ = stdin.flush();
            }
        }
    }
    pub fn cancel(&self) {
        self.send_otp("cancel");
    }
}

fn spawn_login(worker: &[String], tx: Sender<Event>, waker: Waker) -> Option<LoginHandle> {
    if worker.is_empty() {
        return None;
    }
    let mut cmd = Command::new(&worker[0]);
    cmd.args(&worker[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONIOENCODING", "utf-8");
    if let Some(parent) = Path::new(&worker[0]).parent() {
        cmd.current_dir(parent);
    }
    hide_console(&mut cmd);
    worker_env(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let stdin_handle = Arc::new(Mutex::new(Some(stdin)));
    // Drain stderr concurrently so a chatty worker cannot block on a full pipe.
    let stderr_drain = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut sink = std::io::sink();
        let _ = std::io::copy(&mut reader, &mut sink);
    });
    let tx2 = tx.clone();
    let waker2 = waker.clone();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let line = match read_limited_line(&mut reader, MAX_WORKER_LINE_BYTES) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => continue,
                Err(_) => break,
            };
            let line = line.trim_end_matches('\r').to_string();
            if let Some(path) = line.strip_prefix("LOGIN_QR ") {
                let _ = tx2.send(Event::Login(LoginEvent::Qr(PathBuf::from(path.trim()))));
            } else if let Some(msg) = line.strip_prefix("LOGIN_OTP ") {
                let _ = tx2.send(Event::Login(LoginEvent::Otp(msg.to_string())));
            } else if let Some(account) = line.strip_prefix("LOGIN_OK ") {
                let _ = tx2.send(Event::Login(LoginEvent::Ok(account.trim().to_string())));
            } else if let Some(msg) = line.strip_prefix("LOGIN_FAIL ") {
                let _ = tx2.send(Event::Login(LoginEvent::Failed(msg.to_string())));
            } else if line.starts_with("LOGIN_FAIL") {
                let _ = tx2.send(Event::Login(LoginEvent::Failed(line)));
            }
            waker2();
        }
        let _ = child.wait();
        let _ = stderr_drain.join();
        waker2();
    });
    Some(LoginHandle {
        stdin: stdin_handle,
    })
}

fn run_command_job(
    job: u64,
    command: Vec<String>,
    tx: Sender<Event>,
    waker: Waker,
    kill: Arc<AtomicBool>,
) {
    if command.is_empty() {
        let _ = tx.send(Event::JobEnd { job, code: -1 });
        waker();
        return;
    }
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONIOENCODING", "utf-8");
    if let Some(parent) = Path::new(&command[0]).parent() {
        cmd.current_dir(parent);
    }
    hide_console(&mut cmd);
    worker_env(&mut cmd);
    let mut child: Child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(Event::JobLine {
                job,
                line: format!("FAILED OSError 无法启动下载组件：{e}"),
            });
            let _ = tx.send(Event::JobEnd { job, code: -1 });
            waker();
            return;
        }
    };
    let _ = tx.send(Event::JobStarted {
        job,
        pid: child.id(),
    });
    waker();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let tx_err = tx.clone();
    let waker_err = waker.clone();
    let err_thread = thread::spawn(move || {
        if let Some(stream) = stderr {
            let mut reader = BufReader::new(stream);
            while let Ok(Some(line)) = read_limited_line(&mut reader, MAX_WORKER_LINE_BYTES) {
                let _ = tx_err.send(Event::JobLine { job, line });
                waker_err();
            }
        }
    });
    let tx_out = tx.clone();
    let waker_out = waker.clone();
    let out_thread = thread::spawn(move || {
        if let Some(stream) = stdout {
            let mut reader = BufReader::new(stream);
            while let Ok(Some(line)) = read_limited_line(&mut reader, MAX_WORKER_LINE_BYTES) {
                let _ = tx_out.send(Event::JobLine { job, line });
                waker_out();
            }
        }
    });
    let code = loop {
        if kill.load(Ordering::SeqCst) {
            let _ = child.kill();
        }
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(-1),
            Ok(None) => thread::sleep(Duration::from_millis(30)),
            Err(_) => {
                let _ = child.kill();
                break -1;
            }
        }
    };
    let _ = out_thread.join();
    let _ = err_thread.join();
    let _ = tx.send(Event::JobEnd { job, code });
    waker();
}

struct ServiceProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

fn service_loop(rx: std::sync::mpsc::Receiver<ServiceRequest>, tx: Sender<Event>, waker: Waker) {
    let mut proc: Option<ServiceProcess> = None;
    while let Ok(req) = rx.recv() {
        if proc.is_none() {
            let args = vec!["--serve".to_string()];
            let cmd = crate::core::worker_command(&args);
            let Some(command) = cmd else {
                let _ = tx.send(Event::JobLine {
                    job: req.id,
                    line: "FAILED RuntimeError 缺少下载组件 WeReadWorker.exe".into(),
                });
                let _ = tx.send(Event::JobEnd {
                    job: req.id,
                    code: -1,
                });
                waker();
                continue;
            };
            let mut c = Command::new(&command[0]);
            c.args(&command[1..])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .env("PYTHONIOENCODING", "utf-8");
            if let Some(parent) = Path::new(&command[0]).parent() {
                c.current_dir(parent);
            }
            hide_console(&mut c);
            worker_env(&mut c);
            if let Ok(mut child) = c.spawn() {
                let stdin = child.stdin.take();
                let stdout = child.stdout.take();
                if let (Some(stdin), Some(stdout)) = (stdin, stdout) {
                    let mut stdout = BufReader::new(stdout);
                    let first = read_limited_line(&mut stdout, MAX_WORKER_LINE_BYTES)
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    let ready: Value = serde_json::from_str(first.trim()).unwrap_or(Value::Null);
                    if ready.get("event").and_then(|v| v.as_str()) == Some("ready") {
                        proc = Some(ServiceProcess {
                            child,
                            stdin,
                            stdout,
                        });
                    } else {
                        let _ = child.kill();
                    }
                } else {
                    let _ = child.kill();
                }
            }
            if proc.is_none() {
                let _ = tx.send(Event::JobLine {
                    job: req.id,
                    line: "FAILED WorkerUnavailable 常驻下载组件启动失败".into(),
                });
                let _ = tx.send(Event::JobEnd {
                    job: req.id,
                    code: -1,
                });
                waker();
                continue;
            }
        }
        let Some(p) = proc.as_mut() else { continue };
        let payload = json!({"id": req.id, "cmd": req.cmd, "args": req.args});
        let ok = writeln!(p.stdin, "{}", payload).is_ok() && p.stdin.flush().is_ok();
        if !ok {
            proc = None;
            let _ = tx.send(Event::JobLine {
                job: req.id,
                line: "FAILED WorkerUnavailable 常驻下载组件意外退出".into(),
            });
            let _ = tx.send(Event::JobEnd {
                job: req.id,
                code: -1,
            });
            waker();
            continue;
        }
        let mut eof = false;
        loop {
            let raw = match read_limited_line(&mut p.stdout, MAX_WORKER_LINE_BYTES) {
                Ok(Some(s)) => s,
                Ok(None) | Err(_) => {
                    eof = true;
                    break;
                }
            };
            let msg: Value = match serde_json::from_str(raw.trim()) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if msg.get("id").and_then(|v| v.as_u64()) != Some(req.id) {
                continue;
            }
            if let Some(line) = msg.get("line").and_then(|v| v.as_str()) {
                let _ = tx.send(Event::JobLine {
                    job: req.id,
                    line: line.to_string(),
                });
                waker();
                continue;
            }
            if msg.get("event").and_then(|v| v.as_str()) == Some("end") {
                let code = msg.get("code").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
                let _ = tx.send(Event::JobEnd { job: req.id, code });
                waker();
                break;
            }
        }
        if eof {
            if let Some(mut dead) = proc.take() {
                let _ = dead.child.kill();
                let _ = dead.child.wait();
            }
            let _ = tx.send(Event::JobLine {
                job: req.id,
                line: "FAILED WorkerUnavailable 常驻下载组件意外退出".into(),
            });
            let _ = tx.send(Event::JobEnd {
                job: req.id,
                code: -1,
            });
            waker();
        }
    }
    if let Some(mut p) = proc.take() {
        let _ = writeln!(p.stdin, "{{\"cmd\": \"quit\"}}");
        let _ = p.stdin.flush();
        let deadline = std::time::Instant::now() + Duration::from_millis(1500);
        loop {
            match p.child.try_wait() {
                Ok(Some(_)) => break,
                _ if std::time::Instant::now() >= deadline => {
                    let _ = p.child.kill();
                    let _ = p.child.wait();
                    break;
                }
                _ => thread::sleep(Duration::from_millis(30)),
            }
        }
    }
}

pub fn parse_shelf(value: &str) -> Option<Vec<crate::core::BookRow>> {
    let raw = value.strip_prefix("SHELF\t")?;
    let arr: Vec<Value> = serde_json::from_str(raw).ok()?;
    Some(
        arr.iter()
            .filter_map(crate::core::BookRow::from_value)
            .collect(),
    )
}

pub fn export_args(
    book_id: &str,
    output: &Path,
    annotation_mode: &str,
    translation_mode: &str,
    underline_marks: bool,
    jobs: i64,
) -> Option<Vec<String>> {
    if !crate::core::is_valid_book_id(book_id) {
        return None;
    }
    let mut args: Vec<String> = vec![
        book_id.to_string(),
        "--output".into(),
        output.to_string_lossy().to_string(),
        "--jobs".into(),
        jobs.clamp(1, 4).to_string(),
    ];
    match annotation_mode {
        "注释" => {
            args.push("--no-thoughts".into());
            args.push("--unified-appendix".into());
            args.push("--appendix-scope".into());
            args.push("notes".into());
        }
        "想法" => {
            args.push("--unified-appendix".into());
            args.push("--appendix-scope".into());
            args.push("thoughts".into());
        }
        "纯正文" => {
            args.push("--no-annotations".into());
        }
        _ => {
            args.push("--unified-appendix".into());
            args.push("--appendix-scope".into());
            args.push("both".into());
        }
    }
    if !underline_marks {
        args.push("--no-underline-marks".into());
    }
    let translation = match translation_mode {
        "仅译文" => "translation",
        "仅原文" => "original",
        _ => "bilingual",
    };
    args.push("--translation".into());
    args.push(translation.into());
    Some(args)
}

pub fn parse_export_workflow_line(value: &str) -> Option<(usize, usize)> {
    if !value.starts_with('[') || !value.contains('/') {
        return None;
    }
    let end = value.find(']')?;
    let inside = &value[1..end];
    let (a, b) = inside.split_once('/')?;
    let current: usize = a.trim().parse().ok()?;
    let total: usize = b.trim().parse().ok()?;
    if total == 0 {
        return None;
    }
    Some((current, total))
}

// unused import guard for BTreeMap used in older callers/tests
#[allow(dead_code)]
fn _btree_map_marker(_m: BTreeMap<String, String>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_args_follow_annotation_and_translation_modes() {
        let out = Path::new("C:/out");
        let args = export_args("123", out, "注释", "仅译文", false, 2).unwrap();
        assert!(args.contains(&"--no-thoughts".to_string()));
        assert!(args.contains(&"--appendix-scope".to_string()));
        assert!(args.contains(&"notes".to_string()));
        assert!(args.contains(&"--no-underline-marks".to_string()));
        let pos = args.iter().position(|x| x == "--translation").unwrap();
        assert_eq!(args[pos + 1], "translation");
        let args = export_args("123", out, "纯正文", "双语", true, 1).unwrap();
        assert!(args.contains(&"--no-annotations".to_string()));
        let args = export_args("123", out, "想法", "仅原文", true, 1).unwrap();
        assert!(args.contains(&"thoughts".to_string()));
        assert_eq!(args[args.len() - 1], "original");
        assert!(export_args("--output", out, "注释", "仅译文", false, 2).is_none());
    }

    #[test]
    fn cover_urls_are_restricted_to_weread_domains() {
        assert!(is_allowed_cover_url(
            "https://cdn.weread.qq.com/weread/cover/1/t6_1.jpg"
        ));
        assert!(is_allowed_cover_url(
            "https://wfqqreader-1.image.myqcloud.com/cover.jpg"
        ));
        assert!(!is_allowed_cover_url("http://cdn.weread.qq.com/cover.jpg"));
        assert!(!is_allowed_cover_url("https://127.0.0.1/cover.jpg"));
        assert!(!is_allowed_cover_url("https://evil.example/cover.jpg"));
        assert!(!is_allowed_cover_url(
            "https://cdn.weread.qq.com.evil.example/x.jpg"
        ));
    }

    #[test]
    fn book_rows_reject_non_identifier_book_ids() {
        assert!(crate::core::BookRow::from_value(
            &serde_json::json!({"bookId": "19480992", "title": "t"})
        )
        .is_some());
        assert!(crate::core::BookRow::from_value(
            &serde_json::json!({"bookId": "--output", "title": "t"})
        )
        .is_none());
        assert!(crate::core::BookRow::from_value(
            &serde_json::json!({"bookId": "a b", "title": "t"})
        )
        .is_none());
    }

    #[test]
    fn progress_lines_parse() {
        assert_eq!(parse_export_workflow_line("[2/11] Fetching"), Some((2, 11)));
        assert!(parse_export_workflow_line("[RESUME] x").is_none());
        assert!(parse_export_workflow_line("plain").is_none());
    }

    #[test]
    fn parse_shelf_line() {
        let line = "SHELF\t[{\"bookId\":\"1\",\"title\":\"书\",\"author\":\"甲\"}]";
        let rows = parse_shelf(line).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].book_id, "1");
        assert!(parse_shelf("not shelf").is_none());
    }
}
