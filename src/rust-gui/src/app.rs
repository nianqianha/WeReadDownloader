// egui front end: talks to WeReadWorker.exe over the same stdio protocols as
// the old Tk GUI. State is owned by the UI thread; blocking work is in service.rs.
mod account;
mod demo;
mod dialogs;
mod library;
pub mod macos_shell;
mod preferences;
mod queue_dialogs;
mod tasks;
#[cfg(test)]
mod tests;
mod widgets;
mod workshop;

use crate::core::{self, BookRow};
use crate::exports::{remove_export, scan_exports, ExportKind, ExportRow};
use crate::history::{
    default_history_path, export_history_to, import_history_from, read_history, HistoryEntry,
};
use crate::local_list::LocalList;
use crate::protocol::{JobAction, JobMeta};
use crate::queue::{DownloadQueue, Next};
use crate::selection::Selection;
use crate::service::{self, Backend, Event, LoginEvent};
use crate::settings;
use crate::updater;
use chrono::Local;
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, RichText, Stroke, Vec2};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use widgets::*;

// Shared palette for the content area and navigation.
const BG: Color32 = Color32::from_rgb(0xF0, 0xF2, 0xF5);
const CARD: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
const SUNKEN: Color32 = Color32::from_rgb(0xF7, 0xF8, 0xFA);
const HAIRLINE: Color32 = Color32::from_rgb(0xE3, 0xE6, 0xEA);
const HAIRLINE_SOFT: Color32 = Color32::from_rgb(0xEE, 0xF0, 0xF3);
const QUIET_BORDER: Color32 = Color32::from_rgb(0xD5, 0xD9, 0xDF);
const INK: Color32 = Color32::from_rgb(0x1F, 0x29, 0x37);
const MUTED: Color32 = Color32::from_rgb(0x4B, 0x55, 0x63);
const FAINT: Color32 = Color32::from_rgb(0x5C, 0x69, 0x79);
const ACCENT: Color32 = Color32::from_rgb(0x2D, 0x6A, 0x4F);
const ACCENT_HOVER: Color32 = Color32::from_rgb(0x25, 0x60, 0x48);
const ACCENT_TINT: Color32 = Color32::from_rgb(0xEA, 0xF3, 0xEE);
const SKY: Color32 = ACCENT;
const SKY_TINT: Color32 = ACCENT_TINT;
const SKY_SOFT: Color32 = HAIRLINE;
const RED: Color32 = Color32::from_rgb(0xC0, 0x39, 0x2F);
const RED_TINT: Color32 = Color32::from_rgb(0xFD, 0xEA, 0xEC);
const AMBER: Color32 = Color32::from_rgb(0x90, 0x59, 0x13);
const AMBER_TINT: Color32 = Color32::from_rgb(0xFD, 0xF5, 0xE6);
const SIDE_BG: Color32 = Color32::from_rgb(0x26, 0x31, 0x3F);
const SIDE_ACTIVE: Color32 = Color32::from_rgb(0x2C, 0x4A, 0x40);
const SIDE_HOVER: Color32 = Color32::from_rgb(0x2E, 0x3A, 0x49);
const SIDE_TXT: Color32 = Color32::from_rgb(0xC2, 0xCB, 0xD6);
const SIDE_SEP: Color32 = Color32::from_rgb(0x38, 0x45, 0x55);
const SIDE_LABEL: Color32 = Color32::from_rgb(0xAD, 0xBD, 0xCE);
const SIDE_ICON_ON: Color32 = Color32::from_rgb(0x4A, 0x9E, 0x77);

const RESULTS_PER_PAGE: usize = 6;
const AUTH_RECHECK_INTERVAL: Duration = Duration::from_secs(300);
const AUTH_RECHECK_BUSY_DELAY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Workshop,
    Shelf,
    Downloads,
    RunLog,
    Storage,
    Settings,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Workshop => "下载工坊",
            Page::Shelf => "我的书架",
            Page::Downloads => "下载记录",
            Page::RunLog => "运行记录",
            Page::Storage => "存储占用",
            Page::Settings => "设置",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BookState {
    Checking,
    Deferred,
    Unknown,
    Missing,
    Partial,
    Done,
}

impl BookState {
    fn detail_label(self) -> &'static str {
        match self {
            BookState::Checking => "正在检查本机文件…",
            BookState::Deferred => "下载结束后更新本机状态",
            BookState::Unknown => "无法读取本机文件",
            BookState::Missing => "未下载",
            BookState::Partial => "部分下载",
            BookState::Done => "已下载",
        }
    }
    fn download_label(self) -> &'static str {
        match self {
            BookState::Checking | BookState::Deferred | BookState::Unknown => "下载",
            BookState::Missing => "立即下载",
            BookState::Partial => "继续下载",
            BookState::Done => "重新下载",
        }
    }
    fn short_download_label(self) -> &'static str {
        match self {
            BookState::Missing | BookState::Checking | BookState::Deferred | BookState::Unknown => {
                "下载"
            }
            BookState::Partial => "继续",
            BookState::Done => "重新下载",
        }
    }
}

enum SearchState {
    Idle,
    Searching,
    Finished,
    Failed(String),
}

enum Modal {
    None,
    Login,
    Queue,
    ConfirmClearQueue,
    QueueFailed { message: String },
    Notice { title: String, message: String },
    OutputDir,
    History { export: bool },
    DeleteExports { rows: Vec<ExportRow> },
    DeleteThoughts { row: ExportRow },
    Logout,
    Update { release: updater::Release },
}

enum ExitWait {
    Idle,
    Workers(Instant),
    SlowWorkers,
    Events(Instant),
}

pub struct App {
    backend: Backend,
    rx: Receiver<Event>,
    exit_wait: ExitWait,
    page: Page,
    status: String,
    auth_text: String,
    auth_ok: bool,
    silent_auth_pending: bool,
    auth_recheck_at: Instant,

    focus_search: bool,
    search_query: String,
    results: Vec<BookRow>,
    search_state: SearchState,
    page_index: usize,
    selection: Selection,

    covers: HashMap<String, egui::TextureHandle>,
    cover_requested: HashSet<String>,
    cover_order: VecDeque<String>,

    checked: HashSet<String>,
    queue: DownloadQueue,
    retry_book: Option<BookRow>,

    next_job: u64,
    jobs: HashMap<u64, JobMeta>,
    current_export_job: Option<u64>,
    pending_export: Option<Vec<String>>,
    progress: f32,
    prefs: Map<String, Value>,
    annotation_mode: String,
    translation_mode: String,
    underline_marks: bool,
    open_when_done: bool,
    show_star_card: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    close_to_tray: bool,

    run_log: Vec<String>,

    shelf_rows: Vec<BookRow>,
    shelf_loading: bool,
    shelf_loaded: bool,

