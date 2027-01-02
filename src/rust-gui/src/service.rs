// Background processes and network workers for the GUI. The UI thread only
// consumes Events; every blocking call happens on a thread owned here.
mod children;

use self::children::{WorkerChild, Workers};
use crate::updater;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

pub type Waker = Arc<dyn Fn() + Send + Sync>;
const MAX_COVER_BYTES: usize = 16 * 1024 * 1024;
const MAX_WORKER_LINE_BYTES: usize = 4 * 1024 * 1024;

fn read_limited_line<R: BufRead>(reader: &mut R, max: usize) -> std::io::Result<Option<String>> {
    let mut bytes = Vec::new();
    let count = reader.take(max as u64 + 1).read_until(b'\n', &mut bytes)?;
    if count == 0 {
        return Ok(None);
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.len() > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "worker line exceeds size limit",
        ));
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| std::io::ErrorKind::InvalidData.into())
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
    Login {
        session: u64,
        event: LoginEvent,
    },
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
    dry: bool,
    workers: Arc<Workers>,
    tx: Sender<Event>,
    service_tx: Sender<ServiceRequest>,
    waker: Waker,
    kills: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
}

impl Drop for Backend {
    fn drop(&mut self) {
        // The process may exit before detached reader threads run their destructors.
        self.shutdown();
    }
}

pub fn create_backend(waker: Waker) -> (Backend, std::sync::mpsc::Receiver<Event>) {
    let (tx, rx) = channel();
    let (service_tx, service_rx) = channel::<ServiceRequest>();
    let tx_thread = tx.clone();
    let waker_thread = waker.clone();
    let kills: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    let workers = Arc::new(Workers::default());
    let service_workers = workers.clone();
    thread::spawn(move || service_loop(service_rx, tx_thread, waker_thread, service_workers));
    (
        Backend {
            dry: false,
            workers,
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
        dry: true,
        workers: Arc::default(),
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
    #[cfg(not(windows))]
    let _ = cmd;
}

fn worker_env(cmd: &mut Command) {
    cmd.env("PYTHONIOENCODING", "utf-8");
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
}

impl Backend {
    /// Poll without holding up the window loop during process creation or exit.
    pub(crate) fn poll_shutdown(&self) -> bool {
        self.workers.shutdown()
    }

    /// Also used when the backend is dropped without a final GUI frame.
    pub fn shutdown(&self) {
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while !self.poll_shutdown() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub(crate) fn is_dry(&self) -> bool {
        self.dry
    }
    pub fn service_request(&self, id: u64, cmd: &str, args: Value) {
        if self.dry {
            return;
        }
        if self
            .service_tx
            .send(ServiceRequest {
                id,
                cmd: cmd.to_string(),
                args,
            })
            .is_err()
        {
            finish_job(
                &self.tx,
                &self.waker,
                id,
                -1,
                Some("WorkerUnavailable 常驻下载线程已停止。".into()),
            );
        }
    }

    pub fn spawn_job(&self, job: u64, command: Vec<String>) {
        if self.dry {
            return;
        }

        let tx = self.tx.clone();
        let waker = self.waker.clone();
        let kill = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.kills.lock() {
            map.insert(job, kill.clone());
        }
        let kills = self.kills.clone();
        let workers = self.workers.clone();
        thread::spawn(move || {
            run_command_job(job, command, tx, waker, kill, &workers);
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
        if self.dry || url.trim().is_empty() || !is_allowed_cover_url(&url) {
            return;
        }
        let _ = cover_jobs().send(CoverJob {
            book_id,
            url,
            tx: self.tx.clone(),
            waker: self.waker.clone(),
        });
    }

    pub fn check_update(&self, silent: bool) {
        if self.dry {
            return;
        }

        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let latest = updater::fetch_latest(8.0);
            let _ = tx.send(Event::UpdateChecked { latest, silent });
            waker();
        });
    }

    pub fn download_update(&self, url: String, version: String, sha256: String) {
        if self.dry {
            return;
        }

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
        if self.dry {
            return None;
        }

        spawn_login(worker, self.tx.clone(), self.waker.clone(), &self.workers)
    }
}

fn worker(
    workers: &Workers,
    command: &[String],
    input: Stdio,
    errors: Stdio,
    cancelled: Option<&AtomicBool>,
) -> std::io::Result<WorkerChild> {
    let executable = command.first().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut cmd = Command::new(executable);
    cmd.args(&command[1..])
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(errors);
    if let Some(parent) = Path::new(executable)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        cmd.current_dir(parent);
    }
    hide_console(&mut cmd);
    worker_env(&mut cmd);
    workers.spawn(cancelled, || cmd.spawn())
}

pub struct LoginHandle {
    id: u64,
    stdin: Mutex<Option<ChildStdin>>,
    session: Arc<Mutex<LoginSession>>,
}

struct LoginSession {
    child: Option<WorkerChild>,
    cancelled: bool,
}

impl LoginHandle {
    pub fn session_id(&self) -> u64 {
        self.id
    }

    #[cfg(test)]
    pub(crate) fn for_test(id: u64) -> Self {
        Self {
            id,
            stdin: Mutex::new(None),
            session: Arc::new(Mutex::new(LoginSession {
                child: None,
                cancelled: false,
            })),
        }
    }

    pub fn send_otp(&self, otp: &str) {
        if let Ok(mut guard) = self.stdin.lock() {
            if let Some(stdin) = guard.as_mut() {
                let _ = writeln!(stdin, "{}", otp.trim());
                let _ = stdin.flush();
            }
        }
    }
    pub fn cancel(&self) {
        // Worker reads stdin only at the OTP prompt. A QR poll must also stop.
        if let Ok(mut session) = self.session.lock() {
            if !session.cancelled {
                session.cancelled = true;
                if let Some(child) = session.child.as_mut() {
                    let _ = child.process().kill();
                }
            }
        }
        if let Ok(mut stdin) = self.stdin.lock() {
            stdin.take();
        }
    }
}

impl Drop for LoginHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct CoverJob {
    book_id: String,
    url: String,
    tx: Sender<Event>,
    waker: Waker,
}

fn cover_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(12))
                .connect_timeout(Duration::from_secs(6))
                .https_only(true)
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
        })
        .as_ref()
}

fn fetch_cover_bytes(url: &str) -> Option<Vec<u8>> {
    let resp = cover_client()?.get(url).send().ok()?;
    if !resp.status().is_success() || !is_allowed_cover_url(resp.url().as_str()) {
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
}

fn cover_jobs() -> &'static Sender<CoverJob> {
    static JOBS: OnceLock<Sender<CoverJob>> = OnceLock::new();
    JOBS.get_or_init(|| {
        let (tx, rx) = channel::<CoverJob>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..4 {
            let rx = rx.clone();
            thread::spawn(move || loop {
                let job = {
                    let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                    guard.recv()
                };
                let Ok(job) = job else {
                    break;
                };
                let bytes = fetch_cover_bytes(&job.url);
                let _ = job.tx.send(Event::Cover {
                    book_id: job.book_id,
                    bytes,
                });
                (job.waker)();
            });
        }
        tx
    })
}

fn spawn_login(
    worker_args: &[String],
    tx: Sender<Event>,
    waker: Waker,
    workers: &Workers,
) -> Option<LoginHandle> {
    let child = worker(workers, worker_args, Stdio::piped(), Stdio::null(), None).ok()?;
    let stdin = child.process().stdin.take()?;
    let stdout = child.process().stdout.take()?;
    let session = Arc::new(Mutex::new(LoginSession {
        child: Some(child),
        cancelled: false,
    }));
    static NEXT_LOGIN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT_LOGIN.fetch_add(1, Ordering::Relaxed);
    let handle = LoginHandle {
        id,
        stdin: Mutex::new(Some(stdin)),
        session: session.clone(),
    };
    thread::spawn(move || {
        let send = |event| {
            // Serialize sends with cancellation. Events already in the App's
            // queue require a session identifier at the consumer to disambiguate.
            let Ok(state) = session.lock() else {
                return false;
            };
            if state.cancelled || tx.send(Event::Login { session: id, event }).is_err() {
                return false;
            }
            drop(state);
            waker();
            true
        };
        let mut reader = BufReader::new(stdout);
        let mut terminal = None;
        let mut broken = false;
        loop {
            let line = match read_limited_line(&mut reader, MAX_WORKER_LINE_BYTES) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(_) => {
                    broken = true;
                    break;
                }
            };
            if terminal.is_some() && line.starts_with("LOGIN_") {
                broken = true;
                break;
            }
            if let Some(path) = line.strip_prefix("LOGIN_QR ") {
                if !send(LoginEvent::Qr(PathBuf::from(path.trim()))) {
                    broken = true;
                    break;
                }
            } else if let Some(msg) = line.strip_prefix("LOGIN_OTP ") {
                if !send(LoginEvent::Otp(msg.to_string())) {
                    broken = true;
                    break;
                }
            } else if let Some(account) = line.strip_prefix("LOGIN_OK ") {
                terminal = Some(LoginEvent::Ok(account.trim().to_string()));
            } else if let Some(msg) = line.strip_prefix("LOGIN_FAIL") {
                terminal = Some(LoginEvent::Failed(if msg.trim().is_empty() {
                    "扫码登录失败。".into()
                } else {
                    msg.trim().into()
                }));
            }
        }
        let Some(child) = session.lock().ok().and_then(|mut s| s.child.take()) else {
            return;
        };
        let success = !broken && child.wait_for_exit(Duration::from_secs(2));
        drop(child);
        let event = match terminal {
            Some(event @ LoginEvent::Failed(_)) if !broken => event,
            Some(event @ LoginEvent::Ok(_)) if success && !broken => event,
            _ => LoginEvent::Failed("登录组件异常退出，请重新扫码。".into()),
        };
        send(event);
    });
    Some(handle)
}