    creds_ok: bool,
    has_api_key: bool,
    has_session: bool,
    account_name: String,
    creds_api_input: String,
    creds_skey_input: String,

    exports: LocalList<ExportRow>,
    output_dir: PathBuf,
    output_dir_input: String,
    output_dir_error: String,
    history: LocalList<HistoryEntry>,
    history_page: usize,
    history_path_input: String,
    history_error: String,

    modal: Modal,
    login_qr: Option<egui::TextureHandle>,
    login_status: String,
    login_otp_needed: bool,
    login_otp: String,
    login_handle: Option<service::LoginHandle>,
    login_manual: bool,
    focus_login_input: bool,
    login_manual_status: String,

    update_latest: Option<updater::Release>,
    update_checking: bool,
    update_downloading: bool,

    #[cfg(windows)]
    tray: Option<crate::windows_tray::WindowsTray>,
    #[cfg(windows)]
    tray_retry_at: Option<Instant>,
    #[cfg(windows)]
    tray_state: crate::windows_tray::TrayState,
    #[cfg(target_os = "macos")]
    macos_shell: Option<macos_shell::MacShell>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        setup_visuals(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let waker: service::Waker = Arc::new(move || ctx.request_repaint());
        let (backend, rx) = service::create_backend(waker);
        let prefs = core::load_ui_prefs();
        let output_dir = core::output_dir_from_prefs(&prefs);
        let annotation_mode = match prefs.get("annotation_mode").and_then(|v| v.as_str()) {
            Some(v) if ["注释和想法", "注释", "想法", "纯正文"].contains(&v) => {
                v.to_string()
            }
            _ => "注释和想法".to_string(),
        };
        let translation_mode = match prefs.get("translation_mode").and_then(|v| v.as_str()) {
            Some(v) if ["双语", "仅译文", "仅原文"].contains(&v) => v.to_string(),
            _ => "双语".to_string(),
        };
        let underline_marks = prefs
            .get("underline_marks")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let open_when_done = prefs
            .get("open_output_when_done")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let show_star_card = prefs
            .get("show_star_card")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let close_to_tray = prefs
            .get("close_to_tray")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let mut app = App {
            backend,
            rx,
            exit_wait: ExitWait::Idle,
            page: Page::Workshop,
            status: "准备好了，先检查一下登录状态。".to_string(),
            auth_text: "尚未检查".to_string(),
            auth_ok: false,
            silent_auth_pending: false,
            auth_recheck_at: Instant::now() + AUTH_RECHECK_INTERVAL,
            focus_search: true,
            search_query: String::new(),
            results: Vec::new(),
            search_state: SearchState::Idle,
            page_index: 0,
            selection: Selection::default(),
            covers: HashMap::new(),
            cover_requested: HashSet::new(),
            cover_order: VecDeque::new(),
            checked: HashSet::new(),
            queue: DownloadQueue::default(),
            retry_book: None,
            next_job: 1,
            jobs: HashMap::new(),
            current_export_job: None,
            pending_export: None,
            progress: 0.0,
            prefs,
            annotation_mode,
            translation_mode,
            underline_marks,
            open_when_done,
            show_star_card,
            close_to_tray,
            run_log: Vec::new(),
            shelf_rows: Vec::new(),
            shelf_loading: false,
            shelf_loaded: false,
            creds_ok: false,
            has_api_key: false,
            has_session: false,
            account_name: String::new(),
            creds_api_input: String::new(),
            creds_skey_input: String::new(),

            exports: LocalList::new(),
            output_dir,
            output_dir_input: String::new(),
            output_dir_error: String::new(),
            history: LocalList::new(),
            history_page: 0,
            history_path_input: String::new(),
            history_error: String::new(),
            modal: Modal::None,
            login_qr: None,
            login_status: String::new(),
            login_otp_needed: false,
            login_otp: String::new(),
            login_handle: None,
            login_manual: false,
            focus_login_input: false,
            login_manual_status: String::new(),
            update_latest: None,
            update_checking: false,
            update_downloading: false,
            #[cfg(windows)]
            tray: None,
            #[cfg(windows)]
            tray_retry_at: None,
            #[cfg(windows)]
            tray_state: crate::windows_tray::TrayState::new(),

            #[cfg(target_os = "macos")]
            macos_shell: macos_shell::MacShell::new(cc.egui_ctx.clone()),
        };
        app.refresh_credentials();
        if app.creds_ok {
            app.silent_auth_pending = true;
            app.auth_text = "检查中…".to_string();
            app.start_service(JobAction::Auth, "auth", serde_json::json!({}), "", "");
        }
        // 与旧版一致：启动后静默查一次更新，有新版且不忙时弹提示。
        app.backend.check_update(true);
        #[cfg(windows)]
        if !app.backend.is_dry() {
            app.ensure_tray(&cc.egui_ctx);
        }
        app
    }

    /// 创建托盘图标；首帧或 Explorer 尚未就绪时失败则稍后重试。
    #[cfg(windows)]
    fn ensure_tray(&mut self, ctx: &egui::Context) {
        if self.tray.is_some() || self.backend.is_dry() {
            return;
        }
        if self.tray_retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        match crate::windows_tray::WindowsTray::new(ctx) {
            Some(tray) => {
                self.tray = Some(tray);
                self.tray_retry_at = None;
            }
            None => {
                self.tray_retry_at = Some(Instant::now() + Duration::from_secs(10));
                ctx.request_repaint_after(Duration::from_secs(10));
            }
        }
    }

    // ------------------------------------------------------------ helpers

    fn alloc_job(&mut self, action: JobAction, book_id: &str, title: &str) -> u64 {
        let id = self.next_job;
        self.next_job += 1;
        self.jobs.insert(id, JobMeta::new(action, book_id, title));
        id
    }

    fn persist_line(&self, job: u64, line: &str) {
        let id = self
            .jobs
            .get(&job)
            .filter(|meta| meta.action == JobAction::Export)
            .map(|meta| meta.book_id.as_str());
        let _ = self.write_log(id, line);
    }