fn job_line(tx: &Sender<Event>, waker: &Waker, job: u64, line: String) {
    let _ = tx.send(Event::JobLine { job, line });
    waker();
}

fn finish_job(tx: &Sender<Event>, waker: &Waker, job: u64, code: i32, failure: Option<String>) {
    if let Some(message) = failure {
        let _ = tx.send(Event::JobLine {
            job,
            line: format!("FAILED {message}"),
        });
    }
    let _ = tx.send(Event::JobEnd { job, code });
    waker();
}

fn run_command_job(
    job: u64,
    command: Vec<String>,
    tx: Sender<Event>,
    waker: Waker,
    kill: Arc<AtomicBool>,
    workers: &Workers,
) {
    let child = match worker(
        workers,
        &command,
        Stdio::null(),
        Stdio::piped(),
        Some(&kill),
    ) {
        Ok(c) => c,
        Err(_) if kill.load(Ordering::SeqCst) => {
            finish_job(&tx, &waker, job, -1, None);
            return;
        }
        Err(e) => {
            finish_job(
                &tx,
                &waker,
                job,
                -1,
                Some(format!("OSError 无法启动下载组件：{e}")),
            );
            return;
        }
    };
    let _ = tx.send(Event::JobStarted {
        job,
        pid: child.process().id(),
    });
    waker();
    let broken = AtomicBool::new(false);
    let reported = AtomicBool::new(false);
    let mut code = thread::scope(|scope| {
        let drain = |stream: Box<dyn Read + Send>| {
            let mut reader = BufReader::new(stream);
            loop {
                match read_limited_line(&mut reader, MAX_WORKER_LINE_BYTES) {
                    Ok(Some(line)) => {
                        if line == "FAILED" || line.starts_with("FAILED ") {
                            reported.store(true, Ordering::Release);
                            if line.trim_end() == "FAILED" {
                                job_line(&tx, &waker, job, "FAILED 下载组件报告失败。".into());
                                continue;
                            }
                        }
                        job_line(&tx, &waker, job, line);
                    }
                    Ok(None) => return,
                    Err(_) => {
                        broken.store(true, Ordering::Release);
                        return;
                    }
                }
            }
        };
        let stdout = child.process().stdout.take().unwrap();
        let stderr = child.process().stderr.take().unwrap();
        let out = scope.spawn(move || drain(Box::new(stdout)));
        let err = scope.spawn(move || drain(Box::new(stderr)));
        let code = child.wait_for_job(&kill, &broken);
        let joined = out.join().is_ok() & err.join().is_ok();
        if !joined {
            broken.store(true, Ordering::Release);
        }
        code
    });
    let failure = if broken.load(Ordering::Acquire) {
        code = -1;
        Some("WorkerProtocol 下载组件输出损坏或单行过长。".into())
    } else if code != 0 && !reported.load(Ordering::Acquire) && !kill.load(Ordering::SeqCst) {
        Some(format!("WorkerExit 下载组件退出，退出码 {code}。"))
    } else {
        None
    };
    finish_job(&tx, &waker, job, code, failure);
}