    fn write_log(&self, book_id: Option<&str>, line: &str) -> std::io::Result<()> {
        if self.backend.is_dry() {
            return Ok(());
        }
        let prefix = book_id
            .filter(|id| !id.is_empty())
            .map(|id| format!("desktop-{}.log", safe_id(id)))
            .unwrap_or_else(|| "desktop-general.log".to_string());
        let dir = core::log_dir();
        let path = dir.join(prefix);
        weread_export_layout::access::prepare_output(&dir)?;
        let mut options = fs::OpenOptions::new();
        options.append(true);
        let new = match fs::symlink_metadata(&path) {
            Ok(meta)
                if meta.is_file()
                    && weread_export_layout::plain(&meta)
                    && weread_export_layout::single_link(&path).unwrap_or(false) =>
            {
                false
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => return Err(e),
            Ok(_) => return Err(std::io::Error::other("日志文件不是独立的普通文件")),
        };
        use std::io::Write;
        let mut fh = options.create_new(new).open(&path)?;
        if new {
            if let Err(error) = weread_export_layout::access::restrict_access(&path, false) {
                drop(fh);
                let _ = fs::remove_file(&path);
                return Err(error);
            }
        }
        writeln!(fh, "{}", core::redact_secrets(line))
    }

    fn append_run_log(&mut self, job: u64, line: &str) {
        let _ = job;
        let text = plain_run_line(line);
        if text.is_empty() {
            return;
        }
        let stamp = Local::now().format("%H:%M:%S");
        self.run_log.push(format!("[{stamp}] {text}"));
        if self.run_log.len() > 200 {
            let excess = self.run_log.len() - 200;
            self.run_log.drain(0..excess);
        }
    }

    // A previous account's delayed service reply must not repopulate this view.
    fn invalidate_account_view(&mut self) {
        self.jobs.retain(|_, job| {
            !matches!(
                job.action,
                JobAction::Auth | JobAction::Shelf | JobAction::Search | JobAction::BookInfo
            )
        });
        self.silent_auth_pending = false;
        self.auth_ok = false;
        self.auth_text = "尚未检查".into();
        self.shelf_rows.clear();
        self.shelf_loading = false;
        self.shelf_loaded = false;
        self.selection = Selection::default();
        self.checked.clear();
        self.results.clear();
        self.search_state = SearchState::Idle;
        self.retry_book = None;
        self.queue = DownloadQueue::default();
        self.covers.clear();
        self.cover_requested.clear();
        self.cover_order.clear();
    }

    fn refresh_credentials(&mut self) {
        self.invalidate_account_view();
        let snapshot = settings::credential_snapshot();
        self.creds_ok = snapshot.creds_ok;
        self.has_api_key = snapshot.has_api_key;
        self.has_session = snapshot.has_session;
        self.account_name = snapshot.account_name;
        if !snapshot.error.is_empty() {
            self.set_status(format!("读取本机登录凭证失败：{}", snapshot.error));
        }
        // Do not copy the stored api_key into UI state on every refresh.
    }

    fn files_busy(&self) -> bool {
        self.update_downloading
            || self.queue.running()
            || self.jobs.values().any(|j| {
                matches!(
                    j.action,
                    JobAction::Export | JobAction::Probe | JobAction::Verify
                )
            })
    }

    fn change_output_dir(&mut self, path: PathBuf) {
        if self.output_dir == path {
            self.exports.invalidate();
            return;
        }
        self.output_dir = path;
        self.exports.change_source();
    }

    fn start_local_reads(&mut self, ctx: &egui::Context) {
        if self.backend.is_dry() {
            return;
        }
        // Scans and the Worker can both acquire the same checkpoint lock.
        let need_exports = matches!(self.page, Page::Shelf | Page::Storage)
            || (self.page == Page::Workshop && self.selection.book.is_some());
        if need_exports && self.current_export_job.is_none() && self.exports.pending() {
            let root = self.output_dir.clone();
            self.exports
                .start(ctx, move |cancel| scan_exports(&root, cancel));
        }
        if self.page == Page::Downloads {
            self.history.start(ctx, read_history);
        }
    }

    fn book_state(&self, book_id: &str) -> BookState {
        if book_id.is_empty() {
            return BookState::Missing;
        }
        if self.exports.error.is_some() {
            return BookState::Unknown;
        }
        if self.exports.pending() {
            return if self.current_export_job.is_some() {
                BookState::Deferred
            } else {
                BookState::Checking
            };
        }
        let mut partial = false;
        for row in &self.exports.rows {
            if row.book_id == book_id {
                if row.kind == ExportKind::Done {
                    return BookState::Done;
                }
                partial |= row.kind == ExportKind::Partial;
            }
        }
        if partial {
            BookState::Partial
        } else {
            BookState::Missing
        }
    }

    fn update_pref(&mut self, key: &str, value: Option<Value>) -> Result<(), String> {
        if self.prefs.get(key) == value.as_ref() {
            return Ok(());
        }
        let mut next = self.prefs.clone();
        if let Some(value) = value {
            next.insert(key.to_owned(), value);
        } else {
            next.remove(key);
        }
        if !self.backend.is_dry() {
            core::save_ui_prefs_to(&core::prefs_path(), &next)
                .map_err(|e| format!("设置未保存，已保留原值。{e}"))?;
        }
        self.prefs = next;
        Ok(())
    }

    fn save_pref(&mut self, key: &str, value: Value) -> bool {
        match self.update_pref(key, Some(value)) {
            Ok(()) => true,
            Err(e) => {
                self.set_status(&e);
                self.modal = Modal::Notice {
                    title: "设置未保存".into(),
                    message: e,
                };
                false
            }
        }
    }

    fn set_status(&mut self, text: impl Into<String>) {
        let raw = text.into();
        self.status = clean_worker_text(&raw, 2000);
    }

    fn start_service(
        &mut self,
        action: JobAction,
        cmd: &str,
        args: Value,
        book_id: &str,
        title: &str,
    ) -> u64 {
        let id = self.alloc_job(action, book_id, title);
        self.backend.service_request(id, cmd, args);
        id
    }

    fn check_auth(&mut self) {
        if self.jobs.values().any(|j| j.action == JobAction::Auth) {
            return;
        }
        self.auth_text = "检查中…".to_string();
        self.set_status("正在检查登录状态…");
        self.start_service(JobAction::Auth, "auth", serde_json::json!({}), "", "");
    }

    fn maybe_periodic_auth_check(&mut self, ctx: &egui::Context) {
        if !self.creds_ok || matches!(self.modal, Modal::Login | Modal::Logout) {
            return;
        }
        let now = Instant::now();
        if self.jobs.values().any(|j| j.action == JobAction::Auth) {
            ctx.request_repaint_after(AUTH_RECHECK_INTERVAL);
            return;
        }
        if now >= self.auth_recheck_at {
            if self.queue.running() || self.current_export_job.is_some() {
                self.auth_recheck_at = now + AUTH_RECHECK_BUSY_DELAY;
            } else {
                self.silent_auth_pending = true;
                self.auth_text = "检查中…".to_string();
                self.start_service(JobAction::Auth, "auth", serde_json::json!({}), "", "");
                self.auth_recheck_at = now + AUTH_RECHECK_INTERVAL;
            }
        }
        let wait = self
            .auth_recheck_at
            .saturating_duration_since(Instant::now())
            .max(Duration::from_secs(1));
        ctx.request_repaint_after(wait);
    }

    fn job_command(&self, args: &[String]) -> Option<Vec<String>> {
        if self.backend.is_dry() {
            Some(args.to_vec())
        } else {
            core::worker_command(args)
        }
    }

    fn start_search(&mut self) {
        if !self.creds_ok {
            self.set_status("请先扫码登录或填写凭证，再搜索书籍。");
            return;
        }
        let keyword = self.search_query.trim().to_string();
        if keyword.is_empty() {
            self.set_status("请先在搜索框输入书名或关键词。");
            return;
        }
        if self.jobs.values().any(|j| j.action == JobAction::Search) {
            self.set_status("正在搜索，请稍候。");
            return;
        }
        self.results.clear();
        self.selection = Selection::default();
        self.checked.clear();
        self.page_index = 0;
        self.search_state = SearchState::Searching;
        self.page = Page::Workshop;
        self.set_status("正在搜索。稍等片刻，结果会出现在左侧。");
        self.start_service(
            JobAction::Search,
            "search",
            serde_json::json!({"keyword": keyword}),
            "",
            "",
        );
    }

    fn request_cover(&mut self, row: &BookRow) {
        let url = row.cover.trim().to_string();
        if url.is_empty()
            || self.cover_requested.contains(&row.book_id)
            || !service::is_allowed_cover_url(&url)
        {
            return;
        }
        self.cover_requested.insert(row.book_id.clone());
        self.backend.fetch_cover(row.book_id.clone(), url);
    }

    fn start_shelf(&mut self) {
        if self.shelf_loading || !self.creds_ok {
            return;
        }
        self.shelf_loading = true;
        self.set_status("正在加载书架…");
        self.start_service(JobAction::Shelf, "shelf", serde_json::json!({}), "", "");
    }

    fn start_verify_exports(&mut self, ctx: &egui::Context) {
        // The Worker enumerates the current directory and reports empty results too.
        if self.files_busy() {
            self.set_status("当前有任务正在运行，请等待它结束。");
            return;
        }
        let args = vec![
            "--verify-exports".to_string(),
            self.output_dir.to_string_lossy().to_string(),
        ];
        let Some(command) = self.job_command(&args) else {
            self.set_status("下载组件未找到：WeReadWorker.exe");
            return;
        };
        let job = self.alloc_job(JobAction::Verify, "", "EPUB 校验");
        self.set_status("正在校验已导出 EPUB…");
        self.backend.spawn_job(job, command);
        ctx.request_repaint();
    }

    // ------------------------------------------------------------ event loop

    fn drain_events(&mut self, ctx: &egui::Context) {
        let events: Vec<Event> = self.rx.try_iter().collect();
        for ev in events {
            self.handle_event(ev, ctx);
        }
    }

    fn handle_event(&mut self, ev: Event, ctx: &egui::Context) {
        if self.exiting() {
            // An update can request an exit halfway through a batch. Only the
            // active export may finish. Skip per-line log writes and other jobs.
            match ev {
                Event::JobLine { job, line } if Some(job) == self.current_export_job => {
                    self.handle_line(job, &line);
                }
                Event::JobEnd { job, code } if Some(job) == self.current_export_job => {
                    self.handle_job_end(job, code, ctx);
                }
                _ => {}
            }
            return;
        }
        match ev {
            Event::JobStarted { .. } => {}
            Event::JobLine { job, line } => {
                let Some(action) = self.jobs.get(&job).map(|meta| meta.action) else {
                    return;
                };
                // Record a structured success only after the process and its artifact agree.
                let suppressed = line.starts_with("LOGIN_")
                    || line.starts_with("[SERVICE]")
                    || line.trim_start().starts_with("DONE ")
                    || is_bulk_protocol_line(action, &line);
                if !suppressed {
                    self.persist_line(job, &line);
                    self.append_run_log(job, &line);
                }
                self.handle_line(job, &line);
            }
            Event::JobEnd { job, code } => {
                self.handle_job_end(job, code, ctx);
            }
            Event::Login { session, event } => {
                if self
                    .login_handle
                    .as_ref()
                    .is_some_and(|handle| handle.session_id() == session)
                {
                    self.handle_login_event(event, ctx);
                }
            }
            Event::Cover { book_id, bytes } => {
                if let Some(bytes) = bytes {
                    if let Some(img) =
                        decode_image_limited(&bytes, COVER_DECODE_MAX_SIDE, COVER_DECODE_MAX_ALLOC)
                    {
                        let rgba = img.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                        let tex = ctx.load_texture(
                            format!("cover-{book_id}"),
                            color,
                            egui::TextureOptions::LINEAR,
                        );
                        if !self.covers.contains_key(&book_id) {
                            self.cover_order.push_back(book_id.clone());
                        }
                        self.covers.insert(book_id.clone(), tex);
                        evict_cover_entries(
                            &mut self.covers,
                            &mut self.cover_requested,
                            &mut self.cover_order,
                            MAX_COVER_CACHE,
                            &book_id,
                        );
                    }
                }
            }
            Event::UpdateChecked { latest, silent } => {
                self.update_checking = false;
                self.update_latest = latest.clone();
                if self.files_busy() || !matches!(self.modal, Modal::None) {
                    if !silent {
                        self.set_status("已结束更新检查。请空闲时在设置页重新检查。");
                    }
                    return;
                }
                if silent {
                    // 与旧版一致：启动静默检查发现新版时，不忙且没有别的弹窗才提示。
                    if let Some(rel) = latest {
                        if updater::is_newer(env!("CARGO_PKG_VERSION"), &rel.version) {
                            self.set_status(format!(
                                "发现新版本 v{}，可在设置页更新。",
                                rel.version
                            ));
                            self.modal = Modal::Update { release: rel };
                        }
                    }
                } else {
                    match latest {
                        None => {
                            self.modal = Modal::Notice {
                                title: "检查更新".into(),
                                message: "没有找到可用更新（或网络暂时不可用）。".into(),
                            };
                        }
                        Some(rel) => {
                            if updater::is_newer(env!("CARGO_PKG_VERSION"), &rel.version) {
                                self.modal = Modal::Update { release: rel };
                            } else {
                                self.modal = Modal::Notice {
                                    title: "检查更新".into(),
                                    message: format!(
                                        "当前已是最新版本（v{}）。",
                                        env!("CARGO_PKG_VERSION")
                                    ),
                                };
                            }
                        }
                    }
                }
            }
            Event::SetupDownloaded {
                path,
                version,
                sha256,
            } => {
                self.update_downloading = false;
                match path {
                    Some(p) => {
                        self.set_status(format!("已下载 v{version} 安装包，正在启动安装程序…"));
                        if updater::apply_update(&p, &sha256) {
                            self.request_exit(ctx);
                        } else {
                            self.modal = Modal::Notice {
                                title: "更新失败".into(),
                                message: format!(
                                    "无法启动安装程序：{}\n\n可手动运行该文件完成更新。",
                                    p.display()
                                ),
                            };
                        }
                    }
                    None => {
                        self.modal = Modal::Notice {
                            title: "更新失败".into(),
                            message: "安装包下载失败，请稍后重试。".into(),
                        };
                    }
                }
            }
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        paint_side_gradient(ui);
        ui.add_space(14.0);
        ui.add_space(1.0);
        ui.add_space(10.0);

        let groups: [(&str, &[Page]); 2] = [
            (
                "工作区",
                &[
                    Page::Workshop,
                    Page::Shelf,
                    Page::Downloads,
                    Page::RunLog,
                    Page::Storage,
                ],
            ),
            ("系统", &[Page::Settings]),
        ];
        for (gi, (group_name, pages)) in groups.iter().enumerate() {
            if gi > 0 {
                ui.add_space(10.0);
                ui.add_space(1.0);
                ui.add_space(10.0);
            }
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(
                    RichText::new(*group_name)
                        .color(SIDE_LABEL)
                        .size(10.0)
                        .extra_letter_spacing(1.0),
                );
            });
            ui.add_space(4.0);
            for page in pages.iter().copied() {
                let active = self.page == page;
                let row_w = ui.available_width();
                let row_rect = egui::Rect::from_min_size(ui.cursor().min, Vec2::new(row_w, 40.0));
                let hovered = ui.rect_contains_pointer(row_rect);
                let fill = if active {
                    SIDE_ACTIVE
                } else if hovered {
                    SIDE_HOVER
                } else {
                    Color32::TRANSPARENT
                };
                ui.painter().rect_filled(row_rect, 9.0, fill);
                let resp = ui
                    .allocate_ui_with_layout(
                        Vec2::new(row_w, 40.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add_space(12.0);
                            draw_nav_icon(ui, page, active);
                            ui.add_space(10.0);
                            let text = RichText::new(page.title())
                                .color(if active { Color32::WHITE } else { SIDE_TXT })
                                .size(13.0);
                            let text = if active { text.strong() } else { text };
                            ui.add(egui::Label::new(text).selectable(false));
                        },
                    )
                    .response;
                let full = ui.interact(
                    row_rect,
                    ui.scope_id().with(("nav", page as usize)),
                    egui::Sense::click(),
                );
                full.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::Button,
                        ui.is_enabled(),
                        active,
                        page.title(),
                    )
                });
                if full.has_focus() {
                    ui.painter().rect_stroke(
                        row_rect,
                        8.0,
                        Stroke::new(1.5, SIDE_TXT),
                        egui::StrokeKind::Inside,
                    );
                }
                if full.clicked() || resp.clicked() {
                    self.switch_page(page);
                }
                ui.add_space(1.0);
            }
        }

        // Star 卡片固定在侧栏底部（默认打开；设置里可关闭）。
        if self.show_star_card && ui.available_height() >= STAR_CARD_BLOCK_H + 10.0 {
            place_star_card(ui);
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            self.switch_page(Page::Workshop);
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::J)) {
            self.open_queue_modal();
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F5))
            && !self.backend.is_dry()
        {
            self.exports.invalidate();
            self.history.invalidate();
            if self.page == Page::Shelf && self.creds_ok {
                self.start_shelf();
            }
        }
    }

    fn switch_page(&mut self, page: Page) {
        self.page = page;
        self.focus_search = page == Page::Workshop;
        if !self.backend.is_dry() {
            match page {
                Page::Downloads => self.history.refresh_if_stale(),
                Page::Shelf | Page::Storage | Page::Workshop => self.exports.refresh_if_stale(),
                _ => {}
            }
        }
        if page == Page::Shelf && self.creds_ok && !self.shelf_loaded && !self.shelf_loading {
            self.start_shelf();
        }
    }

    /// macOS：处理菜单栏/Dock 事件、关闭按钮隐藏与 Dock 图标明暗切换。
    /// 只在 `logic` 调用：窗口隐藏时 eframe 仍会周期性调用它。
    #[cfg(target_os = "macos")]
    fn poll_macos_shell(&mut self, ctx: &egui::Context) {
        let mut open_dir = false;
        let mut open_releases = false;
        let minimized = ctx.input(|input| input.viewport().minimized == Some(true));
        let mut restore_window = false;
        if let Some(shell) = self.macos_shell.as_mut() {
            let hidden = shell.state().hidden();
            for command in shell.drain_commands() {
                match command {
                    macos_shell::ShellCommand::OpenDownloadDir => open_dir = true,
                    macos_shell::ShellCommand::OpenReleases => open_releases = true,
                    other => {
                        let resolved = macos_shell::resolve_command(other, hidden, minimized);
                        shell.state_mut().apply(resolved);
                        if matches!(
                            resolved,
                            macos_shell::ShellCommand::ShowWindow
                                | macos_shell::ShellCommand::ToggleWindow
                        ) && !shell.state().hidden()
                        {
                            restore_window = true;
                        }
                    }
                }
            }
            let close_requested = ctx.input(|input| input.viewport().close_requested());
            if close_requested && shell.state_mut().on_close_requested() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            {
                let state = shell.state_mut();
                if let Some(visible) = state.take_visibility_command() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(visible));
                    if visible {
                        restore_window = true;
                    }
                    ctx.request_repaint();
                }
                if state.take_close_command() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    ctx.request_repaint();
                }
            }
            if restore_window {
                // winit 的 Visible(true)/Focus 不会把已最小化的窗口从 Dock 还原。
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            }
            shell.poll(ctx);
        }
        if open_dir {
            reveal_dir(&self.output_dir);
        }
        if open_releases {
            open_url(updater::releases_page_url());
        }
    }

    /// 无界面也能推进的后台工作：轮询本机扫描、下载事件和队列续跑。
    /// 窗口隐藏或最小化到托盘时 eframe 只调用 `logic`，必须在这里维持下载队列。
    fn tick(&mut self, ctx: &egui::Context) {
        if self.exiting() {
            self.finish_on_exit(ctx, self.backend.poll_shutdown());
            return;
        }
        self.exports.poll();
        self.try_start_export(ctx);
        self.history.poll();
        self.drain_events(ctx);
        if !self.exiting() {
            self.maybe_periodic_auth_check(ctx);
            self.start_local_reads(ctx);
        }
    }

    fn finish_on_exit(&mut self, ctx: &egui::Context, stopped: bool) {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        // A process can exit before its reader threads send the final lines.
        // Keep pumping frames without blocking the UI or starting another job.
        self.drain_events(ctx);
        let mut ready = stopped;
        let now = Instant::now();
        if !stopped {
            match self.exit_wait {
                ExitWait::Idle => self.exit_wait = ExitWait::Workers(now + Duration::from_secs(3)),
                ExitWait::Workers(deadline) if now >= deadline => {
                    // A delayed shutdown must not leave an invisible, unresponsive tray icon.
                    self.exit_wait = ExitWait::SlowWorkers;
                    #[cfg(windows)]
                    self.tray_state.note_window_shown();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                }
                _ => {}
            }
        } else if let Some(job) = self
            .current_export_job
            .filter(|_| self.pending_export.is_none())
        {
            match self.exit_wait {
                ExitWait::Events(deadline) if now >= deadline => {
                    // DONE without a matching exit code cannot prove success.
                    self.handle_job_end(job, -1, ctx);
                }
                ExitWait::Events(_) => ready = false,
                _ => {
                    self.exit_wait = ExitWait::Events(now + Duration::from_secs(2));
                    ready = false;
                }
            }
        }
        if !ready {
            if close_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            let delay = if matches!(self.exit_wait, ExitWait::SlowWorkers) {
                250
            } else {
                30
            };
            ctx.request_repaint_after(Duration::from_millis(delay));
        } else if !close_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
    }

    /// 渲染一帧界面。eframe 主程序与离屏截图工具共用这条路径，保证截图与正式界面一致。
    pub fn paint(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let modal_open = !matches!(self.modal, Modal::None);
        if !modal_open {
            self.shortcuts(&ctx);
        }
        let modal_open = !matches!(self.modal, Modal::None);
        let compact = ui.available_width() < 1100.0;
        let margin = if compact { 14 } else { 20 };
        let sidebar = if compact { 158.0 } else { 186.0 };
        egui::Panel::left("sidebar")
            .exact_size(sidebar)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(SIDE_BG))
            .show(ui, |ui| {
                if modal_open {
                    ui.disable();
                }
                self.sidebar(ui)
            });
        if self.page == Page::Workshop && self.creds_ok {
            egui::Panel::bottom("workshop-footer")
                .resizable(false)
                .show_separator_line(false)
                .exact_size(if self.current_export_job.is_some() {
                    124.0
                } else {
                    112.0
                })
                .frame(
                    egui::Frame::NONE
                        .fill(BG)
                        .inner_margin(egui::Margin::symmetric(margin, 8)),
                )
                .show(ui, |ui| {
                    if modal_open {
                        ui.disable();
                    }
                    card_frame()
                        .inner_margin(egui::Margin::symmetric(14, 11))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            self.export_panel(ui, &ctx);
                        });
                });
        } else {
            egui::Panel::bottom("task-status")
                .resizable(false)
                .exact_size(42.0)
                .frame(
                    egui::Frame::NONE
                        .fill(CARD)
                        .inner_margin(egui::Margin::symmetric(margin, 7)),
                )
                .show(ui, |ui| {
                    if modal_open {
                        ui.disable();
                    }
                    ui.horizontal(|ui| {
                        let w = ui.available_width() - 146.0;
                        ui.allocate_ui_with_layout(
                            Vec2::new(w, 28.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&self.status).color(MUTED).size(12.0),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&self.status);
                            },
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if self.files_busy() || self.queue.paused() {
                                if ui.add(quiet_button("查看下载任务", 118.0, 28.0)).clicked()
                                {
                                    self.switch_page(Page::Workshop);
                                }
                            } else if ui.add(quiet_button("打开下载目录", 118.0, 28.0)).clicked()
                            {
                                reveal_in_explorer(None, &self.output_dir);
                            }
                        });
                    });
                });
        }
        egui::CentralPanel::no_frame()
            .frame(
                egui::Frame::NONE
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(margin, 12)),
            )
            .show(ui, |ui| {
                if modal_open {
                    ui.disable();
                }
                match self.page {
                    Page::Workshop => self.workshop_page(&ctx, ui),
                    Page::Shelf => self.shelf_page(&ctx, ui),
                    Page::Downloads => self.downloads_page(ui),
                    Page::RunLog => self.runlog_page(ui),
                    Page::Storage => self.storage_page(ui),
                    Page::Settings => self.settings_page(&ctx, ui),
                }
            });
        self.show_modals(&ctx);
    }

    fn exiting(&self) -> bool {
        #[cfg(windows)]
        return self.tray_state.is_quitting();
        #[cfg(not(windows))]
        false
    }

    /// 用户主动退出（托盘菜单、安装更新）：先记录退出意图再关窗，避免被关闭到托盘的拦截吞掉。
    fn request_exit(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        self.tray_state.request_exit();
        #[cfg(not(windows))]
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        // 隐藏时也要继续运行 logic，等尚在启动的 Worker 回收后再关窗。
        ctx.request_repaint();
    }

    #[cfg(windows)]
    fn sync_tray_window_state(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.tray.is_none() || !self.tray_state.is_hidden() {
            return;
        }
        if frame.winit_window().and_then(|window| window.is_visible()) == Some(true) {
            // 第二实例通过 ShowWindow 恢复窗口后同步状态，下一次托盘左键不再重复“显示”。
            self.tray_state.note_window_shown();
            // winit 缓存的可见标志仍为 false，补发一次 Visible(true) 同步缓存，否则之后隐藏窗口不生效。
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.request_repaint();
        }
    }

    #[cfg(windows)]
    fn handle_tray(&mut self, ctx: &egui::Context) {
        self.ensure_tray(ctx);
        let minimized = ctx.input(|input| input.viewport().minimized == Some(true));
        let events = self
            .tray
            .as_ref()
            .map(|tray| tray.drain())
            .unwrap_or_default();
        for event in events {
            if self.exiting() {
                break;
            }
            let Some(intent) = self.tray_state.resolve_event(event, minimized) else {
                continue;
            };
            match intent {
                crate::windows_tray::TrayIntent::ShowWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                crate::windows_tray::TrayIntent::HideWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
                crate::windows_tray::TrayIntent::OpenDownloads => {
                    reveal_in_explorer(None, &self.output_dir);
                }
                crate::windows_tray::TrayIntent::Quit => {
                    self.request_exit(ctx);
                }
            }
        }
        if ctx.input(|input| input.viewport().close_requested())
            && self
                .tray_state
                .on_close_request(self.close_to_tray && self.tray.is_some())
                == crate::windows_tray::CloseIntent::HideToTray
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if let Some(tray) = &self.tray {
            tray.set_window_state(self.tray_state.is_hidden(), minimized);
        }
    }
}