const READY_TIMEOUT: Duration = Duration::from_secs(20);
const FRAME_TIMEOUT: Duration = Duration::from_secs(120);
const END_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Response {
    begun: bool,
    terminal: Option<bool>,
    ended: bool,
    failure: Option<String>,
}

fn failure_text(msg: &Value) -> Option<String> {
    ["message", "detail"].into_iter().find_map(|key| {
        let text = msg.get(key)?.as_str()?.trim();
        let text = text.strip_prefix("FAILED ").unwrap_or(text).trim();
        if text.is_empty() {
            return None;
        }
        Some(
            crate::core::redact_secrets(text)
                .chars()
                .filter(|c| !c.is_control())
                .take(1000)
                .collect(),
        )
    })
}

enum Frame {
    Line(String),
    Continue,
    End(i32),
}

impl Response {
    fn accept(
        &mut self,
        req: &ServiceRequest,
        msg: Value,
        modern: bool,
    ) -> Result<Frame, &'static str> {
        if self.ended {
            return Err("下载组件在请求结束后仍返回数据。");
        }
        if msg.get("id").and_then(Value::as_u64) != Some(req.id) {
            return Err("常驻下载组件返回了错误的请求编号。");
        }
        let event = msg.get("event").and_then(Value::as_str);
        if let Some(line) = msg.get("line") {
            if !self.begun
                || self.terminal.is_some()
                || (msg.get("event").is_some() && event != Some("line"))
            {
                return Err("常驻下载组件返回了顺序错误的数据。");
            }
            let line = line.as_str().ok_or("常驻下载组件返回了无效文本。")?;
            if line.contains(['\r', '\n']) {
                return Err("常驻下载组件返回了多行数据。");
            }
            if line == "FAILED" || line.starts_with("FAILED ") {
                let detail = line["FAILED".len()..].trim();
                if self.failure.is_none() {
                    self.failure = Some(if detail.is_empty() {
                        "下载组件报告失败。".into()
                    } else {
                        crate::core::redact_secrets(detail)
                    });
                }
                return Ok(Frame::Continue);
            }
            return Ok(Frame::Line(line.into()));
        }
        match event {
            Some("begin") if !self.begun && self.terminal.is_none() => self.begun = true,
            Some(kind @ ("done" | "error")) if self.terminal.is_none() => {
                let ok = kind == "done";
                // Invalid commands are rejected with error + end before begin.
                if ok && !self.begun {
                    return Err("下载组件尚未开始就报告成功。");
                }
                if let Some(id) = msg.get("bookId") {
                    if id.as_str().is_none() || Some(id) != req.args.get("bookId") {
                        return Err("常驻下载组件返回的书籍编号不匹配。");
                    }
                }
                self.terminal = Some(ok);
                if !ok && self.failure.is_none() {
                    self.failure = failure_text(&msg);
                }
            }
            Some("end") => {
                let code = msg
                    .get("code")
                    .and_then(Value::as_i64)
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or("下载组件未返回有效退出码。")?;
                // The original Worker used begin, zero or more lines, then end.
                // Once this process has sent done/error, never downgrade it.
                if self.terminal.is_none() && (modern || (!self.begun && code == 0)) {
                    return Err("下载组件缺少请求开始或完成标记。");
                }
                if self.terminal.is_some_and(|ok| ok != (code == 0))
                    || (code == 0 && self.failure.is_some())
                {
                    return Err("下载组件返回的完成状态与退出码冲突。");
                }
                if code != 0 && self.failure.is_none() {
                    self.failure = Some(
                        failure_text(&msg)
                            .unwrap_or_else(|| format!("下载组件退出，退出码 {code}。")),
                    );
                }
                self.ended = true;
                return Ok(Frame::End(code));
            }
            _ => return Err("常驻下载组件返回了重复或未知的协议事件。"),
        }
        Ok(Frame::Continue)
    }
}