impl eframe::App for App {
    /// eframe 在窗口可见时依次调用 `logic` 和 `ui`，隐藏或最小化时只调用 `logic`。
    /// 后台工作统一放在 `logic`，避免隐藏到托盘后下载队列和事件循环停摆。
    fn logic(
        &mut self,
        ctx: &egui::Context,
        #[cfg_attr(not(windows), allow(unused_variables))] frame: &mut eframe::Frame,
    ) {
        #[cfg(target_os = "macos")]
        self.poll_macos_shell(ctx);

        #[cfg(windows)]
        {
            self.sync_tray_window_state(ctx, frame);
            self.handle_tray(ctx);
        }
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.exiting() {
            let message = if matches!(self.exit_wait, ExitWait::SlowWorkers) {
                "仍在等待下载组件停止，确认停止后将自动退出。"
            } else {
                "正在退出…"
            };
            ui.centered_and_justified(|ui| ui.label(message));
        } else {
            self.paint(ui);
        }
    }
}

// ------------------------------------------------------------ helpers

// 侧栏背景：同色系极轻渐变（顶部 #2A3644 → 中部 #27323F → 底部 #24303C，亮度差约 4%）。
// 用多条细色带叠出渐变；画在最底层，后续内容覆盖其上。
const MAX_COVER_CACHE: usize = 128;
const COVER_DECODE_MAX_SIDE: u32 = 512;
const COVER_DECODE_MAX_ALLOC: u64 = 16 * 1024 * 1024;

fn is_bulk_protocol_line(action: JobAction, line: &str) -> bool {
    match action {
        JobAction::Shelf => line.starts_with("SHELF\t"),
        JobAction::BookInfo => line.starts_with("BOOK_INFO\t"),
        JobAction::Search => line.starts_with("SEARCH_META\t") || line.contains('\t'),
        _ => false,
    }
}

fn evict_cover_entries<V>(
    covers: &mut HashMap<String, V>,
    requested: &mut HashSet<String>,
    order: &mut VecDeque<String>,
    limit: usize,
    keep: &str,
) {
    while covers.len() > limit {
        let Some(old) = order.pop_front() else {
            break;
        };
        if old == keep {
            order.push_back(old);
            break;
        }
        covers.remove(&old);
        requested.remove(&old);
    }
}

fn auth_failure_label(friendly: &str) -> &'static str {
    let component_missing = friendly.contains("缺少下载组件") || friendly.contains("WeReadWorker");
    let network_failure = friendly.contains("连接微信读书")
        || friendly.contains("安全连接失败")
        || friendly.contains("超时")
        || friendly.contains("服务暂时返回异常");
    let needs_login = !network_failure
        && (friendly.contains("登录") || friendly.contains("凭证") || friendly.contains("会话"));
    if component_missing || network_failure || !needs_login {
        "检查失败"
    } else {
        "需要登录"
    }
}