struct ServiceProcess {
    child: WorkerChild,
    requests: std::sync::mpsc::SyncSender<String>,
    frames: std::sync::mpsc::Receiver<Result<Value, &'static str>>,
    modern: bool,
}

impl ServiceProcess {
    fn start(workers: &Workers, command: &[String]) -> Result<Self, String> {
        let child = worker(workers, command, Stdio::piped(), Stdio::null(), None)
            .map_err(|e| format!("常驻下载组件启动失败：{e}"))?;
        let mut stdin = child
            .process()
            .stdin
            .take()
            .ok_or("无法打开下载组件输入。")?;
        let stdout = child
            .process()
            .stdout
            .take()
            .ok_or("无法读取下载组件输出。")?;
        let (tx, frames) = std::sync::mpsc::sync_channel(8);
        let (requests, rx) = std::sync::mpsc::sync_channel::<String>(1);
        let write_errors = tx.clone();
        thread::spawn(move || {
            while let Ok(payload) = rx.recv() {
                if writeln!(stdin, "{payload}")
                    .and_then(|_| stdin.flush())
                    .is_err()
                {
                    let _ = write_errors.send(Err("无法写入常驻下载组件。"));
                    return;
                }
            }
        });
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let result = match read_limited_line(&mut reader, MAX_WORKER_LINE_BYTES) {
                    Ok(Some(line)) => {
                        serde_json::from_str(&line).map_err(|_| "常驻下载组件返回了无效 JSON。")
                    }
                    Ok(None) => Err("常驻下载组件意外退出。"),
                    Err(_) => Err("常驻下载组件输出损坏或单行过长。"),
                };
                let stop = result.is_err();
                if tx.send(result).is_err() || stop {
                    break;
                }
            }
        });
        let process = Self {
            child,
            requests,
            frames,
            modern: false,
        };
        let ready = process.receive(READY_TIMEOUT)?;
        if ready.get("event").and_then(Value::as_str) != Some("ready") {
            return Err(failure_text(&ready).unwrap_or_else(|| "常驻下载组件未就绪。".into()));
        }
        Ok(process)
    }

    fn receive(&self, timeout: Duration) -> Result<Value, &'static str> {
        self.frames.recv_timeout(timeout).map_err(|e| match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => "等待常驻下载组件响应超时。",
            std::sync::mpsc::RecvTimeoutError::Disconnected => "常驻下载组件意外退出。",
        })?
    }

    fn run(
        &mut self,
        req: &ServiceRequest,
        response: &mut Response,
        tx: &Sender<Event>,
        waker: &Waker,
    ) -> Result<i32, &'static str> {
        let payload = json!({"id":req.id,"cmd":req.cmd,"args":req.args});
        self.requests
            .try_send(payload.to_string())
            .map_err(|_| "无法写入常驻下载组件。")?;
        loop {
            let timeout = if response.terminal.is_some() {
                END_TIMEOUT
            } else {
                FRAME_TIMEOUT
            };
            let msg = self.receive(timeout)?;
            match response.accept(req, msg, self.modern)? {
                Frame::Line(line) => job_line(tx, waker, req.id, line),
                Frame::Continue => {}
                Frame::End(code) => {
                    self.modern |= response.terminal.is_some();
                    return Ok(code);
                }
            }
        }
    }
}