fn safe_id(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn value_as_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// ExportRow stores binary megabytes. A nonempty checkpoint must never
// appear to contain zero bytes in a destructive action.
fn format_storage(mib: f64) -> String {
    if mib == 0.0 {
        // Sum over an empty f64 iterator may return negative zero.
        "0 B".to_owned()
    } else if mib < 1.0 / 1024.0 {
        format!("{:.0} B", mib * 1_048_576.0)
    } else if mib < 1.0 {
        format!("{:.1} KiB", mib * 1024.0)
    } else if mib < 1024.0 {
        format!("{mib:.1} MiB")
    } else {
        format!("{:.2} GiB", mib / 1024.0)
    }
}

fn fmt_time(t: SystemTime) -> String {
    let dur = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(dur.as_secs() as i64, 0)
        .unwrap_or_else(chrono::Utc::now)
        .with_timezone(&Local);
    dt.format("%Y-%m-%d %H:%M").to_string()
}

fn prepare_output_dir(path: &Path) -> Result<(), String> {
    weread_export_layout::access::prepare_output(path)
        .map_err(|e| format!("无法创建或访问这个下载目录。{e}"))
}

fn contained_qr_path(path: &Path) -> Option<PathBuf> {
    let temp = fs::canonicalize(std::env::temp_dir()).ok()?;
    let real = fs::canonicalize(path).ok()?;
    if real.parent() != Some(temp.as_path()) {
        return None;
    }
    let name = real.file_name()?.to_string_lossy();
    if !name.starts_with("weread-login-") || !name.ends_with(".png") {
        return None;
    }
    let meta = fs::metadata(&real).ok()?;
    if meta.is_file() && meta.len() <= 2 * 1024 * 1024 {
        Some(real)
    } else {
        None
    }
}

fn decode_image_limited(
    bytes: &[u8],
    max_side: u32,
    max_alloc: u64,
) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    reader.decode().ok()
}

fn normalize_user_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("请填写文件路径。".into());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("路径里不能包含换行或控制字符。".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("请填写完整路径（例如 D:\\history-export.json）。".into());
    }
    Ok(path)
}

fn plain_run_line(line: &str) -> String {
    let text = line.trim();
    if text.is_empty() || text.starts_with("LOGIN_") {
        return String::new();
    }
    if let Some(rest) = text.strip_prefix("FAILED ") {
        return format!("本次操作未完成：{}", core::friendly_error(rest));
    }
    if let Some(artifact) = text.strip_prefix("DONE ") {
        if let Ok(payload) = serde_json::from_str::<Value>(artifact) {
            if let Some(title) = payload["title"].as_str() {
                return format!("下载完成：《{title}》");
            }
        }
        return format!("下载完成：{}", artifact.trim());
    }
    if let Some((a, b)) = service::parse_export_workflow_line(text) {
        return format!("正在下载第 {a}/{b} 个目录章节");
    }
    if let Some(rest) = text.strip_prefix("[RESUME]") {
        return format!("已找到本地进度：{}", rest.trim());
    }
    if text.starts_with("AUTH_OK") {
        return "登录状态正常".into();
    }
    if text.starts_with("PROBE_OK;") {
        return "首章检查通过".into();
    }
    if text.starts_with("[THROTTLE]") {
        return "微信读书触发频率限制，程序自动降速退避".into();
    }
    if text.starts_with("[IMAGE]") {
        return "部分图片无法获取，已保留正文".into();
    }
    if text.starts_with("[ANNOTATION]") {
        return "部分划线未能嵌入，已保留正文".into();
    }
    if text.starts_with("[RETRY]") {
        return "章节读取失败，程序正在重试".into();
    }
    if text.starts_with("[INCOMPLETE]") || text.starts_with("[UNRESOLVED]") {
        return "仍有章节未处理，未生成不完整 EPUB".into();
    }
    if text.starts_with("SEARCH_META") || text.starts_with("BOOK_INFO") || text.starts_with("SHELF")
    {
        return String::new();
    }
    if text.contains('\t') {
        return String::new();
    }
    if text.starts_with('[') && text.contains(']') {
        // chapter fetch progress and other technical lines: keep concise
        return text.to_string();
    }
    text.to_string()
}