fn service_loop(
    rx: std::sync::mpsc::Receiver<ServiceRequest>,
    tx: Sender<Event>,
    waker: Waker,
    workers: Arc<Workers>,
) {
    let mut process: Option<ServiceProcess> = None;
    while !workers.closing() {
        let request = if process.is_some() {
            rx.recv_timeout(Duration::from_millis(500))
        } else {
            rx.recv()
                .map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected)
        };
        if workers.closing() {
            break;
        }
        // Unsolicited output (including a late duplicate end) belongs to no
        // request. Discard the process before sending it another command.
        if process.as_ref().is_some_and(|p| {
            !matches!(
                p.frames.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            )
        }) {
            process = None;
        }
        let req = match request {
            Ok(req) => req,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if process.is_none() {
            let start = crate::core::worker_command(&["--serve".into()])
                .ok_or_else(|| "缺少下载组件 WeReadWorker.exe".to_string())
                .and_then(|command| ServiceProcess::start(&workers, &command));
            match start {
                Ok(p) => process = Some(p),
                Err(reason) => {
                    finish_job(
                        &tx,
                        &waker,
                        req.id,
                        -1,
                        Some(format!("WorkerUnavailable {reason}")),
                    );
                    continue;
                }
            }
        }
        let mut response = Response::default();
        match process
            .as_mut()
            .unwrap()
            .run(&req, &mut response, &tx, &waker)
        {
            Ok(code) => finish_job(&tx, &waker, req.id, code, response.failure),
            Err(reason) => {
                process = None;
                let failure = response
                    .failure
                    .unwrap_or_else(|| format!("WorkerProtocol {reason}"));
                finish_job(&tx, &waker, req.id, -1, Some(failure));
            }
        }
    }
    if let Some(p) = process {
        let _ = p.requests.try_send(json!({"cmd":"quit"}).to_string());
        p.child.wait_for_exit(Duration::from_millis(1500));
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

/// Legacy jobs preferences must never enable concurrent chapter requests.
pub fn export_args(
    book_id: &str,
    output: &Path,
    annotation_mode: &str,
    translation_mode: &str,
    underline_marks: bool,
    _jobs: i64,
) -> Option<Vec<String>> {
    if !crate::core::is_valid_book_id(book_id) {
        return None;
    }
    let mut args: Vec<String> = vec![
        book_id.to_string(),
        "--output".into(),
        output.to_string_lossy().to_string(),
        "--jobs".into(),
        "1".into(),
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

    fn request() -> ServiceRequest {
        ServiceRequest {
            id: 7,
            cmd: "probe".into(),
            args: json!({"bookId":"123"}),
        }
    }

    fn check(
        frames: &[Value],
        modern: bool,
    ) -> Result<(i32, Option<String>, Vec<String>), &'static str> {
        let req = request();
        let mut response = Response::default();
        let mut lines = Vec::new();
        let mut result = None;
        for msg in frames {
            match response.accept(&req, msg.clone(), modern)? {
                Frame::Continue => {}
                Frame::Line(line) => lines.push(line),
                Frame::End(code) => result = Some(code),
            }
        }
        Ok((result.ok_or("未收到 end")?, response.failure, lines))
    }

    #[test]
    fn service_correlates_lines_and_terminal_events() {
        let begin = json!({"id":7,"event":"begin"});
        let line = json!({"id":7,"line":"PROBE_OK;1"});
        let done = json!({"id":7,"event":"done","bookId":"123"});
        let end = json!({"id":7,"event":"end","code":0});
        assert_eq!(
            check(&[begin.clone(), line.clone(), done, end.clone()], true).unwrap(),
            (0, None, vec!["PROBE_OK;1".into()])
        );
        let legacy = [begin, line, end];
        assert_eq!(check(&legacy, false).unwrap().0, 0);
        assert!(check(&legacy, true).is_err());
    }

    #[test]
    fn service_rejects_wrong_ids_order_and_contradictory_results() {
        let begin = json!({"id":7,"event":"begin"});
        let done = json!({"id":7,"event":"done"});
        let end = json!({"id":7,"event":"end","code":0});
        for bad in [
            json!({"id":8,"line":"foreign"}),
            json!({"line":"unbound"}),
            json!({"id":7,"event":"done","bookId":"456"}),
            json!({"id":7,"event":"end","code":4294967296_u64}),
            json!({"id":7,"event":"end"}),
            json!({"id":7,"event":"line"}),
            json!({"id":7,"event":"begin"}),
            json!({"id":7,"event":"unknown"}),
            json!({"id":7,"line":"a\nb"}),
        ] {
            assert!(check(&[begin.clone(), bad, done.clone(), end.clone()], true).is_err());
        }
        for bad in [
            vec![done.clone(), end.clone()],
            vec![begin.clone(), done.clone()],
            vec![begin.clone(), done.clone(), done.clone(), end.clone()],
            vec![
                begin.clone(),
                done.clone(),
                json!({"id":7,"line":"late"}),
                end.clone(),
            ],
            vec![
                begin.clone(),
                done.clone(),
                json!({"id":7,"event":"end","code":2}),
            ],
            vec![begin.clone(), json!({"id":7,"event":"error"}), end.clone()],
            vec![
                begin.clone(),
                json!({"id":7,"line":"FAILED bad"}),
                done.clone(),
                end.clone(),
            ],
            vec![begin, done, end.clone(), end],
        ] {
            assert!(check(&bad, true).is_err());
        }
    }

    #[test]
    fn service_reports_validation_and_silent_failures_once() {
        let error = json!({"id":7,"event":"error","message":"FAILED invalid"});
        let end = json!({"id":7,"event":"end","code":2});
        assert_eq!(
            check(&[error.clone(), end.clone()], true).unwrap(),
            (2, Some("invalid".into()), vec![])
        );
        let begin = json!({"id":7,"event":"begin"});
        let failed = json!({"id":7,"line":"FAILED invalid"});
        assert_eq!(
            check(&[begin.clone(), failed, error, end.clone()], true).unwrap(),
            (2, Some("invalid".into()), vec![])
        );
        let empty = json!({"id":7,"event":"error","message":" "});
        assert!(check(&[begin, empty, end.clone()], true)
            .unwrap()
            .1
            .unwrap()
            .contains('2'));
        assert!(check(&[end], false).unwrap().1.is_some());
    }

    #[test]
    fn rejects_bad_pipe_data_and_limits_unterminated_lines() {
        assert_eq!(
            read_limited_line(&mut &b"abc\n"[..], 3).unwrap().as_deref(),
            Some("abc")
        );
        assert!(read_limited_line(&mut &b"\xff\n"[..], 3).is_err());
        let mut oversized = &b"abcdefgh"[..];
        assert!(read_limited_line(&mut oversized, 3).is_err());
        assert_eq!(oversized, b"efgh");
    }

    #[test]
    fn cancelling_before_start_never_attempts_to_spawn_a_worker() {
        let workers = Workers::default();
        let cancel = Arc::new(AtomicBool::new(true));
        let command = vec!["missing-worker-must-not-run".into()];
        let result = worker(
            &workers,
            &command,
            Stdio::null(),
            Stdio::null(),
            Some(&cancel),
        );
        assert!(matches!(result, Err(e) if e.kind() == std::io::ErrorKind::Interrupted));
        let (tx, rx) = channel();
        run_command_job(42, command, tx, Arc::new(|| {}), cancel, &workers);
        assert!(matches!(
            rx.recv().unwrap(),
            Event::JobEnd { job: 42, code: -1 }
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn shutdown_does_not_block_on_process_creation_or_accept_a_late_worker() {
        let workers = Workers::default();
        let (entered, creating) = channel();
        let (unblock, blocked) = channel();
        thread::scope(|scope| {
            let group = &workers;
            let start = scope.spawn(move || {
                group.spawn(None, || {
                    entered.send(()).unwrap();
                    // Simulate a slow OS call and bound the test even on regression.
                    blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                    let mut command = Command::new(std::env::current_exe().unwrap());
                    command
                        .args(["--exact", "nonexistent-test"])
                        .stdout(Stdio::null());
                    hide_console(&mut command);
                    command.spawn()
                })
            });
            creating.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(!workers.shutdown());
            assert!(!workers.shutdown());
            unblock.send(()).unwrap();
            let result = start.join().unwrap();
            assert!(matches!(result, Err(e) if e.kind() == std::io::ErrorKind::Interrupted));
            assert!(workers.shutdown());
        });
    }

    #[test]
    #[cfg(windows)]
    fn shutdown_rechecks_busy_handles_until_the_process_exits() {
        let (backend, _events) = create_backend(Arc::new(|| {}));
        let command = [std::env::var("ComSpec").unwrap(), "/d".into(), "/q".into()];
        let child = worker(
            &backend.workers,
            &command,
            Stdio::piped(),
            Stdio::null(),
            None,
        )
        .unwrap();
        let mut busy = child.process();
        assert!(busy.try_wait().unwrap().is_none());
        assert!(!backend.poll_shutdown());
        assert!(!backend.poll_shutdown());
        drop(busy);
        backend.shutdown();
        assert!(backend.poll_shutdown());
        assert!(child.process().try_wait().unwrap().is_some());
    }

    #[test]
    #[cfg(windows)]
    fn shutdown_covers_a_live_process_before_registration() {
        let workers = Workers::default();
        let child = workers
            .spawn(Some(&AtomicBool::new(false)), || {
                let mut command = Command::new(std::env::var("ComSpec").unwrap());
                command
                    .args(["/d", "/q"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null());
                hide_console(&mut command);
                let mut started = command.spawn()?;
                assert!(started.try_wait()?.is_none());
                assert!(!workers.shutdown());
                Ok(started)
            })
            .unwrap();
        assert!(workers.shutdown());
        assert!(child.process().try_wait().unwrap().is_some());
    }

    #[test]
    #[cfg(windows)]
    fn pause_during_start_preserves_completed_output_and_exit_code() {
        let workers = Workers::default();
        let pause = AtomicBool::new(false);
        let child = workers
            .spawn(Some(&pause), || {
                let mut command = Command::new(std::env::var("ComSpec").unwrap());
                command
                    .args(["/d", "/c", "echo DONE sample"])
                    .stdout(Stdio::piped());
                hide_console(&mut command);
                let mut process = command.spawn()?;
                assert!(process.wait()?.success());
                pause.store(true, Ordering::SeqCst);
                Ok(process)
            })
            .unwrap();
        let mut line = String::new();
        child
            .process()
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "DONE sample");
        assert_eq!(child.wait_for_job(&pause, &AtomicBool::new(false)), 0);
        assert!(workers.shutdown());
    }

    #[test]
    #[cfg(windows)]
    fn dropping_the_backend_reaps_only_its_workers_and_rejects_late_starts() {
        let (backend, _events) = create_backend(Arc::new(|| {}));
        let workers = backend.workers.clone();
        let command = [std::env::var("ComSpec").unwrap(), "/d".into(), "/q".into()];
        let start = |group: &Workers| worker(group, &command, Stdio::piped(), Stdio::null(), None);
        // The shells wait for input on pipes we keep open until the end of the test.
        let other = start(&Workers::default()).unwrap();
        let a = start(&workers).unwrap();
        let b = start(&workers).unwrap();
        assert!(!a.wait_for_exit(Duration::ZERO));
        assert!(a.process().try_wait().unwrap().is_none());
        assert!(b.process().try_wait().unwrap().is_none());
        drop(backend);
        assert!(a.process().try_wait().unwrap().is_some());
        assert!(b.process().try_wait().unwrap().is_some());
        assert!(other.process().try_wait().unwrap().is_none());
        assert!(matches!(start(&workers), Err(e) if e.kind() == std::io::ErrorKind::Interrupted));
    }

    #[test]
    #[cfg(windows)]
    fn pause_after_worker_exit_preserves_success_and_failure_codes() {
        for code in [0, 7] {
            let command = [
                std::env::var("ComSpec").unwrap(),
                "/d".into(),
                "/c".into(),
                "exit".into(),
                code.to_string(),
            ];
            let child = worker(
                &Workers::default(),
                &command,
                Stdio::null(),
                Stdio::null(),
                None,
            )
            .unwrap();
            // Synchronize on the actual exit instead of sleeping through a polling interval.
            assert_eq!(child.process().wait().unwrap().code(), Some(code));
            let pause = AtomicBool::new(true);
            assert_eq!(child.wait_for_job(&pause, &AtomicBool::new(false)), code);
            assert_eq!(child.wait_for_job(&pause, &AtomicBool::new(true)), -1);
        }
    }

    #[test]
    fn dry_backend_never_starts_workers() {
        let backend = dry_backend();
        assert!(backend.is_dry());
        let args = vec!["synthetic-only".to_string()];
        assert!(backend.start_login(&args).is_none());
        backend.service_request(7, "probe", Value::Null);
        backend.spawn_job(8, args);
        assert!(backend.kills.lock().unwrap().is_empty());
    }

    #[test]
    fn export_args_follow_annotation_and_translation_modes() {
        let out = Path::new("C:/out");
        let args = export_args("123", out, "注释", "仅译文", false, 2).unwrap();
        assert_eq!(args.iter().filter(|arg| *arg == "--jobs").count(), 1);
        assert!(args.windows(2).any(|pair| pair == ["--jobs", "1"]));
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