fn int_of(v: &Value, key: &str) -> i64 {
    v.get(key)
        .and_then(|x| {
            x.as_i64()
                .or_else(|| x.as_f64().map(|f| f as i64))
                .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(0)
}

/// Port of desktop_app.describe_omissions: compact one-line form or full text.
pub fn describe_omissions(report: Option<&Value>, compact: bool) -> String {
    let Some(v) = report else {
        return String::new();
    };
    if !v.is_object() {
        return String::new();
    }
    let images = int_of(v, "images_dropped");
    let markers = match v.get("images_dropped_note_markers") {
        Some(x) if !x.is_null() => int_of(v, "images_dropped_note_markers"),
        _ => {
            let samples: Vec<String> = v
                .get("dropped_image_examples")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .map(|x| x.as_str().unwrap_or("").to_string())
                        .collect()
                })
                .unwrap_or_default();
            if images > 0
                && !samples.is_empty()
                && samples
                    .iter()
                    .all(|s| s.to_lowercase().contains("note.png"))
            {
                images
            } else {
                0
            }
        }
    };
    let markers = markers.min(images);
    let real_images = images - markers;
    let chapters = int_of(v, "chapters_with_dropped_images");
    let mut paragraphs: Vec<String> = Vec::new();
    let mut shorts: Vec<String> = Vec::new();
    if real_images > 0 {
        paragraphs.push(format!(
            "插图 {real_images} 张未能取回（分布在 {chapters} 章，微信读书已删除原图）。"
        ));
        shorts.push(format!("{real_images} 张插图无法取回"));
    }
    if markers > 0 {
        let location = if v
            .get("notes_in_appendix")
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
        {
            "注文已收在书末附录。"
        } else {
            "注文的可读性需在阅读器中确认。"
        };
        paragraphs.push(format!(
            "注角标图标 {markers} 处无法取回（每章一个 note.png）；{location}"
        ));
        shorts.push(format!("{markers} 处注角标图标无法取回"));
    }
    let archive_chapters = int_of(v, "chapters_with_missing_archive");
    if archive_chapters > 0 {
        paragraphs.push(format!(
            "另有 {archive_chapters} 章的插图包无法下载（微信读书接口返回错误），该章插图未收录；正文不受影响。删除该书后重新下载可再试。"
        ));
        shorts.push(format!("{archive_chapters} 章插图包无法下载"));
    }
    let failures = v
        .get("annotation_fetch_failures")
        .and_then(|x| x.as_object());
    let any_failure = failures
        .map(|m| {
            m.values().any(|x| match x {
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_i64().unwrap_or(0) > 0,
                Value::String(s) => !s.is_empty() && s != "0",
                _ => false,
            })
        })
        .unwrap_or(false);
    if any_failure {
        let count = int_of(v, "chapters_with_annotation_fetch_failures");
        let impact = if v
            .get("thoughts_requested")
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
        {
            "想法可能不完整或全部缺失"
        } else {
            "划线数据可能不完整"
        };
        let u = failures
            .and_then(|m| m.get("underlines"))
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        let r = failures
            .and_then(|m| m.get("reviews"))
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        paragraphs.push(format!(
            "{count} 章的标注请求失败（划线请求 {u} 次、想法批次 {r} 次）；{impact}，不能视为没有标注。可稍后重试。"
        ));
        shorts.push(format!("{count} 章标注获取失败（{impact}）"));
    }
    let dropped = int_of(v, "underline_ranges_dropped");
    if dropped > 0 {
        let mut unplaced = int_of(v, "chapters_with_unplaced_underlines");
        if unplaced == 0 {
            unplaced = int_of(v, "chapters_with_dropped_underlines");
        }
        paragraphs.push(format!(
            "{dropped} 条划线在原文里没有可用的位置标记，为避免标错句子已略去（涉及 {unplaced} 章）。"
        ));
        shorts.push(format!("{dropped} 条划线无法定位（{unplaced} 章）"));
    }
    if paragraphs.is_empty() {
        return String::new();
    }
    if compact {
        return format!(
            "书已下载成功（正文完整）：{}。成品见「打开下载目录」。",
            shorts.join("；")
        );
    }
    format!(
        "书已下载成功，EPUB 可直接阅读。\n\n{}\n\n正文没有受影响。成品位置：点下方「打开下载目录」。",
        paragraphs.join("\n")
    )
}

pub fn open_url(url: &str) {
    if url.chars().any(|c| c.is_control()) {
        return;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return;
    };
    let host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .unwrap_or_default();
    let allowed = matches!(parsed.scheme(), "https" | "http")
        && (host == "github.com"
            || host.ends_with(".github.com")
            || host == "weread.qq.com"
            || host.ends_with(".weread.qq.com"));
    if !allowed {
        return;
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut c_void,
                operation: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show_cmd: i32,
            ) -> isize;
        }
        let op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
        let file: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(mut child) = std::process::Command::new("/usr/bin/open").arg(url).spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).status();
    }
}

pub fn reveal_dir(path: &Path) {
    let _ = prepare_output_dir(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("explorer");
        cmd.arg(path);
        cmd.creation_flags(0x0800_0000);
        let _ = cmd.spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = prepare_output_dir(path);
        let _ = std::process::Command::new("/usr/bin/open")
            .arg(path)
            .spawn();
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

fn clean_worker_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in raw.chars() {
        if count >= max_chars {
            break;
        }
        if ch == '\n' || ch == '\r' || ch == '\t' {
            out.push(' ');
            count += 1;
        } else if !ch.is_control() {
            out.push(ch);
            count += 1;
        }
    }
    out.trim().to_string()
}

pub fn reveal_in_explorer(file: Option<&Path>, fallback_dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Some(f) = file {
            if f.is_file() {
                let mut cmd = std::process::Command::new("explorer");
                cmd.arg("/select,");
                cmd.arg(f);
                cmd.creation_flags(0x0800_0000);
                if cmd.spawn().is_ok() {
                    return;
                }
            }
            if let Some(parent) = f.parent() {
                if parent.is_dir() {
                    reveal_dir(parent);
                    return;
                }
            }
        }
        reveal_dir(fallback_dir);
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(f) = file {
            if f.is_file() {
                let mut cmd = std::process::Command::new("/usr/bin/open");
                cmd.arg("-R").arg(f);
                if cmd.spawn().is_ok() {
                    return;
                }
            }
            if let Some(parent) = f.parent() {
                if parent.is_dir() {
                    reveal_dir(parent);
                    return;
                }
            }
        }
        reveal_dir(fallback_dir);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = file;
        reveal_dir(fallback_dir);
    }
}

pub fn run() -> eframe::Result {
    let icon_bytes = include_bytes!("../assets/icon.png");
    let icon = image::load_from_memory(icon_bytes).ok().map(|img| {
        let rgba = img.to_rgba8();
        egui::IconData {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        }
    });
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(core::APP_TITLE)
        .with_inner_size([1120.0, 680.0])
        .with_min_inner_size([980.0, 580.0]);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        core::APP_TITLE,
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}
