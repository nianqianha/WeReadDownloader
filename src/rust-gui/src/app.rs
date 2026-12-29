// egui front end: talks to WeReadWorker.exe over the same stdio protocols as
// the old Tk GUI. State is owned by the UI thread; blocking work is in service.rs.
use crate::core::{self, BookRow};
use crate::service::{self, Backend, Event, LoginEvent};
use crate::settings;
use crate::updater;
use chrono::Local;
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, RichText, Stroke, Vec2};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// 原始绿白配色（用户指定的截图颜色）：冷灰白底 + 唯一森林绿主色；不再用天蓝。
const BG: Color32 = Color32::from_rgb(0xF0, 0xF2, 0xF5);
const CARD: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
const SUNKEN: Color32 = Color32::from_rgb(0xF7, 0xF8, 0xFA);
const HAIRLINE: Color32 = Color32::from_rgb(0xE3, 0xE6, 0xEA);
const HAIRLINE_SOFT: Color32 = Color32::from_rgb(0xEE, 0xF0, 0xF3);
const QUIET_BORDER: Color32 = Color32::from_rgb(0xD5, 0xD9, 0xDF);
const INK: Color32 = Color32::from_rgb(0x1F, 0x29, 0x37);
const MUTED: Color32 = Color32::from_rgb(0x4B, 0x55, 0x63);
const FAINT: Color32 = Color32::from_rgb(0x8B, 0x95, 0xA3);
const ACCENT: Color32 = Color32::from_rgb(0x2D, 0x6A, 0x4F);
const ACCENT_HOVER: Color32 = Color32::from_rgb(0x25, 0x60, 0x48);
const ACCENT_TINT: Color32 = Color32::from_rgb(0xEA, 0xF3, 0xEE);
const SKY: Color32 = ACCENT;
const SKY_TINT: Color32 = ACCENT_TINT;
const SKY_SOFT: Color32 = HAIRLINE;
const RED: Color32 = Color32::from_rgb(0xC0, 0x39, 0x2F);
const RED_TINT: Color32 = Color32::from_rgb(0xFD, 0xEA, 0xEC);
const AMBER: Color32 = Color32::from_rgb(0xB7, 0x79, 0x1F);
const AMBER_TINT: Color32 = Color32::from_rgb(0xFD, 0xF5, 0xE6);
// 侧栏 B：柔和深蓝灰，比原来的近黑 #1D2632 亮一档；选中项用低饱和绿底。
const SIDE_BG: Color32 = Color32::from_rgb(0x26, 0x31, 0x3F);
const SIDE_ACTIVE: Color32 = Color32::from_rgb(0x2C, 0x4A, 0x40);
const SIDE_HOVER: Color32 = Color32::from_rgb(0x2E, 0x3A, 0x49);
const SIDE_TXT: Color32 = Color32::from_rgb(0xC2, 0xCB, 0xD6);
const SIDE_SEP: Color32 = Color32::from_rgb(0x38, 0x45, 0x55);
const SIDE_LABEL: Color32 = Color32::from_rgb(0x87, 0x93, 0xA2);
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
    Missing,
    Partial,
    Done,
}

impl BookState {
    fn detail_label(self) -> &'static str {
        match self {
            BookState::Missing => "未下载",
            BookState::Partial => "部分下载",
            BookState::Done => "已下载",
        }
    }
    fn download_label(self) -> &'static str {
        match self {
            BookState::Missing => "立即下载",
            BookState::Partial => "继续下载",
            BookState::Done => "重新下载",
        }
    }
    fn short_download_label(self) -> &'static str {
        match self {
            BookState::Missing => "下载",
            BookState::Partial => "继续",
            BookState::Done => "重新下载",
        }
    }
}

#[derive(Clone)]
struct HistoryEntry {
    stamp: String,
    title: String,
    book_id: String,
    line: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JobAction {
    Auth,
    Search,
    BookInfo,
    Shelf,
    Probe,
    Export,
    Verify,
}

struct JobMeta {
    action: JobAction,
    book_id: String,
    title: String,
}

enum Modal {
    None,
    Login,
    Queue,
    QueueFailed { message: String },
    Notice { title: String, message: String },
    OutputDir,
    History { export: bool },
    DeleteExports { rows: Vec<ExportRow> },
    DeleteThoughts { name: String, path: PathBuf },
    Logout,
    Update { release: updater::Release },
}

#[derive(Clone)]
struct ExportRow {
    name: String,
    book_id: String,
    size_mb: f64,
    mtime: SystemTime,
    kind: String,
    path: PathBuf,
}

pub struct App {
    backend: Backend,
    rx: Receiver<Event>,
    page: Page,
    status: String,
    auth_text: String,
    auth_ok: bool,
    silent_auth_pending: bool,
    auth_recheck_at: Instant,

    search_query: String,
    results: Vec<BookRow>,
    search_done: bool,
    page_index: usize,
    selected: Option<BookRow>,
    book_info: Map<String, Value>,
    info_loaded: bool,

    covers: HashMap<String, egui::TextureHandle>,
    cover_requested: HashSet<String>,

    checked: HashSet<String>,
    queue: Vec<BookRow>,
    queue_running: bool,
    queue_paused: bool,
    queue_current: Option<BookRow>,
    queue_pause_requested: bool,
    queue_results: Vec<(String, bool, String)>,
    queue_failed: Vec<BookRow>,
    pending_export_after_probe: Option<BookRow>,
    verify_report: Vec<String>,

    next_job: u64,
    jobs: HashMap<u64, JobMeta>,
    current_export_job: Option<u64>,
    progress: f32,
    last_artifact: Option<PathBuf>,
    last_failure: bool,
    last_failure_status: Option<String>,
    last_unresolved: bool,
    omissions: Option<Value>,

    prefs: Map<String, Value>,
    annotation_mode: String,
    translation_mode: String,
    underline_marks: bool,
    open_when_done: bool,
    jobs_pref: i64,
    show_star_card: bool,

    raw_log: Vec<String>,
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
    creds_error: String,

    exports: Vec<ExportRow>,
    exports_dirty: bool,
    output_dir: PathBuf,
    output_dir_input: String,
    output_dir_error: String,
    history_path_input: String,
    history_error: String,

    modal: Modal,
    login_qr: Option<egui::TextureHandle>,
    login_status: String,
    login_otp_needed: bool,
    login_otp: String,
    login_handle: Option<service::LoginHandle>,
    login_manual: bool,
    login_manual_status: String,

    update_latest: Option<updater::Release>,
    update_checking: bool,
    update_downloading: bool,

    footer_height: f32,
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
        // 只支持排队串行：并发请求容易触发微信读书风控甚至封号，旧的 jobs 偏好不再生效。
        let jobs_pref = 1;
        let show_star_card = prefs
            .get("show_star_card")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let mut app = App {
            backend,
            rx,
            page: Page::Workshop,
            status: "准备好了，先检查一下登录状态。".to_string(),
            auth_text: "尚未检查".to_string(),
            auth_ok: false,
            silent_auth_pending: false,
            auth_recheck_at: Instant::now() + AUTH_RECHECK_INTERVAL,
            search_query: String::new(),
            results: Vec::new(),
            search_done: false,
            page_index: 0,
            selected: None,
            book_info: Map::new(),
            info_loaded: false,
            covers: HashMap::new(),
            cover_requested: HashSet::new(),
            checked: HashSet::new(),
            queue: Vec::new(),
            queue_running: false,
            queue_paused: false,
            queue_current: None,
            queue_pause_requested: false,
            queue_results: Vec::new(),
            queue_failed: Vec::new(),
            pending_export_after_probe: None,
            verify_report: Vec::new(),
            next_job: 1,
            jobs: HashMap::new(),
            current_export_job: None,
            progress: 0.0,
            last_artifact: None,
            last_failure: false,
            last_failure_status: None,
            last_unresolved: false,
            omissions: None,
            prefs,
            annotation_mode,
            translation_mode,
            underline_marks,
            open_when_done,
            jobs_pref,
            show_star_card,
            raw_log: Vec::new(),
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
            creds_error: String::new(),
            exports: Vec::new(),
            exports_dirty: true,
            output_dir,
            output_dir_input: String::new(),
            output_dir_error: String::new(),
            history_path_input: String::new(),
            history_error: String::new(),
            modal: Modal::None,
            login_qr: None,
            login_status: String::new(),
            login_otp_needed: false,
            login_otp: String::new(),
            login_handle: None,
            login_manual: false,
            login_manual_status: String::new(),
            update_latest: None,
            update_checking: false,
            update_downloading: false,
            footer_height: 280.0,
        };
        app.refresh_credentials();
        if app.creds_ok {
            app.silent_auth_pending = true;
            app.auth_text = "检查中…".to_string();
            app.start_service(JobAction::Auth, "auth", serde_json::json!({}), "", "");
        }
        // 与旧版一致：启动后静默查一次更新，有新版且不忙时弹提示。
        app.backend.check_update(true);
        app
    }

    // ------------------------------------------------------------ helpers

    fn alloc_job(&mut self, action: JobAction, book_id: &str, title: &str) -> u64 {
        let id = self.next_job;
        self.next_job += 1;
        self.jobs.insert(
            id,
            JobMeta {
                action,
                book_id: book_id.to_string(),
                title: title.to_string(),
            },
        );
        id
    }

    fn persist_line(&self, job: u64, line: &str) {
        let prefix = match self.jobs.get(&job) {
            Some(meta) if meta.action == JobAction::Export && !meta.book_id.is_empty() => {
                format!("desktop-{}.log", safe_id(&meta.book_id))
            }
            _ => "desktop-general.log".to_string(),
        };
        let dir = core::log_dir();
        let _ = fs::create_dir_all(&dir);
        if let Ok(mut fh) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(prefix))
        {
            use std::io::Write;
            let _ = writeln!(fh, "{}", core::redact_secrets(line));
        }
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

    fn refresh_credentials(&mut self) {
        let settings_path = settings::settings_path();
        self.creds_ok = settings::credentials_usable(&settings_path);
        self.has_api_key = settings::has_api_key(&settings_path);
        self.has_session = settings::has_saved_session();
        self.account_name = settings::account_name();
        // Do not copy the stored api_key into UI state on every refresh.
    }

    fn ensure_exports_loaded(&mut self) {
        if self.exports_dirty {
            self.exports = scan_exports(&self.output_dir);
            self.exports_dirty = false;
        }
    }

    fn book_state(&self, book_id: &str) -> BookState {
        if book_id.is_empty() {
            return BookState::Missing;
        }
        let mut partial = false;
        for row in &self.exports {
            if row.book_id == book_id {
                if row.kind == "done" {
                    return BookState::Done;
                }
                partial = true;
            }
        }
        if partial {
            BookState::Partial
        } else {
            BookState::Missing
        }
    }

    fn save_pref(&mut self, key: &str, value: Value) {
        if self.prefs.get(key) == Some(&value) {
            return;
        }
        self.prefs.insert(key.to_string(), value);
        core::save_ui_prefs(&self.prefs);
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
        self.last_failure = false;
        self.last_failure_status = None;
        self.set_status("正在检查登录状态…");
        self.start_service(JobAction::Auth, "auth", serde_json::json!({}), "", "");
    }

    fn maybe_periodic_auth_check(&mut self, ctx: &egui::Context) {
        if !self.creds_ok {
            return;
        }
        let now = Instant::now();
        if self.jobs.values().any(|j| j.action == JobAction::Auth) {
            ctx.request_repaint_after(AUTH_RECHECK_INTERVAL);
            return;
        }
        if now >= self.auth_recheck_at {
            if self.queue_running || self.current_export_job.is_some() {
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

    fn start_search(&mut self) {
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
        self.checked.clear();
        self.last_failure = false;
        self.last_failure_status = None;
        self.page_index = 0;
        self.search_done = false;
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

    fn selected_info(&self) -> Map<String, Value> {
        self.book_info.clone()
    }

    fn select_book(&mut self, row: BookRow) {
        if self
            .selected
            .as_ref()
            .map(|s| s.book_id == row.book_id)
            .unwrap_or(false)
            && (self.info_loaded || self.jobs.values().any(|j| j.action == JobAction::BookInfo))
        {
            self.set_status(format!("已选择《{}》。", row.title));
            return;
        }
        self.selected = Some(row.clone());
        self.book_info = Map::new();
        self.info_loaded = false;
        self.progress = 0.0;
        if let Some(existing) = self.last_failure_status.clone() {
            self.status = existing;
        } else {
            self.set_status(format!("已选择新书：{}。加载详情后即可下载。", row.title));
        }
        self.request_cover(&row);
        self.start_service(
            JobAction::BookInfo,
            "book-info",
            serde_json::json!({"bookId": row.book_id}),
            &row.book_id,
            &row.title,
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
        if self.shelf_loading {
            return;
        }
        self.shelf_loading = true;
        self.last_failure = false;
        self.last_failure_status = None;
        self.set_status("正在加载书架…");
        self.start_service(JobAction::Shelf, "shelf", serde_json::json!({}), "", "");
    }

    fn start_probe(&mut self) {
        let Some(sel) = self.selected.clone() else {
            self.set_status("请先选择一本书。");
            return;
        };
        self.pending_export_after_probe = None;
        if self.creds_ok {
            self.last_failure = false;
            self.last_failure_status = None;
            self.set_status("正在检查第一章…");
            self.start_service(
                JobAction::Probe,
                "probe",
                serde_json::json!({"bookId": sel.book_id}),
                &sel.book_id,
                &sel.title,
            );
        } else {
            self.set_status("凭证尚未配置完整，请先完成登录或填写凭证。");
        }
    }

    fn start_export_for(&mut self, book: &BookRow, ctx: &egui::Context) {
        if self.jobs.values().any(|j| j.action == JobAction::Export) {
            self.set_status("当前有下载任务正在运行，请等待它结束。");
            return;
        }
        if !self.creds_ok {
            self.set_status("凭证尚未配置完整，请先完成登录或填写凭证。");
            return;
        }
        if book.book_id.is_empty() {
            self.set_status("请先选择一本书。");
            return;
        }
        let Some(args) = service::export_args(
            &book.book_id,
            &self.output_dir,
            &self.annotation_mode,
            &self.translation_mode,
            self.underline_marks,
            self.jobs_pref,
        ) else {
            self.set_status("书籍 ID 无效，无法开始下载。");
            self.last_failure = true;
            self.last_failure_status = Some("书籍 ID 无效，无法开始下载。".into());
            return;
        };
        let Some(command) = core::worker_command(&args) else {
            self.set_status("下载组件未找到：WeReadWorker.exe");
            self.last_failure = true;
            self.last_failure_status = Some("下载组件未找到：WeReadWorker.exe".into());
            return;
        };
        self.selected = Some(book.clone());
        self.progress = 0.0;
        self.last_artifact = None;
        self.last_failure = false;
        self.last_failure_status = None;
        self.last_unresolved = false;
        self.omissions = None;
        let job = self.alloc_job(JobAction::Export, &book.book_id, &book.title);
        self.current_export_job = Some(job);
        self.set_status(format!("正在下载《{}》…", book.title));
        self.add_raw(format!("[START] {} ({})", book.title, book.book_id));
        self.backend.spawn_job(job, command);
        ctx.request_repaint();
    }

    fn start_export_selected(&mut self, ctx: &egui::Context) {
        let Some(book) = self.selected.clone() else {
            self.set_status("请先选择一本书。");
            return;
        };
        self.start_export_for(&book, ctx);
    }

    fn start_download_for(&mut self, book: &BookRow, ctx: &egui::Context) {
        if self
            .jobs
            .values()
            .any(|j| matches!(j.action, JobAction::Export | JobAction::Probe))
        {
            self.set_status("当前有任务正在运行，请等待它结束。");
            return;
        }
        if !self.creds_ok {
            self.set_status("凭证尚未配置完整，请先完成登录或填写凭证。");
            return;
        }
        if book.book_id.is_empty() {
            self.set_status("请先选择一本书。");
            return;
        }
        self.selected = Some(book.clone());
        self.pending_export_after_probe = Some(book.clone());
        self.last_failure = false;
        self.last_failure_status = None;
        self.set_status(format!("正在预检《{}》的第一章…", book.title));
        self.start_service(
            JobAction::Probe,
            "probe",
            serde_json::json!({"bookId": book.book_id}),
            &book.book_id,
            &book.title,
        );
        ctx.request_repaint();
    }

    fn start_download_selected(&mut self, ctx: &egui::Context) {
        let Some(book) = self.selected.clone() else {
            self.set_status("请先选择一本书。");
            return;
        };
        self.start_download_for(&book, ctx);
    }

    fn start_verify_exports(&mut self, ctx: &egui::Context) {
        self.ensure_exports_loaded();
        if !self.exports.iter().any(|r| r.kind == "done") {
            self.set_status("还没有已导出的 EPUB 可以校验。");
            return;
        }
        if self.jobs.values().any(|j| {
            matches!(
                j.action,
                JobAction::Export | JobAction::Probe | JobAction::Verify
            )
        }) {
            self.set_status("当前有任务正在运行，请等待它结束。");
            return;
        }
        let args = vec![
            "--verify-exports".to_string(),
            self.output_dir.to_string_lossy().to_string(),
        ];
        let Some(command) = core::worker_command(&args) else {
            self.set_status("下载组件未找到：WeReadWorker.exe");
            return;
        };
        self.verify_report.clear();
        let job = self.alloc_job(JobAction::Verify, "", "EPUB 校验");
        self.set_status("正在校验已导出 EPUB…");
        self.backend.spawn_job(job, command);
        ctx.request_repaint();
    }

    fn add_raw(&mut self, line: impl Into<String>) {
        let raw = line.into();
        let line = clean_worker_text(&raw, 16000);
        self.raw_log.push(line.clone());
        if self.raw_log.len() > 2000 {
            let excess = self.raw_log.len() - 2000;
            self.raw_log.drain(0..excess);
        }
        let _ = line;
    }

    fn kill_job(&mut self, job: u64) {
        self.backend.kill_job(job);
    }

    fn pause_or_stop(&mut self, ctx: &egui::Context) {
        if self.queue_running && self.current_export_job.is_some() {
            self.queue_pause_requested = true;
            self.set_status("正在暂停队列…");
            if let Some(job) = self.current_export_job {
                self.kill_job(job);
            }
            ctx.request_repaint();
            return;
        }
        if let Some(job) = self.current_export_job {
            self.set_status("正在暂停下载；已完成章节已保存，可稍后继续。");
            self.kill_job(job);
            ctx.request_repaint();
        }
    }

    // ------------------------------------------------------------ event loop

    fn drain_events(&mut self, ctx: &egui::Context) {
        let events: Vec<Event> = self.rx.try_iter().collect();
        for ev in events {
            self.handle_event(ev, ctx);
        }
    }

    fn handle_event(&mut self, ev: Event, ctx: &egui::Context) {
        match ev {
            Event::JobStarted { .. } => {}
            Event::JobLine { job, line } => {
                let suppressed = line.starts_with("LOGIN_") || line.starts_with("[SERVICE]");
                if !suppressed {
                    self.persist_line(job, &line);
                    self.append_run_log(job, &line);
                    self.add_raw(line.clone());
                }
                self.handle_line(job, &line, ctx);
            }
            Event::JobEnd { job, code } => {
                self.handle_job_end(job, code, ctx);
            }
            Event::Login(ev) => self.handle_login_event(ev, ctx),
            Event::Cover { book_id, bytes } => {
                if let Some(bytes) = bytes {
                    if let Some(img) = decode_image_limited(&bytes, 2048, 64 * 1024 * 1024) {
                        let rgba = img.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                        let tex = ctx.load_texture(
                            format!("cover-{book_id}"),
                            color,
                            egui::TextureOptions::LINEAR,
                        );
                        if self.covers.len() > 128 {
                            self.covers.clear();
                        }
                        self.covers.insert(book_id, tex);
                    }
                }
            }
            Event::UpdateChecked { latest, silent } => {
                self.update_checking = false;
                self.update_latest = latest.clone();
                if silent {
                    // 与旧版一致：启动静默检查发现新版时，不忙且没有别的弹窗才提示。
                    if let Some(rel) = latest {
                        if updater::is_newer(env!("CARGO_PKG_VERSION"), &rel.version) {
                            self.set_status(format!(
                                "发现新版本 v{}，可在设置页更新。",
                                rel.version
                            ));
                            let busy = self.queue_running || self.current_export_job.is_some();
                            if !busy && matches!(self.modal, Modal::None) {
                                self.modal = Modal::Update { release: rel };
                            }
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
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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

    fn handle_login_event(&mut self, ev: LoginEvent, ctx: &egui::Context) {
        match ev {
            LoginEvent::Qr(path) => {
                match contained_qr_path(&path)
                    .and_then(|p| fs::read(&p).ok())
                    .and_then(|b| decode_image_limited(&b, 1024, 16 * 1024 * 1024))
                {
                    Some(img) => {
                        let rgba = img.to_rgba8();
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [rgba.width() as usize, rgba.height() as usize],
                            rgba.as_raw(),
                        );
                        self.login_qr =
                            Some(ctx.load_texture("login-qr", color, egui::TextureOptions::LINEAR));
                        self.login_status = "请用手机微信读书「扫一扫」扫描上方二维码。".into();
                    }
                    None => {
                        self.login_status = "二维码图片读取失败。".into();
                    }
                }
                self.login_otp_needed = false;
            }
            LoginEvent::Otp(msg) => {
                self.login_status = clean_worker_text(&msg, 500);
                self.login_otp_needed = true;
            }
            LoginEvent::Ok(account) => {
                self.login_otp_needed = false;
                // The worker writes the DPAPI-sealed session overlay. The base
                // Lua file only carries the api_key; never write session cookies
                // into that plaintext file.
                let session = settings::load_saved_session();
                let api_key = session
                    .get("api_key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !api_key.is_empty() {
                    let _ = settings::write_settings(&settings::settings_path(), &api_key);
                }
                self.refresh_credentials();
                self.login_handle = None;
                self.login_qr = None;
                self.modal = Modal::None;
                let account = clean_worker_text(&account, 120);
                let who = if account.is_empty() {
                    String::new()
                } else {
                    format!("（{account}）")
                };
                self.auth_text = "登录有效".into();
                self.auth_ok = true;
                self.auth_recheck_at = Instant::now() + AUTH_RECHECK_INTERVAL;
                self.set_status(format!("登录成功{who}。现在可以搜索书籍了。"));
            }
            LoginEvent::Failed(msg) => {
                self.login_status = clean_worker_text(&msg, 500);
                self.login_otp_needed = false;
                self.login_handle = None;
            }
        }
    }

    fn handle_line(&mut self, job: u64, line: &str, ctx: &egui::Context) {
        let action = self.jobs.get(&job).map(|m| m.action);
        if action == Some(JobAction::Verify) && line.starts_with("VERIFY_") {
            self.verify_report.push(clean_worker_text(line, 500));
            return;
        }
        if let Some(artifact) = line.strip_prefix("DONE ") {
            if let Some(safe) = contained_export_path(Path::new(artifact.trim()), &self.output_dir)
            {
                self.last_artifact = Some(safe);
            }
        }
        if let Some(info) = core::parse_book_info_message(line) {
            let payload_id = info.get("bookId").and_then(|v| v.as_str()).unwrap_or("");
            let selected_id = self
                .selected
                .as_ref()
                .map(|s| s.book_id.as_str())
                .unwrap_or("");
            if !selected_id.is_empty() && !payload_id.is_empty() && payload_id != selected_id {
                return;
            }
            for (k, v) in &info {
                self.book_info.insert(k.clone(), v.clone());
            }
            if let Some(sel) = self.selected.as_mut() {
                if let Some(t) = info.get("title").and_then(|v| v.as_str()) {
                    let clean = clean_worker_text(t, 300);
                    if !clean.is_empty() {
                        sel.title = clean;
                    }
                }
                if let Some(a) = info.get("author").and_then(|v| v.as_str()) {
                    let clean = clean_worker_text(a, 200);
                    if !clean.is_empty() {
                        sel.author = clean;
                    }
                }
            }
            self.info_loaded = true;
            self.set_status("书籍详情已加载。请核对封面、书名和作者后再下载。");
            self.refresh_credentials();
            return;
        }
        if let Some(rows) = service::parse_shelf(line) {
            for row in &rows {
                self.request_cover(row);
            }
            self.shelf_rows = rows;
            self.shelf_loaded = true;
            self.shelf_loading = false;
            self.set_status(format!("书架已加载：{} 本。", self.shelf_rows.len()));
            return;
        }
        if let Some((book_id, category)) = core::parse_search_meta(line) {
            if let Some(row) = self.results.iter_mut().find(|r| r.book_id == book_id) {
                if !category.is_empty() {
                    row.category = category;
                }
            }
            return;
        }
        if let Some(failed) = line.strip_prefix("FAILED ") {
            self.last_failure = true;
            let friendly = clean_worker_text(&core::friendly_error(failed), 500);
            self.last_failure_status = Some(friendly.clone());
            self.set_status(format!("本次操作未完成：{friendly}"));
            return;
        }
        if let Some(progress) = service::parse_export_workflow_line(line) {
            self.progress = progress.0 as f32 / progress.1.max(1) as f32;
            self.set_status(format!(
                "正在下载第 {}/{} 个目录章节；本地断点会自动复用。",
                progress.0, progress.1
            ));
            return;
        }
        if let Some(rest) = line.strip_prefix("OMISSIONS ") {
            self.omissions = serde_json::from_str(rest).ok();
            return;
        }
        if line.starts_with("AUTH_OK") {
            self.auth_text = "登录有效".into();
            self.auth_ok = true;
            return;
        }
        if line.starts_with("PROBE_OK;") {
            self.set_status("首章检查通过，可以开始下载。");
            return;
        }
        if line.starts_with("[RESUME]") {
            self.set_status(line.replacen("[RESUME]", "已找到本地进度：", 1));
            return;
        }
        if line.starts_with("[IMAGE]") {
            self.set_status("部分章节的图片在微信读书上已不存在，程序已保留正文、略去这些插图。");
        } else if line.starts_with("[ANNOTATION]") && line.contains("were not") {
            self.set_status("部分章节的划线未被微信读书嵌入，已保留正文并略去这些划线。");
        } else if line.starts_with("[THROTTLE]") {
            self.set_status("微信读书触发了访问频率限制，程序已自动降低并发并退避重试。");
        } else if line.starts_with("[THROTTLED]") && line.contains("did not clear") {
            self.set_status("微信读书的频率限制没有在本次运行内解除，部分章节未取到。断点已保留，稍后点“继续下载”即可接着跑。");
        } else if line.starts_with("[INCOMPLETE]") {
            self.last_unresolved = true;
            self.set_status("扫描完成，但仍有章节需要处理，所以没有生成不完整 EPUB。点击“查看技术日志”可查看章节 UID。");
        } else if line.starts_with("[UNRESOLVED]") {
            self.last_unresolved = true;
            self.set_status("有一章的正文或划线无法安全确认。已记录并继续检查其它章节。");
        }
        if action == Some(JobAction::Search) {
            if let Some(row) = core::parse_search_row(line) {
                if !self.results.iter().any(|r| r.book_id == row.book_id) {
                    self.results.push(row.clone());
                }
                self.request_cover(&row);
            }
        }
        if line.starts_with("LOGIN_") || line.starts_with("[SERVICE]") {
            return;
        }
        let _ = ctx;
    }

    fn handle_job_end(&mut self, job: u64, code: i32, ctx: &egui::Context) {
        let Some(meta) = self.jobs.remove(&job) else {
            return;
        };
        match meta.action {
            JobAction::Auth => {
                if code == 0 {
                    self.auth_text = "登录有效".into();
                    self.auth_ok = true;
                    if !self.silent_auth_pending {
                        self.set_status("登录状态正常，可以搜索书籍。");
                    }
                } else {
                    let friendly = self
                        .last_failure_status
                        .clone()
                        .unwrap_or_else(|| "登录状态检查未通过。".into());
                    let component_missing =
                        friendly.contains("缺少下载组件") || friendly.contains("WeReadWorker");
                    let network_failure = friendly.contains("连接微信读书")
                        || friendly.contains("安全连接失败")
                        || friendly.contains("超时")
                        || friendly.contains("服务暂时返回异常");
                    self.auth_text = auth_failure_label(&friendly).into();
                    self.auth_ok = false;
                    if component_missing || network_failure || !self.silent_auth_pending {
                        self.set_status(friendly);
                    }
                }
                self.silent_auth_pending = false;
                self.auth_recheck_at = Instant::now() + AUTH_RECHECK_INTERVAL;
            }
            JobAction::Search => {
                self.search_done = true;
                if code != 0 && !self.last_failure {
                    self.set_status("搜索没有完成。请稍后再试，或点“检查登录”确认登录状态。");
                } else if self.results.is_empty() {
                    self.set_status("没有找到匹配的书籍。换一个书名或作者关键词试试。");
                } else {
                    self.set_status(format!(
                        "找到 {} 本书。点击左侧任意一本查看详情。",
                        self.results.len()
                    ));
                }
            }
            JobAction::BookInfo => {
                if !self.info_loaded {
                    self.set_status("书籍详情暂时读不到；仍可以继续检查或下载。");
                }
            }
            JobAction::Shelf => {
                self.shelf_loading = false;
                if code != 0 && !self.shelf_loaded {
                    self.set_status("书架数据读不到，请重试或检查登录状态。");
                }
            }
            JobAction::Probe => {
                let pending = self.pending_export_after_probe.take();
                if code == 0 {
                    if let Some(book) = pending {
                        self.start_export_for(&book, ctx);
                    }
                } else if pending.is_some() {
                    self.set_status(
                        "预检未通过，没有开始下载。请检查登录状态或网络后重试（详见技术日志）。",
                    );
                } else {
                    self.set_status(
                        "第一章没能检查通过。详情和技术日志里有具体原因，断点不会丢失。",
                    );
                }
            }
            JobAction::Verify => {
                let report = self.verify_report.join("\n");
                let failed = report
                    .lines()
                    .filter(|l| l.starts_with("VERIFY_FAIL "))
                    .count();
                if code == 0 && failed == 0 {
                    let ok = report
                        .lines()
                        .filter(|l| l.starts_with("VERIFY_OK "))
                        .count();
                    self.set_status(format!("EPUB 校验通过：{ok} 本。"));
                    self.modal = Modal::Notice {
                        title: "EPUB 校验通过".into(),
                        message: if report.is_empty() {
                            "没有发现可校验的成品 EPUB。".into()
                        } else {
                            format!("已校验通过：\n\n{report}")
                        },
                    };
                } else {
                    self.set_status(format!("EPUB 校验发现 {failed} 个问题。"));
                    self.modal = Modal::Notice {
                        title: "EPUB 校验发现问题".into(),
                        message: if report.is_empty() {
                            "校验没有完成，请查看技术日志。".into()
                        } else {
                            report
                        },
                    };
                }
            }
            JobAction::Export => {
                if self.current_export_job == Some(job) {
                    self.current_export_job = None;
                }
                self.exports_dirty = true;
                let success = code == 0 && !self.last_failure && !self.last_unresolved;
                if success {
                    let report = self.omissions.clone();
                    let compact = describe_omissions(report.as_ref(), true);
                    if !compact.is_empty() {
                        self.set_status(compact.clone());
                        self.add_raw(format!("[OMISSIONS] {} | {}", meta.title, compact));
                        if !self.queue_running {
                            let full = describe_omissions(report.as_ref(), false);
                            self.modal = Modal::Notice {
                                title: "下载成功（附说明）".into(),
                                message: full,
                            };
                        }
                    } else {
                        self.set_status("下载完成，这本已收工。");
                    }
                    if self.queue_running {
                        // queue continues below; no modal blocking the queue
                    } else if self.open_when_done {
                        if let Some(path) = self
                            .last_artifact
                            .clone()
                            .and_then(|p| contained_export_path(&p, &self.output_dir))
                        {
                            reveal_in_explorer(Some(&path), &self.output_dir);
                        }
                    }
                } else if self.queue_pause_requested && self.queue_running {
                    // handled below
                } else if self.last_unresolved && code != 0 && !self.last_failure {
                    self.set_status("扫描到末尾，但有章节数据不完整；没有生成不完整 EPUB。点击“查看技术日志”查看具体章节。");
                } else if !self.last_failure {
                    self.set_status("下载暂时停止；已完成章节已保存，可稍后点“继续下载”。");
                }

                if self.queue_running {
                    let current = self.queue_current.clone().unwrap_or_else(|| BookRow {
                        book_id: meta.book_id.clone(),
                        title: meta.title.clone(),
                        ..Default::default()
                    });
                    if self.queue_pause_requested {
                        self.queue_pause_requested = false;
                        self.queue_running = false;
                        self.queue_paused = true;
                        self.queue.insert(0, current.clone());
                        self.queue_current = None;
                        self.set_status(format!(
                            "队列已暂停：《{}》停在已下载的章节，队列还剩 {} 本。点「继续队列」接着跑。",
                            current.title,
                            self.queue.len()
                        ));
                    } else {
                        let reason = if success {
                            String::new()
                        } else {
                            self.last_failure_status.clone().unwrap_or_else(|| {
                                if code != 0 {
                                    format!("任务退出码 {code}，未完成")
                                } else {
                                    "仍有未解决章节".into()
                                }
                            })
                        };
                        if !success {
                            self.queue_failed.push(current.clone());
                        }
                        self.queue_results
                            .push((current.title.clone(), success, reason));
                        if self.queue.is_empty() {
                            self.queue_running = false;
                            self.queue_paused = false;
                            self.queue_current = None;
                            let failed: Vec<(String, bool, String)> = self
                                .queue_results
                                .iter()
                                .filter(|r| !r.1)
                                .cloned()
                                .collect();
                            if !failed.is_empty() {
                                let details = failed
                                    .iter()
                                    .map(|(t, _, why)| format!("{t}：{why}"))
                                    .collect::<Vec<_>>()
                                    .join("；");
                                self.set_status(format!(
                                    "队列结束：{} 本成功，{} 本未完成。",
                                    self.queue_results.len() - failed.len(),
                                    failed.len()
                                ));
                                self.queue = std::mem::take(&mut self.queue_failed);
                                self.modal = Modal::QueueFailed {
                                    message: format!(
                                        "成功 {} 本，未完成 {} 本。\n\n{}\n\n未完成的书已放回队列，点「重试失败项」会复用已有章节继续。",
                                        self.queue_results.len() - failed.len(),
                                        failed.len(),
                                        details
                                    ),
                                };
                            } else {
                                let msg =
                                    format!("队列下载完成，共 {} 本。", self.queue_results.len());
                                self.set_status(msg.clone());
                                if self.open_when_done {
                                    if let Some(path) = self
                                        .last_artifact
                                        .clone()
                                        .and_then(|p| contained_export_path(&p, &self.output_dir))
                                    {
                                        reveal_in_explorer(Some(&path), &self.output_dir);
                                    }
                                }
                            }
                        } else {
                            let next = self.queue.remove(0);
                            self.queue_current = Some(next.clone());
                            self.set_status(format!(
                                "队列继续：开始下载《{}》（剩余 {} 本）。",
                                next.title,
                                self.queue.len()
                            ));
                            self.start_export_for(&next, ctx);
                            if self.current_export_job.is_none() {
                                self.queue.insert(0, next);
                                self.queue_running = false;
                                self.queue_paused = false;
                                self.queue_current = None;
                                self.set_status(
                                    "队列已停止：下一本未能开始下载（请检查凭证或下载组件）。",
                                );
                            }
                        }
                    }
                }
            }
        }
        ctx.request_repaint();
    }

    // ------------------------------------------------------------ UI

    fn login_button_label(&self) -> String {
        if self.creds_ok {
            let name = self.account_name.trim();
            if name.is_empty() {
                return "已登录".to_string();
            }
            let mut out: String = name.chars().take(8).collect();
            if name.chars().count() > 8 {
                out.push('…');
            }
            return out;
        }
        "登录 / 切换账号".to_string()
    }

    // 登录状态 + 账号按钮：原先在顶栏，顶栏删掉后放进下载工坊标题行右侧。
    fn account_controls(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = 0.0;
        if ui
            .add(quiet_button(self.login_button_label(), 132.0, 32.0))
            .clicked()
        {
            self.open_login_modal(ctx);
        }
        ui.add_space(10.0);
        let (auth_color, auth_fill, auth_stroke) = if self.auth_text == "登录有效" {
            (ACCENT, ACCENT_TINT, ACCENT)
        } else if self.auth_text.contains("失败") || self.auth_text == "需要登录" {
            (RED, RED_TINT, RED)
        } else {
            (MUTED, SUNKEN, QUIET_BORDER)
        };
        if ui
            .add(
                egui::Button::new(RichText::new(&self.auth_text).color(auth_color).size(12.0))
                    .fill(auth_fill)
                    .stroke(Stroke::new(1.0, auth_stroke))
                    .min_size(Vec2::new(92.0, 32.0)),
            )
            .on_hover_text("点击重新检查登录状态")
            .clicked()
        {
            self.check_auth();
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        // 侧栏 B：同色系极轻渐变底，线性图标 + 文字常显，工作区/系统分组，底部 Star 卡片。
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
                            ui.label(text);
                        },
                    )
                    .response;
                let full = ui.interact(
                    row_rect,
                    ui.scope_id().with(("nav", page as usize)),
                    egui::Sense::click(),
                );
                if full.clicked() || resp.clicked() {
                    self.switch_page(page);
                }
                ui.add_space(1.0);
            }
        }

        // Star 卡片固定在侧栏底部（默认打开；设置里可关闭）。
        if self.show_star_card {
            place_star_card(ui);
        }
    }

    fn switch_page(&mut self, page: Page) {
        self.page = page;
        if page == Page::Shelf && !self.shelf_loaded && !self.shelf_loading {
            self.start_shelf();
        }
        if page == Page::Shelf || page == Page::Storage {
            self.exports_dirty = true;
        }
        if self.exports_dirty && matches!(page, Page::Shelf | Page::Storage) {
            self.exports = scan_exports(&self.output_dir);
            self.exports_dirty = false;
        }
    }

    fn workshop_page(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        self.ensure_exports_loaded();
        ui.horizontal(|ui| {
            ui.label(RichText::new("下载工坊").color(INK).size(18.0).strong());
            ui.add_space(16.0);
            let searching = self.jobs.values().any(|j| j.action == JobAction::Search);
            let count = if !self.results.is_empty() {
                format!("找到 {} 本书 · 点击一项查看详情", self.results.len())
            } else if searching {
                "正在搜索微信读书…".to_string()
            } else if self.search_done {
                if self.last_failure_status.is_some() {
                    "搜索没有完成；请稍后再试".to_string()
                } else {
                    "没有找到匹配的书籍".to_string()
                }
            } else {
                "搜索结果会显示在这里".to_string()
            };
            ui.label(RichText::new(count).color(FAINT).size(12.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.account_controls(ctx, ui);
            });
        });
        ui.add_space(10.0);
        // 搜索框归位到下载工坊页顶部（从全局顶栏移出）。
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .hint_text("搜索书名、作者或关键词…")
                    .desired_width(ui.available_width() - 68.0)
                    .margin(egui::Margin::symmetric(10, 7)),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.start_search();
            }
            ui.add_space(8.0);
            if primary_button(ui, "搜索", 60.0, 34.0, true).clicked() {
                self.start_search();
            }
        });
        ui.add_space(10.0);
        if !self.creds_ok {
            self.credential_card(ui);
            ui.add_space(10.0);
        }
        let body_h = (ui.available_height() - 2.0).max(120.0);
        let total_w = ui.available_width();
        let left_w = 380.0f32.min((total_w - 354.0).max(280.0));
        let right_w = (total_w - left_w - 14.0).max(320.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, body_h),
                Layout::top_down(Align::Min),
                |ui| {
                    let _ = card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height((body_h - 32.0).max(120.0));
                        section_head(ui, "①", "搜索结果");
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("勾选多本，一起排队下载")
                                    .color(FAINT)
                                    .size(11.0),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let count = self
                                    .results
                                    .iter()
                                    .filter(|r| self.checked.contains(&r.book_id))
                                    .count();
                                if ui
                                    .add_enabled(
                                        count > 0,
                                        quiet_button(format!("加入队列 {} 本", count), 112.0, 26.0),
                                    )
                                    .clicked()
                                {
                                    self.enqueue_checked();
                                }
                            });
                        });
                        ui.add_space(4.0);
                        let pages = self.results.len().div_ceil(RESULTS_PER_PAGE);
                        let pager_h = if pages > 1 { 42.0 } else { 0.0 };
                        let list_h = (body_h - 32.0 - 32.0 - 36.0 - pager_h).max(110.0);
                        egui::ScrollArea::vertical()
                            .id_salt("results-scroll")
                            .max_height(list_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                self.results_list(ui);
                            });
                        if pages > 1 {
                            ui.add_space(4.0);
                            self.pager(ui);
                        }
                    });
                },
            );
            ui.add_space(14.0);
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, body_h),
                Layout::top_down(Align::Min),
                |ui| {
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height((body_h - 32.0).max(120.0));
                        egui::ScrollArea::vertical()
                            .id_salt("detail-scroll")
                            .max_height((body_h - 32.0).max(120.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                self.detail_card(ui, ctx);
                            });
                    });
                },
            );
        });
    }

    fn results_list(&mut self, ui: &mut egui::Ui) {
        if self.results.is_empty() {
            return;
        }
        let total = self.results.len();
        let pages = total.div_ceil(RESULTS_PER_PAGE).max(1);
        if self.page_index >= pages {
            self.page_index = pages - 1;
        }
        let start = self.page_index * RESULTS_PER_PAGE;
        let end = (start + RESULTS_PER_PAGE).min(total);
        let rows: Vec<BookRow> = self.results[start..end].to_vec();
        ui.spacing_mut().item_spacing.y = 0.0;
        for row in rows {
            let selected = self
                .selected
                .as_ref()
                .map(|s| s.book_id == row.book_id)
                .unwrap_or(false);
            let mut checked = self.checked.contains(&row.book_id);
            let width = ui.available_width();
            let (rect, row_resp) =
                ui.allocate_exact_size(Vec2::new(width, 150.0), egui::Sense::click());
            let bg = if selected {
                ACCENT_TINT
            } else if row_resp.hovered() {
                SUNKEN
            } else {
                CARD
            };
            let painter = ui.painter().clone();
            painter.rect_filled(rect, 0.0, bg);
            if selected {
                painter.rect_filled(
                    egui::Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height())),
                    0.0,
                    ACCENT,
                );
            }
            painter.rect_filled(
                egui::Rect::from_min_max(egui::Pos2::new(rect.min.x, rect.max.y - 1.0), rect.max),
                0.0,
                HAIRLINE,
            );
            if row_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let inner = egui::Rect::from_min_max(
                rect.min + Vec2::new(12.0, 10.0),
                rect.max - Vec2::new(12.0, 6.0),
            );
            let title = if row.title.trim().is_empty() {
                row.book_id.clone()
            } else {
                row.title.clone()
            };
            let author = if row.author.trim().is_empty() {
                "作者未知".to_string()
            } else {
                row.author.clone()
            };
            let category = if row.category.trim().is_empty() {
                if self.search_done {
                    "分类：暂无信息".to_string()
                } else {
                    "分类加载中…".to_string()
                }
            } else {
                format!("分类：{}", row.category.trim())
            };
            let rating = core::card_rating_text(Some(&row.new_rating), Some(&row.new_rating_count));
            let rated = !row.new_rating.is_empty() && row.new_rating != "0";
            let cover = self.covers.get(&row.book_id).cloned();
            let mut toggled = false;
            ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.add_space(4.0);
                        cover_box(ui, cover.as_ref(), Vec2::new(27.0, 38.0));
                    });
                    ui.add_space(14.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&title).color(INK).size(13.0).strong());
                        ui.add_space(9.0);
                        ui.label(RichText::new(&author).color(MUTED).size(11.0));
                        ui.add_space(4.0);
                        ui.label(RichText::new(&category).color(FAINT).size(11.0));
                        ui.add_space(5.0);
                        ui.label(
                            RichText::new(&rating)
                                .color(if rated { AMBER } else { FAINT })
                                .size(11.0),
                        );
                        ui.add_space(5.0);
                        if ui
                            .checkbox(
                                &mut checked,
                                RichText::new("加入队列").color(MUTED).size(11.0),
                            )
                            .changed()
                        {
                            toggled = true;
                        }
                    });
                });
            });
            if toggled {
                let label = if row.title.trim().is_empty() {
                    row.book_id.clone()
                } else {
                    row.title.clone()
                };
                if checked {
                    self.checked.insert(row.book_id.clone());
                    self.set_status(format!("已勾选《{}》，点「加入队列」开始排队。", label));
                } else {
                    self.checked.remove(&row.book_id);
                    self.set_status(format!("已取消勾选《{}》。", label));
                }
            } else if row_resp.clicked() {
                self.select_book(row.clone());
            }
        }
    }

    fn pager(&mut self, ui: &mut egui::Ui) {
        let total = self.results.len();
        let pages = total.div_ceil(RESULTS_PER_PAGE).max(1);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.page_index > 0, quiet_button("上一页", 84.0, 34.0))
                .clicked()
            {
                self.page_index -= 1;
            }
            ui.add_space(12.0);
            ui.label(
                RichText::new(format!("第 {} / {} 页", self.page_index + 1, pages))
                    .color(MUTED)
                    .size(12.0),
            );
            ui.add_space(12.0);
            if ui
                .add_enabled(
                    self.page_index + 1 < pages,
                    quiet_button("下一页", 84.0, 34.0),
                )
                .clicked()
            {
                self.page_index += 1;
            }
        });
    }

    fn detail_card(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        section_head(ui, "②", "确认书籍");
        let mut cover = None;
        let mut title = "在左边挑一本喜欢的书".to_string();
        let mut author = String::new();
        let mut category = String::new();
        let mut rating = String::new();
        let mut rating_amber = false;
        let mut id = String::new();
        let mut intro = "选一本书，这里会显示它的封面、简介和下载选项。".to_string();
        if let Some(sel) = self.selected.clone() {
            cover = self.covers.get(&sel.book_id).cloned();
            let info = self.selected_info();
            if self.info_loaded {
                title = info
                    .get("title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&sel.title)
                    .trim()
                    .to_string();
                if title.is_empty() {
                    title = "暂无书名".to_string();
                }
                let author_raw = info
                    .get("author")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&sel.author)
                    .trim()
                    .to_string();
                author = format!(
                    "作者：{}",
                    if author_raw.is_empty() {
                        "暂无信息"
                    } else {
                        &author_raw
                    }
                );
                category = core::book_detail_lines(&info).join("    ·    ");
                let r = core::rating_text(
                    info.get("newRating").and_then(value_as_str).as_deref(),
                    info.get("newRatingCount").and_then(value_as_str).as_deref(),
                );
                let raw_rating = info
                    .get("newRating")
                    .and_then(value_as_str)
                    .unwrap_or_default();
                rating_amber = !raw_rating.is_empty() && raw_rating != "0";
                rating = if r.is_empty() {
                    "评分：暂无信息".to_string()
                } else {
                    r
                };
                let bid = info
                    .get("bookId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&sel.book_id);
                id = format!(
                    "书籍 ID：{}",
                    if bid.trim().is_empty() {
                        "暂无信息"
                    } else {
                        bid
                    }
                );
                let intro_raw = info
                    .get("intro")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                intro = if intro_raw.is_empty() {
                    "暂无简介。".to_string()
                } else {
                    intro_raw
                };
            } else {
                title = if sel.title.trim().is_empty() {
                    "暂无书名".to_string()
                } else {
                    sel.title.trim().to_string()
                };
                author = format!(
                    "作者：{}",
                    if sel.author.trim().is_empty() {
                        "暂无信息"
                    } else {
                        sel.author.trim()
                    }
                );
                category = "正在读取详情…".to_string();
                id = format!(
                    "书籍 ID：{}",
                    if sel.book_id.trim().is_empty() {
                        "暂无信息"
                    } else {
                        &sel.book_id
                    }
                );
                intro = "正在读取简介…".to_string();
            }
        }
        let state = self
            .selected
            .as_ref()
            .map(|s| self.book_state(&s.book_id))
            .unwrap_or(BookState::Missing);
        let state_tint = match state {
            BookState::Done => ACCENT,
            BookState::Partial => AMBER,
            BookState::Missing => FAINT,
        };
        ui.horizontal_top(|ui| {
            cover_box(ui, cover.as_ref(), Vec2::new(72.0, 88.0));
            ui.add_space(16.0);
            ui.vertical(|ui| {
                if self.selected.is_some() {
                    ui.label(RichText::new(&title).color(INK).size(18.0).strong());
                } else {
                    ui.label(
                        RichText::new(&title)
                            .color(Color32::from_rgb(0x6B, 0x74, 0x80))
                            .size(14.0),
                    );
                }
                ui.add_space(4.0);
                if !author.is_empty() {
                    ui.label(RichText::new(&author).color(MUTED).size(12.0));
                    ui.add_space(2.0);
                }
                if !category.is_empty() {
                    ui.label(RichText::new(&category).color(MUTED).size(12.0));
                    ui.add_space(2.0);
                }
                if !rating.is_empty() {
                    ui.label(
                        RichText::new(&rating)
                            .color(if rating_amber { AMBER } else { FAINT })
                            .size(12.0),
                    );
                    ui.add_space(2.0);
                }
                if !id.is_empty() {
                    ui.label(RichText::new(&id).color(FAINT).size(11.0).monospace());
                }
                if self.selected.is_some() {
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!("状态：{}（按书籍 ID 识别）", state.detail_label()))
                            .color(state_tint)
                            .size(12.0),
                    );
                }
            });
        });
        ui.add_space(9.0);
        hairline(ui, HAIRLINE_SOFT);
        ui.add_space(6.0);
        ui.label(RichText::new("简介").color(FAINT).size(12.0));
        ui.add_space(2.0);
        egui::Frame::NONE
            .fill(SUNKEN)
            .stroke(Stroke::new(1.0, HAIRLINE))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(70.0);
                // 不再套内层 ScrollArea：外层 detail-scroll 统一滚动，避免嵌套滚动抢滚轮。
                ui.label(RichText::new(&intro).color(MUTED).size(13.0));
            });
    }

    fn export_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            numeral_badge(ui, "③");
            ui.add_space(2.0);
            ui.label(RichText::new("下载到电脑").color(INK).size(15.0).strong());
            ui.add_space(20.0);
            ui.label(RichText::new("标注方式").color(FAINT).size(12.0));
            let mut mode = self.annotation_mode.clone();
            egui::ComboBox::from_id_salt("annotation-mode")
                .selected_text(mode.clone())
                .width(104.0)
                .show_ui(ui, |ui| {
                    for label in ["注释和想法", "注释", "想法", "纯正文"] {
                        ui.selectable_value(&mut mode, label.to_string(), label);
                    }
                });
            if mode != self.annotation_mode {
                self.annotation_mode = mode.clone();
                self.save_pref("annotation_mode", Value::String(mode));
            }
            ui.add_space(6.0);
            let hint = match self.annotation_mode.as_str() {
                "注释" => "书末只附注释，不拉取想法",
                "想法" => "书末只附想法，注角标照旧",
                "纯正文" => "不要划线、注释和想法，体积最小",
                _ => "角标进正文，注释与想法收书末附录",
            };
            ui.allocate_ui_with_layout(
                Vec2::new(132.0, 28.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(egui::Label::new(RichText::new(hint).color(FAINT).size(11.0)).wrap());
                },
            );
            ui.add_space(8.0);
            ui.label(RichText::new("译文").color(FAINT).size(12.0));
            let mut tr = self.translation_mode.clone();
            egui::ComboBox::from_id_salt("translation-mode")
                .selected_text(tr.clone())
                .width(96.0)
                .show_ui(ui, |ui| {
                    for label in ["双语", "仅译文", "仅原文"] {
                        ui.selectable_value(&mut tr, label.to_string(), label);
                    }
                });
            if tr != self.translation_mode {
                self.translation_mode = tr.clone();
                self.save_pref("translation_mode", Value::String(tr));
            }
            ui.add_space(8.0);
            let mut underline = self.underline_marks;
            if ui.checkbox(&mut underline, "划线").changed() {
                self.underline_marks = underline;
                self.save_pref("underline_marks", Value::Bool(underline));
            }
        });
        ui.add_space(6.0);
        let has_export_job = self.jobs.values().any(|j| j.action == JobAction::Export);
        let selected_state = self
            .selected
            .as_ref()
            .map(|b| self.book_state(&b.book_id))
            .unwrap_or(BookState::Missing);
        if self.creds_ok {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!has_export_job, quiet_button("先检查第一章", 164.0, 36.0))
                    .clicked()
                {
                    self.start_probe();
                }
                ui.add_space(6.0);
                if primary_button(
                    ui,
                    selected_state.download_label(),
                    272.0,
                    36.0,
                    !has_export_job,
                )
                .clicked()
                {
                    self.start_download_selected(ctx);
                }
                ui.add_space(8.0);
                // 队列入口放在开始下载右边；有失败项时用琥珀色提示。
                let failed = self.last_failure_status.is_some();
                let q_fill = if failed { AMBER_TINT } else { ACCENT_TINT };
                let q_stroke = if failed { AMBER } else { ACCENT };
                let q_color = if failed { AMBER } else { ACCENT };
                let q_label = format!("队列 {}", self.queue.len());
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(q_label).color(q_color).size(13.0).strong(),
                        )
                        .fill(q_fill)
                        .stroke(Stroke::new(1.0, q_stroke))
                        .min_size(Vec2::new(76.0, 36.0)),
                    )
                    .on_hover_text("查看下载队列")
                    .clicked()
                {
                    self.open_queue_modal();
                }
            });
            ui.add_space(6.0);
        }
        ui.add(
            egui::ProgressBar::new(self.progress)
                .desired_height(6.0)
                .fill(ACCENT),
        );
        ui.add_space(4.0);
        ui.label(RichText::new(&self.status).color(MUTED).size(12.0));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let pause_label = if self.queue_paused {
                "继续队列"
            } else {
                "暂停下载"
            };
            let pause_enabled = has_export_job || self.queue_paused;
            if ui
                .add_enabled(
                    pause_enabled,
                    egui::Button::new(RichText::new(pause_label).color(RED).size(12.0))
                        .fill(RED_TINT)
                        .min_size(Vec2::new(104.0, 32.0)),
                )
                .clicked()
            {
                if self.queue_paused {
                    self.queue_paused = false;
                    self.queue_running = true;
                    self.queue_results.clear();
                    self.continue_queue(ctx);
                } else {
                    self.pause_or_stop(ctx);
                }
            }
            if self.last_failure_status.is_some()
                && ui.add(quiet_button("重试", 64.0, 32.0)).clicked()
            {
                self.start_export_selected(ctx);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(quiet_button("打开下载目录", 128.0, 32.0)).clicked() {
                    reveal_in_explorer(None, &self.output_dir);
                }
                ui.add_space(8.0);
                if ui.add(quiet_button("查看技术日志", 118.0, 32.0)).clicked() {
                    let dir = core::log_dir();
                    let _ = fs::create_dir_all(&dir);
                    reveal_dir(&dir);
                }
                ui.add_space(8.0);
                if ui
                    .add_enabled(self.has_session, quiet_button("退出登录", 92.0, 32.0))
                    .clicked()
                {
                    self.modal = Modal::Logout;
                }
            });
        });
    }

    fn credential_card(&mut self, ui: &mut egui::Ui) {
        egui::Frame::NONE
            .fill(SUNKEN)
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("需要两个凭证才能下载").color(INK).size(14.0).strong());
                if self.has_api_key {
                    ui.label(RichText::new("api_key 已就绪。还差 wr_skey —— 点下面的按钮扫码即可。").color(FAINT).size(12.0));
                    ui.label(RichText::new("wr_skey 由「扫码登录」自动获取，无需手动填写。").color(FAINT).size(12.0));
                    ui.add_space(6.0);
                    if primary_button(ui, "去扫码登录", 110.0, 34.0, true).clicked() {
                        self.open_login_modal(ui.ctx());
                    }
                } else {
                    let hint = if settings::settings_path().is_file() {
                        "本机的凭证文件读不了（格式不对或已损坏），请重新填写。"
                    } else {
                        "首次使用：填下面两个值。其中 wr_skey 由「扫码登录」自动获取，只有扫码失败时才需要手动粘贴。"
                    };
                    ui.label(RichText::new(hint).color(FAINT).size(12.0));
                    ui.add_space(4.0);
                    ui.label(RichText::new("API Key（以 wrk- 开头）").color(INK).size(12.0));
                    ui.label(RichText::new("在 weread.qq.com/r/weread-skills 登录后复制。不需要开开发者模式。").color(FAINT).size(11.0));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.creds_api_input)
                            .hint_text("wrk-xxxxxxxxxxxx")
                            .password(true)
                            .desired_width(ui.available_width().min(520.0)),
                    );
                    ui.add_space(6.0);
                    ui.label(RichText::new("wr_skey").color(INK).size(12.0));
                    ui.label(RichText::new("扫码登录后自动填入；只有扫码失败时才需要手动粘贴。").color(FAINT).size(11.0));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.creds_skey_input)
                            .password(true)
                            .desired_width(ui.available_width().min(520.0)),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if primary_button(ui, "保存", 96.0, 32.0, true).clicked() {
                            self.save_inline_credentials(ui.ctx());
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(quiet_button("打开 skills 页面", 140.0, 32.0))
                            .clicked()
                        {
                            open_url(core::SKILLS_URL);
                        }
                    });
                    if !self.creds_error.is_empty() {
                        ui.label(RichText::new(&self.creds_error).color(RED).size(12.0));
                    }
                }
            });
    }

    fn save_inline_credentials(&mut self, ctx: &egui::Context) {
        let api_key = self.creds_api_input.trim().to_string();
        let skey = self.creds_skey_input.trim().to_string();
        let problem = settings::validate_creds(&api_key, &skey);
        if !problem.is_empty() {
            self.creds_error = problem;
            return;
        }
        match settings::write_manual_credentials(&api_key, &skey) {
            Ok(()) => {
                self.creds_error.clear();
                self.creds_api_input.clear();
                self.creds_skey_input.clear();
                self.refresh_credentials();
                self.set_status("凭证已保存。");
                ctx.request_repaint();
            }
            Err(e) => {
                self.creds_error = format!("无法写入凭证文件：{e}");
            }
        }
    }

    fn shelf_page(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        page_header(ui, "我的书架");
        if self.exports_dirty {
            self.exports = scan_exports(&self.output_dir);
            self.exports_dirty = false;
        }
        egui::ScrollArea::vertical()
            .id_salt("shelf-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("微信书架").color(INK).size(13.0).strong());
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("点书名即可下载，与搜索结果一致")
                                .color(FAINT)
                                .size(11.0),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !self.shelf_loading,
                                    quiet_button("刷新书架", 84.0, 34.0),
                                )
                                .clicked()
                            {
                                self.start_shelf();
                            }
                        });
                    });
                    ui.add_space(10.0);
                    egui::Frame::NONE
                        .fill(SUNKEN)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let rows = self.shelf_rows.clone();
                            if rows.is_empty() {
                                let msg = if self.shelf_loading {
                                    "正在读取微信书架…"
                                } else if self.shelf_loaded {
                                    "书架空空的。点「刷新书架」从微信读书拉取，或先「检查登录」。"
                                } else {
                                    "书架读取失败。请检查登录状态，再点「刷新书架」重试。"
                                };
                                ui.allocate_ui_with_layout(
                                    Vec2::new(ui.available_width(), 202.0),
                                    Layout::centered_and_justified(egui::Direction::TopDown),
                                    |ui| {
                                        ui.label(RichText::new(msg).color(FAINT).size(12.0));
                                    },
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("shelf-list-scroll")
                                    .max_height(202.0)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 4.0;
                                        for row in rows {
                                            let width = ui.available_width();
                                            let (rect, resp) = ui.allocate_exact_size(
                                                Vec2::new(width, 58.0),
                                                egui::Sense::click(),
                                            );
                                            let painter = ui.painter().clone();
                                            painter.rect_filled(rect, 4.0, CARD);
                                            painter.rect_stroke(
                                                rect,
                                                4.0,
                                                Stroke::new(1.0, HAIRLINE),
                                                egui::StrokeKind::Inside,
                                            );
                                            if resp.hovered() {
                                                ui.ctx().set_cursor_icon(
                                                    egui::CursorIcon::PointingHand,
                                                );
                                            }
                                            let inner = rect.shrink2(Vec2::new(10.0, 5.0));
                                            let cover = self.covers.get(&row.book_id).cloned();
                                            let mut download_clicked = false;
                                            let title = if row.title.trim().is_empty() {
                                                row.book_id.clone()
                                            } else {
                                                row.title.clone()
                                            };
                                            let author = if row.author.trim().is_empty() {
                                                "作者未知".to_string()
                                            } else {
                                                row.author.trim().to_string()
                                            };
                                            let cat = row.category.trim();
                                            let state = self.book_state(&row.book_id);
                                            let mut meta = if cat.is_empty() {
                                                author
                                            } else {
                                                format!("{} · {}", author, cat)
                                            };
                                            if state != BookState::Missing {
                                                meta.push_str(&format!(
                                                    " · {}",
                                                    state.detail_label()
                                                ));
                                            }
                                            ui.scope_builder(
                                                egui::UiBuilder::new().max_rect(inner),
                                                |ui| {
                                                    ui.horizontal_centered(|ui| {
                                                        cover_box(
                                                            ui,
                                                            cover.as_ref(),
                                                            Vec2::new(36.0, 46.0),
                                                        );
                                                        ui.add_space(10.0);
                                                        ui.vertical(|ui| {
                                                            ui.label(
                                                                RichText::new(&title)
                                                                    .color(INK)
                                                                    .size(13.0)
                                                                    .strong(),
                                                            );
                                                            ui.add_space(2.0);
                                                            ui.label(
                                                                RichText::new(&meta)
                                                                    .color(FAINT)
                                                                    .size(11.0),
                                                            );
                                                        });
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                if primary_button(
                                                                    ui,
                                                                    state.short_download_label(),
                                                                    76.0,
                                                                    30.0,
                                                                    true,
                                                                )
                                                                .clicked()
                                                                {
                                                                    download_clicked = true;
                                                                }
                                                            },
                                                        );
                                                    });
                                                },
                                            );
                                            if download_clicked || resp.clicked() {
                                                self.select_book(row.clone());
                                                self.page = Page::Workshop;
                                                self.start_download_for(&row, ctx);
                                            }
                                        }
                                    });
                            }
                        });

                    if !self.exports.is_empty() {
                        ui.add_space(14.0);
                        hairline(ui, HAIRLINE);
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("本机已导出").color(INK).size(13.0).strong());
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new("删除会永久移除文件，请谨慎")
                                    .color(FAINT)
                                    .size(11.0),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(quiet_button("校验 EPUB", 100.0, 30.0))
                                    .on_hover_text("检查 EPUB 的 ZIP/XML 结构与图片引用")
                                    .clicked()
                                {
                                    self.start_verify_exports(ctx);
                                }
                            });
                        });
                        let rows = self.exports.clone();
                        let done: Vec<_> = rows.iter().filter(|r| r.kind == "done").collect();
                        let failed: Vec<_> = rows.iter().filter(|r| r.kind == "failed").collect();
                        let reclaimable: Vec<ExportRow> = rows
                            .iter()
                            .filter(|r| matches!(r.kind.as_str(), "partial" | "stale" | "failed"))
                            .cloned()
                            .collect();
                        let reclaim_mb: f64 = reclaimable.iter().map(|r| r.size_mb).sum();
                        if !reclaimable.is_empty() {
                            ui.add_space(10.0);
                            egui::Frame::NONE
                                .fill(AMBER_TINT)
                                .corner_radius(egui::CornerRadius::same(6))
                                .inner_margin(egui::Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let mut what = Vec::new();
                                        if !failed.is_empty() {
                                            what.push(format!("{} 个未完成", failed.len()));
                                        }
                                        let other = rows.len() - done.len() - failed.len();
                                        if other > 0 {
                                            what.push(format!("{} 个半成品或残留", other));
                                        }
                                        ui.label(
                                            RichText::new(format!(
                                                "可回收 {:.0} MB：{}，清理不影响已完成的书。",
                                                reclaim_mb,
                                                what.join("、")
                                            ))
                                            .color(AMBER)
                                            .size(12.0),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui
                                                    .add(quiet_button("全部清理", 96.0, 34.0))
                                                    .clicked()
                                                {
                                                    self.modal = Modal::DeleteExports {
                                                        rows: reclaimable.clone(),
                                                    };
                                                }
                                            },
                                        );
                                    });
                                });
                        }
                        ui.add_space(8.0);
                        egui::ScrollArea::vertical()
                            .id_salt("local-exports-scroll")
                            .max_height(220.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for row in rows {
                                    let (glyph, tint, suffix) = match row.kind.as_str() {
                                        "done" => ("▤", ACCENT, ""),
                                        "failed" => ("⚠", RED, "（未完成）"),
                                        "partial" => ("◔", AMBER, "（半成品）"),
                                        _ => ("⌫", FAINT, "（残留）"),
                                    };
                                    let thoughts_mb = if row.kind == "done" {
                                        fs::metadata(row.path.join("reviews.jsonl"))
                                            .map(|m| m.len() as f64 / 1_048_576.0)
                                            .unwrap_or(0.0)
                                    } else {
                                        0.0
                                    };
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(ui.available_width(), 44.0),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.label(RichText::new(glyph).color(tint).size(13.0));
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(format!("{}{}", row.name, suffix))
                                                    .color(if row.kind == "done" {
                                                        INK
                                                    } else {
                                                        FAINT
                                                    })
                                                    .size(12.0),
                                            );
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if thoughts_mb >= 1.0 {
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "想法 {:.0} MB",
                                                                thoughts_mb
                                                            ))
                                                            .color(AMBER)
                                                            .size(11.0),
                                                        );
                                                        ui.add_space(8.0);
                                                    }
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{:.1} MB",
                                                            row.size_mb
                                                        ))
                                                        .color(FAINT)
                                                        .size(11.0),
                                                    );
                                                    ui.add_space(8.0);
                                                    if ui
                                                        .add(quiet_button("删除", 48.0, 26.0))
                                                        .clicked()
                                                    {
                                                        self.modal = Modal::DeleteExports {
                                                            rows: vec![row.clone()],
                                                        };
                                                    }
                                                    ui.add_space(4.0);
                                                    if thoughts_mb >= 1.0
                                                        && ui
                                                            .add(quiet_button("删想法", 60.0, 26.0))
                                                            .clicked()
                                                    {
                                                        self.modal = Modal::DeleteThoughts {
                                                            name: row.name.clone(),
                                                            path: row.path.clone(),
                                                        };
                                                    }
                                                    ui.add_space(4.0);
                                                    if ui
                                                        .add(quiet_button("打开", 48.0, 26.0))
                                                        .clicked()
                                                    {
                                                        reveal_dir(&row.path);
                                                    }
                                                },
                                            );
                                        },
                                    );
                                }
                            });
                    }
                });
            });
    }

    fn downloads_page(&mut self, ui: &mut egui::Ui) {
        page_header(ui, "下载记录");
        egui::ScrollArea::vertical()
            .id_salt("downloads-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let rows = read_history();
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("按书籍 ID 记录下载历史，可导出/导入 JSON")
                                .color(FAINT)
                                .size(11.0),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(quiet_button("导入记录", 84.0, 30.0)).clicked() {
                                self.history_path_input =
                                    default_history_path().to_string_lossy().to_string();
                                self.history_error.clear();
                                self.modal = Modal::History { export: false };
                            }
                            ui.add_space(6.0);
                            if ui.add(quiet_button("导出记录", 84.0, 30.0)).clicked() {
                                self.history_path_input =
                                    default_history_path().to_string_lossy().to_string();
                                self.history_error.clear();
                                self.modal = Modal::History { export: true };
                            }
                        });
                    });
                    ui.add_space(8.0);
                    if rows.is_empty() {
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), 220.0),
                            Layout::centered_and_justified(egui::Direction::TopDown),
                            |ui| {
                                ui.label(
                                    RichText::new(
                                        "还没有下载记录。\n\n每次完成的下载会在这里留一条。",
                                    )
                                    .color(FAINT)
                                    .size(13.0),
                                );
                            },
                        );
                    } else {
                        for entry in rows {
                            ui.horizontal(|ui| {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(130.0, 18.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(&entry.stamp)
                                                .color(ACCENT)
                                                .size(11.0)
                                                .monospace(),
                                        );
                                    },
                                );
                                ui.label(RichText::new(&entry.line).color(MUTED).size(12.0));
                                if !entry.book_id.is_empty() {
                                    ui.label(
                                        RichText::new(format!("ID {}", entry.book_id))
                                            .color(FAINT)
                                            .size(11.0)
                                            .monospace(),
                                    );
                                }
                            });
                        }
                    }
                });
            });
    }

    fn runlog_page(&mut self, ui: &mut egui::Ui) {
        page_header(ui, "运行记录");
        let box_h = (ui.available_height() - 70.0).max(200.0);
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Frame::NONE
                .fill(SUNKEN)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("runlog-scroll")
                        .max_height(box_h)
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.run_log.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "还没有运行记录。开始一次下载后，这里会实时显示进度。",
                                    )
                                    .color(FAINT)
                                    .size(12.0),
                                );
                            } else {
                                for line in &self.run_log {
                                    ui.label(RichText::new(line).color(INK).size(12.0).monospace());
                                }
                            }
                        });
                });
            ui.add_space(4.0);
            ui.label(
                RichText::new("这里只显示看得懂的进度；排查问题请点下载卡片里的「查看技术日志」。")
                    .color(FAINT)
                    .size(11.0),
            );
        });
    }

    fn storage_page(&mut self, ui: &mut egui::Ui) {
        if self.exports_dirty {
            self.exports = scan_exports(&self.output_dir);
            self.exports_dirty = false;
        }
        page_header(ui, "存储占用");
        egui::ScrollArea::vertical()
            .id_salt("storage-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let done: Vec<_> = self.exports.iter().filter(|r| r.kind == "done").collect();
                    let reclaimable: Vec<_> = self
                        .exports
                        .iter()
                        .filter(|r| matches!(r.kind.as_str(), "partial" | "stale" | "failed"))
                        .collect();
                    let total_mb: f64 = self.exports.iter().map(|r| r.size_mb).sum();
                    let reclaim_mb: f64 = reclaimable.iter().map(|r| r.size_mb).sum();
                    let thoughts_mb: f64 = done
                        .iter()
                        .filter_map(|r| fs::metadata(r.path.join("reviews.jsonl")).ok())
                        .map(|m| m.len() as f64 / 1_048_576.0)
                        .sum();
                    let newest = done.iter().map(|r| r.mtime).max();
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let gap = 12.0f32;
                        let w = ((ui.available_width() - 3.0 * gap) / 4.0).max(110.0);
                        let items = [
                            ("已完成的书", done.len().to_string(), ACCENT),
                            ("想法数据", format!("{:.0} MB", thoughts_mb), AMBER),
                            ("占用总计", format!("{:.1} MB", total_mb), AMBER),
                            (
                                "可回收",
                                format!("{:.1} MB", reclaim_mb),
                                if reclaim_mb > 200.0 { RED } else { ACCENT },
                            ),
                        ];
                        for (idx, (label, value, tint)) in items.iter().enumerate() {
                            if idx > 0 {
                                ui.add_space(gap);
                            }
                            ui.allocate_ui_with_layout(
                                Vec2::new(w, 62.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    stat_box(ui, label, value, *tint);
                                },
                            );
                        }
                    });
                    if let Some(t) = newest {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("最近完成：{}", fmt_time(t)))
                                .color(FAINT)
                                .size(12.0),
                        );
                    }
                    let mut note = "这些数字来自本机导出目录的实时扫描。".to_string();
                    if reclaim_mb > 200.0 {
                        note.push_str(&format!(
                            "\n\n可回收 {reclaim_mb:.0} MB 是未完成、半成品与残留目录，在「我的书架」里可以安全清理。"
                        ));
                    }
                    if thoughts_mb > 100.0 {
                        note.push_str(&format!(
                            "\n\n想法数据占 {thoughts_mb:.0} MB（想法与划线的原始数据、打包副本）；在「我的书架」里对某本书点「删想法」可只释放这部分，保留 EPUB。"
                        ));
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new(note).color(FAINT).size(12.0));
                });
            });
    }

    fn settings_page(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        page_header(ui, "设置");
        egui::ScrollArea::vertical()
            .id_salt("settings-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let folder_row = |ui: &mut egui::Ui, label: &str, path: PathBuf, open: bool| {
                        ui.label(RichText::new(label).color(INK).size(13.0).strong());
                        ui.label(
                            RichText::new(path.to_string_lossy().to_string())
                                .color(FAINT)
                                .size(11.0)
                                .monospace(),
                        );
                        ui.add_space(6.0);
                        if ui.add(quiet_button("打开文件夹", 110.0, 34.0)).clicked() && open {
                            reveal_dir(&path);
                        }
                    };
                    ui.label(RichText::new("下载目录").color(INK).size(13.0).strong());
                    ui.label(
                        RichText::new(self.output_dir.to_string_lossy().to_string())
                            .color(FAINT)
                            .size(11.0)
                            .monospace(),
                    );
                    ui.label(
                        RichText::new("只影响之后的新下载；已有文件留在原处。")
                            .color(FAINT)
                            .size(11.0),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add(quiet_button("打开文件夹", 110.0, 34.0)).clicked() {
                            reveal_dir(&self.output_dir);
                        }
                        ui.add_space(8.0);
                        if ui.add(quiet_button("更改目录", 110.0, 34.0)).clicked() {
                            self.output_dir_input = self.output_dir.to_string_lossy().to_string();
                            self.output_dir_error.clear();
                            self.modal = Modal::OutputDir;
                        }
                    });
                    ui.add_space(12.0);
                    folder_row(ui, "技术日志", core::log_dir(), true);
                    ui.add_space(14.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(12.0);
                    ui.label(RichText::new("登录").color(INK).size(13.0).strong());
                    ui.label(
                        RichText::new(
                            "扫码凭证只保存在本机。「退出登录」会让你选范围：仅退出会话保留 api_key，彻底清除则两个凭证文件都删。",
                        )
                        .color(FAINT)
                        .size(12.0),
                    );
                    ui.add_space(14.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(12.0);
                    ui.label(RichText::new("标注方式").color(INK).size(13.0).strong());
                    ui.label(
                        RichText::new(
                            "默认「注释和想法」：正文只留角标，注释与想法收进书末附录。每本书下载前都可以在下载卡片里改。",
                        )
                        .color(FAINT)
                        .size(12.0),
                    );
                    ui.add_space(14.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(12.0);
                    ui.label(RichText::new("译文").color(INK).size(13.0).strong());
                    ui.label(
                        RichText::new(
                            "微信读书给外文书配的机器翻译就在正文里，每段原文后面跟着译文；随书样式表默认把译文藏起来。导出时留哪一半在下载卡片的「译文」里选（默认双语）；没有译文的书（中文书、未生成译本）不受影响，三种模式结果一致。",
                        )
                        .color(FAINT)
                        .size(12.0),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(quiet_button("登录 / 切换账号", 136.0, 34.0))
                            .clicked()
                        {
                            self.open_login_modal(ctx);
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(quiet_button("检查登录状态", 118.0, 34.0))
                            .clicked()
                        {
                            self.check_auth();
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(quiet_button("准备下载凭证", 118.0, 34.0))
                            .clicked()
                        {
                            self.switch_page(Page::Workshop);
                        }
                    });
                    ui.add_space(14.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(12.0);
                    ui.label(RichText::new("下载完成").color(INK).size(13.0).strong());
                    ui.add_space(6.0);
                    let mut open_done = self.open_when_done;
                    if ui
                        .checkbox(
                            &mut open_done,
                            RichText::new("下载完成后在资源管理器里定位成品 EPUB")
                                .color(INK)
                                .size(12.0),
                        )
                        .changed()
                    {
                        self.open_when_done = open_done;
                        self.save_pref("open_output_when_done", Value::Bool(open_done));
                    }
                    ui.label(
                        RichText::new("队列下载在整个队列结束后定位一次，不会每本都弹。")
                            .color(FAINT)
                            .size(11.0),
                    );
                    ui.add_space(14.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(12.0);
                    ui.label(RichText::new("界面").color(INK).size(13.0).strong());
                    ui.add_space(6.0);
                    let mut show_star = self.show_star_card;
                    if ui
                        .checkbox(
                            &mut show_star,
                            RichText::new("显示星星提示卡片").color(INK).size(12.0),
                        )
                        .changed()
                    {
                        self.show_star_card = show_star;
                        self.save_pref("show_star_card", Value::Bool(show_star));
                    }
                    ui.label(
                        RichText::new("关闭后侧栏不再显示提示卡片，随时可以在这里打开。")
                            .color(FAINT)
                            .size(11.0),
                    );
                    ui.add_space(14.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(12.0);
                    ui.label(RichText::new("版本与更新").color(INK).size(13.0).strong());
                    ui.label(
                        RichText::new(format!(
                            "当前版本 v{}。检查更新需要联网；覆盖安装会保留导出与登录信息。",
                            env!("CARGO_PKG_VERSION")
                        ))
                        .color(FAINT)
                        .size(12.0),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !self.update_checking,
                                quiet_button("检查更新", 110.0, 34.0),
                            )
                            .clicked()
                        {
                            self.update_checking = true;
                            self.backend.check_update(false);
                            self.set_status("正在检查更新…");
                        }
                        if self.update_checking {
                            ui.spinner();
                            ui.label(RichText::new("正在检查…").color(FAINT).size(12.0));
                        }
                        if self.update_downloading {
                            ui.spinner();
                            ui.label(
                                RichText::new("正在下载安装包…").color(FAINT).size(12.0),
                            );
                        }
                    });
                    if let Some(rel) = self.update_latest.clone() {
                        ui.label(
                            RichText::new(format!("最新版本：v{}", rel.version))
                                .color(MUTED)
                                .size(12.0),
                        );
                    }
                });
            });
    }

    fn open_login_modal(&mut self, ctx: &egui::Context) {
        self.modal = Modal::Login;
        self.login_qr = None;
        self.login_status = "正在获取二维码…".into();
        self.login_otp = String::new();
        self.login_otp_needed = false;
        self.login_manual = false;
        self.login_manual_status = String::new();
        self.start_qr_login(ctx);
    }

    fn open_queue_modal(&mut self) {
        if self.queue.is_empty() {
            self.modal = Modal::Notice {
                title: "队列是空的".into(),
                message: "先勾选左侧的书，再点「加入队列」。".into(),
            };
        } else {
            self.modal = Modal::Queue;
        }
    }

    fn start_qr_login(&mut self, ctx: &egui::Context) {
        if let Some(old) = self.login_handle.take() {
            old.cancel();
        }
        self.login_qr = None;
        self.login_otp_needed = false;
        self.login_otp.clear();
        self.login_status = "正在获取二维码…".into();
        let args = vec!["--login".to_string()];
        let Some(command) = core::worker_command(&args) else {
            self.login_status = "缺少下载组件 WeReadWorker.exe，无法登录。".into();
            return;
        };
        match self.backend.start_login(&command) {
            Some(handle) => self.login_handle = Some(handle),
            None => self.login_status = "无法启动登录组件，请稍后重试。".into(),
        }
        ctx.request_repaint();
    }

    // ------------------------------------------------------------ modals

    fn show_modals(&mut self, ctx: &egui::Context) {
        match std::mem::replace(&mut self.modal, Modal::None) {
            Modal::None => {}
            Modal::Login => {
                let mut close = false;
                let mut restart = false;
                let mut submit_otp = false;
                let mut save_manual = false;
                egui::Window::new("登录微信读书")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(600.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.label(RichText::new("登录微信读书").color(INK).size(22.0).strong());
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new("扫码后凭证只保存在本机，不进入日志或安装包。")
                                .color(MUTED)
                                .size(12.0),
                        );
                        ui.add_space(14.0);
                        hairline(ui, HAIRLINE);
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.radio_value(
                                &mut self.login_manual,
                                false,
                                RichText::new("扫码登录").color(INK).size(13.0),
                            );
                            ui.add_space(20.0);
                            ui.radio_value(
                                &mut self.login_manual,
                                true,
                                RichText::new("手动输入凭证").color(INK).size(13.0),
                            );
                        });
                        ui.add_space(8.0);
                        if !self.login_manual {
                            ui.vertical_centered(|ui| {
                                egui::Frame::NONE
                                    .fill(CARD)
                                    .stroke(Stroke::new(1.0, HAIRLINE))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(248.0, 248.0),
                                            Layout::centered_and_justified(egui::Direction::TopDown),
                                            |ui| {
                                                if let Some(tex) = &self.login_qr {
                                                    ui.add(egui::Image::new(
                                                        egui::load::SizedTexture::new(
                                                            tex.id(),
                                                            Vec2::new(248.0, 248.0),
                                                        ),
                                                    ));
                                                } else {
                                                    ui.label(
                                                        RichText::new(&self.login_status)
                                                            .color(FAINT)
                                                            .size(12.0),
                                                    );
                                                }
                                            },
                                        );
                                    });
                                ui.add_space(4.0);
                                let status = if self.login_status.is_empty() {
                                    "请稍候"
                                } else {
                                    self.login_status.as_str()
                                };
                                ui.label(RichText::new(status).color(MUTED).size(12.0));
                            });
                            if self.login_otp_needed {
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.add_space(
                                        ((ui.available_width() - 274.0) / 2.0).max(0.0),
                                    );
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut self.login_otp)
                                            .hint_text("4 位验证码")
                                            .desired_width(140.0)
                                            .char_limit(4),
                                    );
                                    if resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                    {
                                        submit_otp = true;
                                    }
                                    ui.add_space(8.0);
                                    if primary_button(ui, "提交验证码", 110.0, 34.0, true).clicked()
                                    {
                                        submit_otp = true;
                                    }
                                });
                            }
                            ui.add_space(14.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add(quiet_button("重新获取二维码", 150.0, 34.0))
                                    .clicked()
                                {
                                    restart = true;
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.add(quiet_button("关闭", 90.0, 34.0)).clicked() {
                                        close = true;
                                    }
                                });
                            });
                        } else {
                            egui::Frame::NONE
                                .fill(CARD)
                                .stroke(Stroke::new(1.0, HAIRLINE))
                                .corner_radius(egui::CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(20, 18))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new("API Key（必填）")
                                            .color(INK)
                                            .size(14.0)
                                            .strong(),
                                    );
                                    ui.label(
                                        RichText::new(
                                            "在 weread.qq.com/r/weread-skills 登录后复制，格式为 wrk- 开头。",
                                        )
                                        .color(MUTED)
                                        .size(11.0),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.creds_api_input)
                                            .hint_text("wrk-...")
                                            .password(true)
                                            .desired_width(ui.available_width()),
                                    );
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new("wr_skey（必填）")
                                            .color(INK)
                                            .size(14.0)
                                            .strong(),
                                    );
                                    ui.label(
                                        RichText::new(
                                            "微信读书网页版会话 cookie。没有它可以搜书和看详情，但无法下载章节正文。",
                                        )
                                        .color(MUTED)
                                        .size(11.0),
                                    );
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.creds_skey_input)
                                            .hint_text("wr_skey 的值")
                                            .password(true)
                                            .desired_width(ui.available_width()),
                                    );
                                    if !self.login_manual_status.is_empty() {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(&self.login_manual_status)
                                                .color(RED)
                                                .size(12.0),
                                        );
                                    }
                                    ui.add_space(10.0);
                                    ui.horizontal(|ui| {
                                        if primary_button(ui, "保存并使用", 130.0, 34.0, true)
                                            .clicked()
                                        {
                                            save_manual = true;
                                        }
                                        ui.add_space(8.0);
                                        if ui
                                            .add(quiet_button("取消", 90.0, 34.0))
                                            .clicked()
                                        {
                                            close = true;
                                        }
                                    });
                                });
                        }
                    });
                if submit_otp {
                    let code = self.login_otp.trim().to_string();
                    if code.is_empty() {
                        self.login_status = "请先输入手机上的 4 位验证码。".into();
                    } else if let Some(handle) = &self.login_handle {
                        handle.send_otp(&code);
                        self.login_otp.clear();
                        self.login_otp_needed = false;
                        self.login_status = "正在校验验证码…".into();
                    }
                }
                if save_manual {
                    let api_key = self.creds_api_input.trim().to_string();
                    let skey = self.creds_skey_input.trim().to_string();
                    if api_key.is_empty() {
                        self.login_manual_status = "请填写 API Key。".into();
                    } else if skey.is_empty() {
                        self.login_manual_status =
                            "请填写 wr_skey。缺少它无法下载章节正文。".into();
                    } else {
                        let problem = settings::validate_creds(&api_key, &skey);
                        if !problem.is_empty() {
                            self.login_manual_status = problem;
                        } else {
                            match settings::write_manual_credentials(&api_key, &skey) {
                                Ok(()) => {
                                    self.refresh_credentials();
                                    self.set_status("凭证已保存。请点“检查登录状态”确认。");
                                    self.creds_api_input.clear();
                                    self.creds_skey_input.clear();
                                    self.login_manual_status.clear();
                                    close = true;
                                }
                                Err(e) => {
                                    self.login_manual_status = format!("保存失败：{e}");
                                }
                            }
                        }
                    }
                }
                if restart {
                    self.start_qr_login(ctx);
                }
                if close {
                    if let Some(handle) = self.login_handle.take() {
                        handle.cancel();
                    }
                    self.login_qr = None;
                    self.login_otp.clear();
                    self.creds_api_input.clear();
                    self.creds_skey_input.clear();
                    self.login_otp_needed = false;
                    self.modal = Modal::None;
                } else {
                    self.modal = Modal::Login;
                }
            }
            Modal::Queue => {
                let mut close = false;
                let mut clear = false;
                let mut start = false;
                let mut resume = false;
                let mut remove_idx: Option<usize> = None;
                egui::Window::new(format!("下载队列（{} 本）", self.queue.len()))
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(460.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("queue-modal-scroll")
                            .max_height(260.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (idx, b) in self.queue.iter().enumerate() {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{}. {}",
                                                idx + 1,
                                                if b.title.is_empty() {
                                                    &b.book_id
                                                } else {
                                                    &b.title
                                                }
                                            ))
                                            .color(INK)
                                            .size(12.0),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui
                                                    .add(quiet_button("移除", 56.0, 34.0))
                                                    .clicked()
                                                {
                                                    remove_idx = Some(idx);
                                                }
                                            },
                                        );
                                    });
                                }
                            });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui.add(quiet_button("清空队列", 96.0, 34.0)).clicked() {
                                clear = true;
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.add(quiet_button("关闭", 80.0, 34.0)).clicked() {
                                    close = true;
                                }
                                ui.add_space(8.0);
                                let (text, enabled) = if self.queue_running {
                                    ("下载中…", false)
                                } else if self.queue_paused {
                                    ("继续队列", true)
                                } else {
                                    ("开始队列下载", true)
                                };
                                if primary_button(ui, text, 124.0, 34.0, enabled).clicked() {
                                    if self.queue_paused {
                                        resume = true;
                                    } else {
                                        start = true;
                                    }
                                }
                            });
                        });
                    });
                if clear {
                    if self.queue_running {
                        self.set_status("队列正在运行，先暂停再清空。");
                        self.modal = Modal::Queue;
                    } else {
                        self.queue.clear();
                        self.queue_paused = false;
                        self.queue_results.clear();
                        self.queue_failed.clear();
                        self.set_status("队列已清空。");
                        self.modal = Modal::None;
                    }
                } else if let Some(idx) = remove_idx {
                    if self.queue_running {
                        self.set_status("队列正在运行，先暂停再移除。");
                        self.modal = Modal::Queue;
                    } else if idx < self.queue.len() {
                        let b = self.queue.remove(idx);
                        let label = if b.title.is_empty() {
                            b.book_id.clone()
                        } else {
                            b.title.clone()
                        };
                        self.set_status(format!(
                            "已从队列移除《{}》，队列还剩 {} 本。",
                            label,
                            self.queue.len()
                        ));
                    }
                    if self.queue.is_empty() {
                        self.modal = Modal::Notice {
                            title: "队列是空的".into(),
                            message: "先勾选左侧的书，再点「加入队列」。".into(),
                        };
                    } else {
                        self.modal = Modal::Queue;
                    }
                } else if start {
                    self.start_queue(ctx);
                    self.modal = Modal::None;
                } else if resume {
                    self.queue_paused = false;
                    self.queue_running = true;
                    self.queue_results.clear();
                    self.continue_queue(ctx);
                    self.modal = Modal::None;
                } else if clear || close {
                    self.modal = Modal::None;
                } else {
                    self.modal = Modal::Queue;
                }
            }
            Modal::QueueFailed { message } => {
                let mut close = false;
                let mut retry = false;
                let title = "队列结束（部分未完成）";
                let (accent, tint, icon) = notice_theme(title, &message);
                egui::Window::new(title)
                    .title_bar(false)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(520.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.set_max_width(480.0);
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::new(42.0, 42.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 20.0, tint);
                            ui.painter().circle_stroke(
                                rect.center(),
                                20.0,
                                Stroke::new(1.0, accent),
                            );
                            ui.painter().text(
                                rect.center(),
                                Align2::CENTER_CENTER,
                                icon,
                                FontId::proportional(20.0),
                                accent,
                            );
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.add_space(3.0);
                                ui.label(RichText::new(title).color(INK).size(18.0).strong());
                            });
                        });
                        ui.add_space(12.0);
                        ui.label(RichText::new(&message).color(MUTED).size(13.0));
                        ui.add_space(14.0);
                        hairline(ui, HAIRLINE_SOFT);
                        ui.add_space(10.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), 36.0),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                if primary_button(
                                    ui,
                                    "重试失败项",
                                    124.0,
                                    36.0,
                                    !self.queue.is_empty(),
                                )
                                .clicked()
                                {
                                    retry = true;
                                }
                                ui.add_space(8.0);
                                if ui.add(quiet_button("关闭", 80.0, 34.0)).clicked() {
                                    close = true;
                                }
                            },
                        );
                    });
                if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                if retry {
                    if self.queue.is_empty() {
                        self.set_status("队列是空的，没有可以重试的书。");
                        self.modal = Modal::None;
                    } else if self.jobs.values().any(|j| j.action == JobAction::Export) {
                        self.set_status("当前有下载任务正在运行，请稍后再试。");
                        self.modal = Modal::QueueFailed { message };
                    } else {
                        self.start_queue(ctx);
                        self.modal = Modal::None;
                    }
                } else if !close {
                    self.modal = Modal::QueueFailed { message };
                }
            }
            Modal::OutputDir => {
                let mut close = false;
                let mut save = false;
                let mut reset = false;
                egui::Window::new("下载目录")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(560.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.label(
                            RichText::new("新下载的 EPUB 会保存到这个目录；已有文件不会移动。")
                                .color(MUTED)
                                .size(12.0),
                        );
                        ui.add_space(8.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.output_dir_input)
                                .hint_text("例如 D:\\WeReadExport")
                                .desired_width(ui.available_width().min(520.0)),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            save = true;
                        }
                        if !self.output_dir_error.is_empty() {
                            ui.add_space(6.0);
                            ui.label(RichText::new(&self.output_dir_error).color(RED).size(12.0));
                        }
                        ui.add_space(14.0);
                        hairline(ui, HAIRLINE_SOFT);
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.add(quiet_button("恢复默认", 96.0, 34.0)).clicked() {
                                reset = true;
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if primary_button(ui, "保存", 84.0, 34.0, true).clicked() {
                                    save = true;
                                }
                                ui.add_space(8.0);
                                if ui.add(quiet_button("取消", 80.0, 34.0)).clicked() {
                                    close = true;
                                }
                            });
                        });
                    });
                if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                if save {
                    let result = core::normalize_output_dir_input(&self.output_dir_input)
                        .and_then(|path| prepare_output_dir(&path).map(|_| path));
                    match result {
                        Ok(path) => {
                            self.save_pref(
                                "output_dir",
                                Value::String(path.to_string_lossy().to_string()),
                            );
                            self.output_dir = path;
                            self.exports.clear();
                            self.exports_dirty = true;
                            self.output_dir_error.clear();
                            self.set_status(format!(
                                "下载目录已改为：{}（只影响之后的新下载）",
                                self.output_dir.display()
                            ));
                            self.modal = Modal::None;
                        }
                        Err(e) => {
                            self.output_dir_error = e;
                            self.modal = Modal::OutputDir;
                        }
                    }
                } else if reset {
                    self.prefs.remove("output_dir");
                    core::save_ui_prefs(&self.prefs);
                    self.output_dir = core::default_output_dir();
                    self.exports.clear();
                    self.exports_dirty = true;
                    self.output_dir_input = self.output_dir.to_string_lossy().to_string();
                    self.output_dir_error.clear();
                    self.set_status(format!("下载目录已恢复默认：{}", self.output_dir.display()));
                    self.modal = Modal::None;
                } else if close {
                    self.modal = Modal::None;
                } else {
                    self.modal = Modal::OutputDir;
                }
            }
            Modal::History { export } => {
                let mut close = false;
                let mut submit = false;
                let title = if export {
                    "导出下载记录"
                } else {
                    "导入下载记录"
                };
                egui::Window::new(title)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(560.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.label(
                            RichText::new(if export {
                                "把当前下载记录导出为 JSON 文件，换机或重装后可再导入。"
                            } else {
                                "从 JSON 文件导入下载记录；导入的条目会合并进本机下载记录。"
                            })
                            .color(MUTED)
                            .size(12.0),
                        );
                        ui.add_space(8.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.history_path_input)
                                .hint_text("例如 D:\\history-export.json")
                                .desired_width(ui.available_width().min(520.0)),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submit = true;
                        }
                        if !self.history_error.is_empty() {
                            ui.add_space(6.0);
                            ui.label(RichText::new(&self.history_error).color(RED).size(12.0));
                        }
                        ui.add_space(14.0);
                        hairline(ui, HAIRLINE_SOFT);
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if primary_button(
                                    ui,
                                    if export { "导出" } else { "导入" },
                                    84.0,
                                    34.0,
                                    true,
                                )
                                .clicked()
                                {
                                    submit = true;
                                }
                                ui.add_space(8.0);
                                if ui.add(quiet_button("取消", 80.0, 34.0)).clicked() {
                                    close = true;
                                }
                            });
                        });
                    });
                if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                if submit {
                    let result = normalize_user_path(&self.history_path_input).and_then(|path| {
                        if export {
                            export_history_to(&path)
                                .map(|n| format!("已导出 {n} 条下载记录到：{}", path.display()))
                        } else {
                            import_history_from(&path).map(|n| format!("已导入 {n} 条下载记录。"))
                        }
                    });
                    match result {
                        Ok(message) => {
                            self.history_error.clear();
                            self.set_status(message);
                            self.modal = Modal::None;
                        }
                        Err(e) => {
                            self.history_error = e;
                            self.modal = Modal::History { export };
                        }
                    }
                } else if close {
                    self.modal = Modal::None;
                } else {
                    self.modal = Modal::History { export };
                }
            }
            Modal::Notice { title, message } => {
                let mut close = false;
                let (accent, tint, icon) = notice_theme(&title, &message);
                egui::Window::new(title.clone())
                    .title_bar(false)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(520.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.set_max_width(480.0);
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::new(42.0, 42.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 20.0, tint);
                            ui.painter().circle_stroke(
                                rect.center(),
                                20.0,
                                Stroke::new(1.0, accent),
                            );
                            ui.painter().text(
                                rect.center(),
                                Align2::CENTER_CENTER,
                                icon,
                                FontId::proportional(20.0),
                                accent,
                            );
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.add_space(3.0);
                                ui.label(RichText::new(&title).color(INK).size(18.0).strong());
                            });
                        });
                        ui.add_space(12.0);
                        ui.label(RichText::new(&message).color(MUTED).size(13.0));
                        ui.add_space(14.0);
                        hairline(ui, HAIRLINE_SOFT);
                        ui.add_space(10.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), 36.0),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                if primary_button(ui, "确定", 96.0, 36.0, true).clicked() {
                                    close = true;
                                }
                            },
                        );
                    });
                if ctx
                    .input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter))
                {
                    close = true;
                }
                if !close {
                    self.modal = Modal::Notice { title, message };
                }
            }
            Modal::DeleteExports { rows } => {
                let mut close = false;
                let mut confirm = false;
                let finished: Vec<&ExportRow> = rows.iter().filter(|r| r.kind == "done").collect();
                let others: Vec<&ExportRow> = rows.iter().filter(|r| r.kind != "done").collect();
                let total_mb: f64 = rows.iter().map(|r| r.size_mb).sum();
                let msg = if !finished.is_empty() && !others.is_empty() {
                    format!(
                        "将删除 {} 项，共约 {:.0} MB。\n\n其中 {} 本是已完成的书（EPUB 会永久删除），{} 项是半成品或残留。\n\n继续吗？",
                        rows.len(),
                        total_mb,
                        finished.len(),
                        others.len()
                    )
                } else if !finished.is_empty() {
                    if finished.len() == 1 {
                        format!(
                            "删除《{}》？\n\n它的 EPUB 和全部附带数据会永久删除，无法恢复。\n\n继续吗？",
                            finished[0].name
                        )
                    } else {
                        format!(
                            "删除 {} 本已完成的书？\n\n它们的 EPUB 会永久删除，共约 {:.0} MB，无法恢复。\n\n继续吗？",
                            finished.len(),
                            total_mb
                        )
                    }
                } else {
                    format!(
                        "清理 {} 项半成品或残留，共约 {:.0} MB？\n\n已完成的书不受影响；下次下载同一本书会从头开始，不能续传。\n\n继续吗？",
                        others.len(),
                        total_mb
                    )
                };
                egui::Window::new("确认删除")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(460.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.label(RichText::new(msg).color(MUTED).size(13.0));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("删除").color(Color32::WHITE))
                                        .fill(RED),
                                )
                                .clicked()
                            {
                                confirm = true;
                            }
                            if ui.button("取消").clicked() {
                                close = true;
                            }
                        });
                    });
                if confirm {
                    let mut removed: Vec<String> = Vec::new();
                    let mut failed = 0usize;
                    for row in &rows {
                        let Some(target) = contained_export_path(&row.path, &self.output_dir)
                        else {
                            failed += 1;
                            self.persist_line(
                                0,
                                &format!("[DELETE_FAILED] {}: path outside exports", row.name),
                            );
                            continue;
                        };
                        match fs::remove_dir_all(&target) {
                            Ok(_) => removed.push(row.name.clone()),
                            Err(e) => {
                                failed += 1;
                                self.persist_line(
                                    0,
                                    &format!("[DELETE_FAILED] {}: {}", row.name, e),
                                );
                            }
                        }
                    }
                    if !removed.is_empty() {
                        self.persist_line(
                            0,
                            &format!(
                                "[DELETE] removed {} export folder(s): {}",
                                removed.len(),
                                removed.join(", ")
                            ),
                        );
                    }
                    self.exports_dirty = true;
                    self.exports = scan_exports(&self.output_dir);
                    if failed > 0 {
                        self.set_status(format!(
                            "已删除 {} 项，{} 项删除失败（可能仍被占用），详见技术日志。",
                            removed.len(),
                            failed
                        ));
                    } else {
                        self.set_status(format!(
                            "已删除 {} 项，回收约 {:.0} MB。",
                            removed.len(),
                            total_mb
                        ));
                    }
                    self.modal = Modal::None;
                } else if !close {
                    self.modal = Modal::DeleteExports { rows };
                }
            }
            Modal::DeleteThoughts { name, path } => {
                let mut close = false;
                let mut confirm = false;
                egui::Window::new("删除想法数据")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(460.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        let mb = fs::metadata(path.join("reviews.jsonl"))
                            .map(|m| m.len() as f64 / 1_048_576.0)
                            .unwrap_or(0.0)
                            + fs::read_dir(&path)
                                .ok()
                                .map(|it| {
                                    it.flatten()
                                        .filter(|e| {
                                            e.file_name()
                                                .to_str()
                                                .map(|n| n.ends_with(".weread.zip"))
                                                .unwrap_or(false)
                                        })
                                        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
                                        .sum::<u64>()
                                })
                                .unwrap_or(0)
                                as f64
                                / 1_048_576.0;
                        ui.label(RichText::new(format!(
                            "删除《{name}》的想法数据（约 {mb:.0} MB）？\n\nEPUB 正文和划线会完整保留，只丢想法正文与打包副本；\n之后选「注释和想法」重新下载可以再取回。\n\n继续吗？"
                        )).color(MUTED).size(13.0));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("删除").color(Color32::WHITE))
                                        .fill(RED),
                                )
                                .clicked()
                            {
                                confirm = true;
                            }
                            if ui.button("取消").clicked() {
                                close = true;
                            }
                        });
                    });
                if confirm {
                    let mut removed = 0usize;
                    let mut total = 0u64;
                    let Some(safe_dir) = contained_export_path(&path, &self.output_dir) else {
                        self.persist_line(0, "[DELETE_FAILED] thoughts path outside exports");
                        self.modal = Modal::None;
                        return;
                    };
                    let reviews = safe_dir.join("reviews.jsonl");
                    if let Ok(meta) = fs::symlink_metadata(&reviews) {
                        if meta.file_type().is_file() {
                            total += meta.len();
                            if fs::remove_file(&reviews).is_ok() {
                                removed += 1;
                            }
                        }
                    }
                    if let Ok(entries) = fs::read_dir(&safe_dir) {
                        for entry in entries.flatten() {
                            let p = entry.path();
                            let is_regular =
                                entry.file_type().map(|t| t.is_file()).unwrap_or(false);
                            if is_regular
                                && p.file_name()
                                    .and_then(|s| s.to_str())
                                    .map(|n| n.ends_with(".weread.zip"))
                                    .unwrap_or(false)
                            {
                                total += entry.metadata().map(|m| m.len()).unwrap_or(0);
                                if fs::remove_file(&p).is_ok() {
                                    removed += 1;
                                }
                            }
                        }
                    }
                    let _ = removed;
                    self.set_status(format!(
                        "已删除《{name}》的想法数据，回收约 {:.0} MB，EPUB 保留。",
                        total as f64 / 1_048_576.0
                    ));
                    self.exports_dirty = true;
                    self.exports = scan_exports(&self.output_dir);
                    self.modal = Modal::None;
                } else if !close {
                    self.modal = Modal::DeleteThoughts { name, path };
                }
            }
            Modal::Logout => {
                let mut choice: Option<&str> = None;
                let mut close = false;
                egui::Window::new("退出登录")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(480.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.label(RichText::new(
                            "仅退出会话：删除扫码 cookie（session-cookies.json），api_key 保留，下次打开直接可用。\n\n彻底清除：两个凭证文件都删，下次需要重新扫码并重抄一次 api_key。",
                        ).color(MUTED).size(13.0));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("仅退出会话").clicked() {
                                choice = Some("session");
                            }
                            if ui.button("彻底清除").clicked() {
                                choice = Some("all");
                            }
                            if ui.button("取消").clicked() {
                                close = true;
                            }
                        });
                    });
                if let Some(scope) = choice {
                    let removed = if scope == "all" {
                        settings::clear_all_credentials()
                    } else {
                        settings::clear_session()
                    };
                    self.has_session = settings::has_saved_session();
                    self.refresh_credentials();
                    if removed {
                        if scope == "all" {
                            self.set_status(
                                "已彻底清除本地凭证。下次启动需重新扫码 + 重抄一次 api_key。",
                            );
                            self.persist_line(0, "[LOGOUT] session-cookies.json and weread-live-settings.lua removed by the user");
                        } else {
                            self.set_status(
                                "已退出登录：扫码会话已删除，api_key 保留，下次打开直接可用。",
                            );
                            self.persist_line(
                                0,
                                "[LOGOUT] session-cookies.json removed; api_key kept",
                            );
                        }
                    } else if scope == "session" {
                        self.set_status("没有可清除的登录会话，或清除失败；请检查文件权限后重试。");
                    } else {
                        self.set_status("没有可清除的本地凭证，或清除失败；请检查文件权限。");
                    }
                    self.modal = Modal::None;
                } else if !close {
                    self.modal = Modal::Logout;
                }
            }
            Modal::Update { release } => {
                let mut close = false;
                let mut download = false;
                let notes = release.notes.clone();
                egui::Window::new(format!("发现新版本 v{}", release.version))
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .default_width(520.0)
                    .frame(dialog_frame())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "当前版本 v{}，最新版本 v{}。",
                                env!("CARGO_PKG_VERSION"),
                                release.version
                            ))
                            .color(MUTED)
                            .size(12.0),
                        );
                        if !notes.is_empty() {
                            egui::ScrollArea::vertical()
                                .max_height(160.0)
                                .show(ui, |ui| {
                                    release_notes_ui(ui, &notes);
                                });
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if primary_button(ui, "下载并更新", 110.0, 34.0, true).clicked() {
                                download = true;
                            }
                            if ui.add(quiet_button("稍后", 80.0, 34.0)).clicked() {
                                close = true;
                            }
                        });
                    });
                if download {
                    let busy = self.queue_running || self.current_export_job.is_some();
                    if busy {
                        self.modal = Modal::Notice {
                            title: "更新".into(),
                            message: "当前有下载任务在运行，请等队列结束或暂停后再更新。".into(),
                        };
                    } else if !updater::release_is_verified(&release) {
                        self.modal = Modal::Notice {
                            title: "更新".into(),
                            message: "更新信息未通过校验（来源或 SHA-256 无效），已拒绝下载。"
                                .into(),
                        };
                    } else {
                        self.update_downloading = true;
                        self.backend.download_update(
                            release.setup_url.clone(),
                            release.version.clone(),
                            release.setup_sha256.clone(),
                        );
                        self.set_status(format!("正在下载 v{} 安装包…", release.version));
                        self.modal = Modal::None;
                    }
                } else if !close {
                    self.modal = Modal::Update { release };
                }
            }
        }
    }

    // ------------------------------------------------------------ queue

    fn enqueue_checked(&mut self) {
        let mut added = 0usize;
        let rows = self.results.clone();
        for row in rows {
            if self.checked.contains(&row.book_id)
                && !self.queue.iter().any(|q| q.book_id == row.book_id)
                && !self
                    .queue_current
                    .as_ref()
                    .map(|q| q.book_id == row.book_id)
                    .unwrap_or(false)
            {
                self.queue.push(row);
                added += 1;
            }
        }
        self.checked.clear();
        if added > 0 {
            self.set_status(format!(
                "已加入队列：{added} 本，队列共 {} 本。",
                self.queue.len()
            ));
        } else {
            self.set_status("勾选的书籍已经在队列里了。");
        }
    }

    fn start_queue(&mut self, ctx: &egui::Context) {
        if self.jobs.values().any(|j| j.action == JobAction::Export) {
            self.set_status("当前有下载任务正在运行。");
            return;
        }
        if self.queue.is_empty() {
            self.set_status("队列为空。");
            return;
        }
        self.queue_running = true;
        self.queue_paused = false;
        self.queue_pause_requested = false;
        self.queue_results.clear();
        self.queue_failed.clear();
        self.continue_queue(ctx);
    }

    fn continue_queue(&mut self, ctx: &egui::Context) {
        if self.queue.is_empty() {
            self.queue_running = false;
            self.queue_current = None;
            return;
        }
        let next = self.queue.remove(0);
        self.queue_current = Some(next.clone());
        self.selected = Some(next.clone());
        self.set_status(format!(
            "队列继续：开始下载《{}》（剩余 {} 本）。",
            next.title,
            self.queue.len()
        ));
        self.start_export_for(&next, ctx);
        if self.current_export_job.is_none() {
            // failed to start (missing worker/credentials)
            self.queue.insert(0, next);
            self.queue_running = false;
            self.queue_current = None;
        }
    }
}

impl App {
    /// 离屏截图工具专用：用合成数据构造一个 App。
    /// 不读取真实凭证、不扫描本机目录、不启动 worker、不发任何网络请求。
    pub fn demo_app(ctx: &egui::Context, page: Page) -> Self {
        setup_fonts(ctx);
        setup_visuals(ctx);
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx); // 事件队列恒为空，drain_events 在截图帧里是空操作。
        let book = |id: &str, title: &str, author: &str, cat: &str, rating: &str| BookRow {
            book_id: id.to_string(),
            title: title.to_string(),
            author: author.to_string(),
            cover: String::new(),
            new_rating: rating.to_string(),
            new_rating_count: "1024".to_string(),
            category: cat.to_string(),
        };
        let books = vec![
            book(
                "12000001",
                "山海旧闻",
                "示例作者甲",
                "文学-当代小说",
                "8.62",
            ),
            book("12000002", "长夜行记", "示例作者乙", "悬疑-推理", "8.15"),
            book("12000003", "星野随笔", "示例作者丙", "文学-散文", "7.94"),
        ];
        let mut detail = Map::new();
        detail.insert("bookId".into(), Value::String("12000001".into()));
        detail.insert("title".into(), Value::String("山海旧闻".into()));
        detail.insert("author".into(), Value::String("示例作者甲".into()));
        detail.insert("category".into(), Value::String("文学-当代小说".into()));
        detail.insert("publisher".into(), Value::String("示例出版社".into()));
        detail.insert("newRating".into(), Value::String("8.62".into()));
        detail.insert("newRatingCount".into(), Value::String("1024".into()));
        detail.insert(
            "intro".into(),
            Value::String(
                "这是一段用于界面说明的示例简介。故事从一座海边小城开始，沿着旧报纸上的线索一路向北，把几代人的记忆重新串在一起。文中人物与地名均为示例，不对应任何真实作品。"
                    .into(),
            ),
        );
        let root = PathBuf::from(r"C:\Users\Public\WeReadDemo");
        let output_dir = root.join("exports");
        let cover = |title: &str, rgb: [u8; 3]| {
            let img = egui::ColorImage::new(
                [72, 96],
                vec![egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]); 72 * 96],
            );
            let tex = ctx.load_texture(
                format!("demo-cover-{title}"),
                img,
                egui::TextureOptions::LINEAR,
            );
            let _ = title;
            tex
        };
        let mut covers = HashMap::new();
        covers.insert("12000001".to_string(), cover("山海旧闻", [46, 92, 122]));
        covers.insert("12000002".to_string(), cover("长夜行记", [92, 62, 108]));
        covers.insert("12000003".to_string(), cover("星野随笔", [58, 104, 70]));
        let exports = vec![
            ExportRow {
                name: "山海旧闻-12000001".into(),
                book_id: "12000001".into(),
                size_mb: 4.2,
                mtime: UNIX_EPOCH + std::time::Duration::from_secs(1_770_000_000),
                kind: "done".into(),
                path: root.join("exports").join("山海旧闻-12000001"),
            },
            ExportRow {
                name: "长夜行记-12000002".into(),
                book_id: "12000002".into(),
                size_mb: 7.1,
                mtime: UNIX_EPOCH + std::time::Duration::from_secs(1_769_900_000),
                kind: "done".into(),
                path: root.join("exports").join("长夜行记-12000002"),
            },
        ];
        App {
            backend: service::dry_backend(),
            rx,
            page,
            status: "书籍详情已加载。请核对封面、书名和作者后再下载。".to_string(),
            auth_text: "登录有效".to_string(),
            auth_ok: true,
            silent_auth_pending: false,
            auth_recheck_at: Instant::now() + AUTH_RECHECK_INTERVAL,
            search_query: "示例关键词".to_string(),
            results: books.clone(),
            search_done: true,
            page_index: 0,
            selected: Some(books[0].clone()),
            book_info: detail,
            info_loaded: true,
            covers,
            cover_requested: HashSet::new(),
            checked: HashSet::new(),
            queue: vec![books[1].clone()],
            queue_running: false,
            queue_paused: false,
            queue_current: None,
            queue_pause_requested: false,
            queue_results: Vec::new(),
            queue_failed: Vec::new(),
            pending_export_after_probe: None,
            verify_report: Vec::new(),
            next_job: 1,
            jobs: HashMap::new(),
            current_export_job: None,
            progress: 0.0,
            last_artifact: None,
            last_failure: false,
            last_failure_status: None,
            last_unresolved: false,
            omissions: None,
            prefs: Map::new(),
            annotation_mode: "注释和想法".to_string(),
            translation_mode: "双语".to_string(),
            underline_marks: true,
            open_when_done: false,
            jobs_pref: 1,
            show_star_card: true,
            raw_log: Vec::new(),
            run_log: Vec::new(),
            shelf_rows: books.clone(),
            shelf_loading: false,
            shelf_loaded: true,
            creds_ok: true,
            has_api_key: true,
            has_session: true,
            account_name: "示例账号".to_string(),
            creds_api_input: String::new(),
            creds_skey_input: String::new(),
            creds_error: String::new(),
            exports,
            exports_dirty: false,
            output_dir,
            output_dir_input: String::new(),
            output_dir_error: String::new(),
            history_path_input: String::new(),
            history_error: String::new(),
            modal: Modal::None,
            login_qr: None,
            login_status: String::new(),
            login_otp_needed: false,
            login_otp: String::new(),
            login_handle: None,
            login_manual: false,
            login_manual_status: String::new(),
            update_latest: None,
            update_checking: false,
            update_downloading: false,
            footer_height: 280.0,
        }
    }

    /// 渲染一帧界面。eframe 主程序与离屏截图工具共用这条路径，保证截图与正式界面一致。
    pub fn paint(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.drain_events(&ctx);
        self.maybe_periodic_auth_check(&ctx);
        egui::Panel::left("sidebar")
            .exact_size(216.0)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(SIDE_BG))
            .show(ui, |ui| self.sidebar(ui));
        if self.page == Page::Workshop {
            let mut measured = 0.0f32;
            egui::Panel::bottom("workshop-footer")
                .resizable(false)
                .show_separator_line(false)
                .exact_size(self.footer_height)
                .frame(egui::Frame::NONE.fill(BG).inner_margin(egui::Margin {
                    left: 24,
                    right: 24,
                    top: 10,
                    bottom: 10,
                }))
                .show(ui, |ui| {
                    let resp = card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.export_panel(ui, &ctx);
                    });
                    measured = resp.response.rect.height() + 20.0;
                });
            if (measured - self.footer_height).abs() > 0.5 && measured > 1.0 {
                self.footer_height = measured.max(150.0);
                ctx.request_repaint();
            }
        }
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(BG).inner_margin(egui::Margin {
                left: 24,
                right: 24,
                top: 10,
                bottom: 10,
            }))
            .show(ui, |ui| match self.page {
                Page::Workshop => self.workshop_page(&ctx, ui),
                Page::Shelf => self.shelf_page(&ctx, ui),
                Page::Downloads => self.downloads_page(ui),
                Page::RunLog => self.runlog_page(ui),
                Page::Storage => self.storage_page(ui),
                Page::Settings => self.settings_page(&ctx, ui),
            });
        self.show_modals(&ctx);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.paint(ui);
    }
}

// ------------------------------------------------------------ helpers

// 侧栏背景：同色系极轻渐变（顶部 #2A3644 → 中部 #27323F → 底部 #24303C，亮度差约 4%）。
// 用多条细色带叠出渐变；画在最底层，后续内容覆盖其上。
fn paint_side_gradient(ui: &egui::Ui) {
    let rect = ui.max_rect();
    let top = Color32::from_rgb(0x2A, 0x36, 0x44);
    let mid = Color32::from_rgb(0x27, 0x32, 0x3F);
    let bot = Color32::from_rgb(0x24, 0x30, 0x3C);
    let steps = 48;
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        let c = if t < 0.55 {
            lerp_color(top, mid, t / 0.55)
        } else {
            lerp_color(mid, bot, (t - 0.55) / 0.45)
        };
        let y0 = rect.top() + rect.height() * i as f32 / steps as f32;
        let y1 = rect.top() + rect.height() * (i + 1) as f32 / steps as f32;
        ui.painter().rect_filled(
            egui::Rect::from_min_max(egui::pos2(rect.left(), y0), egui::pos2(rect.right(), y1)),
            0.0,
            c,
        );
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgb(
        (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t).round() as u8,
        (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t).round() as u8,
        (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t).round() as u8,
    )
}

// 侧栏线性图标：用 painter 画统一 1.6px 线条，避免字体字符大小/风格不一。
fn draw_nav_icon(ui: &mut egui::Ui, page: Page, active: bool) {
    let size = 18.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(size, size), egui::Sense::hover());
    let color = if active { SIDE_ICON_ON } else { SIDE_TXT };
    let stroke = Stroke::new(1.6, color);
    let c = rect.center();
    let h = size * 0.5;
    match page {
        Page::Workshop => {
            // 四宫格
            for (ox, oy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let r = egui::Rect::from_center_size(
                    c + Vec2::new(ox * 4.5, oy * 4.5),
                    Vec2::new(6.0, 6.0),
                );
                ui.painter()
                    .rect_stroke(r, 1.5, stroke, egui::StrokeKind::Middle);
            }
        }
        Page::Shelf => {
            // 书本：两页 + 书脊
            let r = egui::Rect::from_center_size(c, Vec2::new(h * 1.5, h * 1.7));
            ui.painter()
                .rect_stroke(r, 1.5, stroke, egui::StrokeKind::Middle);
            ui.painter().line_segment(
                [
                    c + Vec2::new(-r.width() * 0.28, -r.height() * 0.5),
                    c + Vec2::new(-r.width() * 0.28, r.height() * 0.5),
                ],
                stroke,
            );
        }
        Page::Downloads => {
            // 向下箭头落入托盘
            ui.painter().line_segment(
                [c + Vec2::new(0.0, -h * 0.85), c + Vec2::new(0.0, h * 0.3)],
                stroke,
            );
            ui.painter().line_segment(
                [c + Vec2::new(-4.0, h * 0.05), c + Vec2::new(0.0, h * 0.4)],
                stroke,
            );
            ui.painter().line_segment(
                [c + Vec2::new(4.0, h * 0.05), c + Vec2::new(0.0, h * 0.4)],
                stroke,
            );
            ui.painter().line_segment(
                [c + Vec2::new(-6.0, h * 0.75), c + Vec2::new(6.0, h * 0.75)],
                stroke,
            );
        }
        Page::RunLog => {
            // 列表三行
            for oy in [-5.0, 0.0, 5.0] {
                ui.painter()
                    .line_segment([c + Vec2::new(-6.0, oy), c + Vec2::new(6.0, oy)], stroke);
            }
        }
        Page::Storage => {
            // 两个磁盘条
            for oy in [-4.0, 4.0] {
                let r = egui::Rect::from_center_size(c + Vec2::new(0.0, oy), Vec2::new(13.0, 6.0));
                ui.painter()
                    .rect_stroke(r, 1.5, stroke, egui::StrokeKind::Middle);
            }
        }
        Page::Settings => {
            // 齿轮：外圈 + 中心圆 + 四根齿
            ui.painter().circle_stroke(c, h * 0.5, stroke);
            ui.painter().circle_stroke(c, h * 0.18, stroke);
            for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                ui.painter().line_segment(
                    [
                        c + Vec2::new(dx * h * 0.55, dy * h * 0.55),
                        c + Vec2::new(dx * h * 0.9, dy * h * 0.9),
                    ],
                    stroke,
                );
            }
        }
    }
}

// 登录检查失败时给状态牌用哪个词：只有明确的凭证/会话问题才显示「需要登录」，
// 网络/连接失败和缺组件都显示「检查失败」，避免误导用户去重扫。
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

// 侧栏底部 Star 卡片（样式 1）：可在设置里关闭。
fn star_card(ui: &mut egui::Ui) {
    egui::Frame::NONE
        .fill(Color32::from_rgb(0x2F, 0x3D, 0x4B))
        .stroke(Stroke::new(1.0, SIDE_SEP))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("用得顺手的话，\n留颗小星星给我 ⭐")
                        .color(SIDE_TXT)
                        .size(11.0)
                        .line_height(Some(16.0)),
                );
                ui.add_space(6.0);
            });
            let w = ui.available_width();
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("去 GitHub 点个 Star")
                            .color(Color32::WHITE)
                            .size(11.0),
                    )
                    .fill(ACCENT)
                    .stroke(Stroke::NONE)
                    .min_size(Vec2::new(w, 26.0)),
                )
                .clicked()
            {
                open_url("https://github.com/nianqianha/WeReadDownloader");
            }
        });
}

// Star 卡片块高度（Frame 内边距 20 + 两行文字 32 + 间距 6 + 按钮 26 + 间距与描边余量）。
const STAR_CARD_BLOCK_H: f32 = 100.0;

// 把 Star 卡片推到侧栏底部，离底部留约 10px；小窗口时退回 6px 间距，避免卡片被裁。
fn place_star_card(ui: &mut egui::Ui) {
    let avail = ui.available_height();
    if avail > STAR_CARD_BLOCK_H + 10.0 {
        ui.add_space(avail - STAR_CARD_BLOCK_H - 10.0);
    } else {
        ui.add_space(6.0);
    }
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - 14.0).max(1.0));
            star_card(ui);
        });
    });
}

fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, HAIRLINE))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(16))
}

fn dialog_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, SKY_SOFT))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::same(20))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(45),
        })
}

// GitHub Release 的正文是 Markdown。直接把它塞进一个 Label 会把 `###`、`-`、`**`
// 原样显示；这里渲染发布说明常用的子集：标题、列表、**粗体**、`代码`、[文字](链接)。
fn release_notes_ui(ui: &mut egui::Ui, notes: &str) {
    let mut first = true;
    for raw in notes.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !first {
            ui.add_space(2.0);
        }
        first = false;
        if let Some(heading) = md_heading(trimmed) {
            let mut job = egui::text::LayoutJob::default();
            append_inline_md(&mut job, heading, 13.0, INK);
            ui.add(egui::Label::new(job));
            ui.add_space(2.0);
            continue;
        }
        let mut job = egui::text::LayoutJob::default();
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            job.append(
                "• ",
                0.0,
                egui::TextFormat {
                    font_id: FontId::proportional(12.0),
                    color: MUTED,
                    ..Default::default()
                },
            );
            append_inline_md(&mut job, rest, 12.0, MUTED);
        } else {
            append_inline_md(&mut job, trimmed, 12.0, MUTED);
        }
        ui.add(egui::Label::new(job));
    }
}

// `### 标题` → `标题`；不是标题行返回 None。
fn md_heading(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if hashes > 0 && line.chars().nth(hashes) == Some(' ') {
        Some(line[hashes..].trim_start())
    } else {
        None
    }
}

// 行内 Markdown：**粗体**、`代码`、[文字](链接) 转成 egui 的 LayoutJob 片段；
// 其它字符原样保留。只做发布说明用得到的子集。
fn append_inline_md(job: &mut egui::text::LayoutJob, text: &str, size: f32, color: Color32) {
    let plain = |job: &mut egui::text::LayoutJob, s: &str| {
        job.append(
            s,
            0.0,
            egui::TextFormat {
                font_id: FontId::proportional(size),
                color,
                ..Default::default()
            },
        );
    };
    let mut rest = text;
    while !rest.is_empty() {
        let next = [rest.find("**"), rest.find('`'), rest.find('[')]
            .into_iter()
            .flatten()
            .min();
        let Some(pos) = next else {
            plain(job, rest);
            break;
        };
        if pos > 0 {
            plain(job, &rest[..pos]);
        }
        let tail = &rest[pos..];
        if let Some(after) = tail.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                job.append(
                    &after[..end],
                    0.0,
                    egui::TextFormat {
                        font_id: FontId::proportional(size),
                        color: INK,
                        ..Default::default()
                    },
                );
                rest = &after[end + 2..];
                continue;
            }
        } else if let Some(after) = tail.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                job.append(
                    &after[..end],
                    0.0,
                    egui::TextFormat {
                        font_id: FontId::monospace(size - 1.0),
                        color: INK,
                        background: SUNKEN,
                        ..Default::default()
                    },
                );
                rest = &after[end + 1..];
                continue;
            }
        } else if let Some(after) = tail.strip_prefix('[') {
            if let Some(mid) = after.find("](") {
                let after_url = &after[mid + 2..];
                if let Some(end) = after_url.find(')') {
                    job.append(
                        &after[..mid],
                        0.0,
                        egui::TextFormat {
                            font_id: FontId::proportional(size),
                            color: SKY,
                            underline: Stroke::new(1.0, SKY),
                            ..Default::default()
                        },
                    );
                    rest = &after_url[end + 1..];
                    continue;
                }
            }
        }
        // 不完整的标记按普通字符处理，保证循环前进。
        let ch_len = tail.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        plain(job, &tail[..ch_len]);
        rest = &tail[ch_len..];
    }
}

fn notice_theme(title: &str, message: &str) -> (Color32, Color32, &'static str) {
    let text = format!("{title} {message}");
    let bad = text.contains("失败")
        || text.contains("未完成")
        || text.contains("错误")
        || text.contains("无法");
    let good = text.contains("成功")
        || text.contains("完成")
        || text.contains("最新")
        || text.contains("就绪");
    if bad {
        (RED, RED_TINT, "!")
    } else if good {
        (ACCENT, ACCENT_TINT, "✓")
    } else {
        (SKY, SKY_TINT, "i")
    }
}

fn hairline(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, color);
}

fn numeral_badge(ui: &mut egui::Ui, numeral: &str) {
    egui::Frame::NONE
        .fill(ACCENT_TINT)
        .corner_radius(egui::CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(numeral).color(ACCENT).size(12.0).strong());
        });
}

fn section_head(ui: &mut egui::Ui, numeral: &str, title: &str) {
    ui.horizontal(|ui| {
        numeral_badge(ui, numeral);
        ui.add_space(2.0);
        ui.label(RichText::new(title).color(INK).size(15.0).strong());
    });
    ui.add_space(4.0);
    hairline(ui, HAIRLINE);
    ui.add_space(6.0);
}

fn page_header(ui: &mut egui::Ui, title: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(4.0, 18.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(2), ACCENT);
        ui.add_space(2.0);
        ui.label(RichText::new(title).color(INK).size(18.0).strong());
    });
    ui.add_space(8.0);
    hairline(ui, HAIRLINE);
    ui.add_space(14.0);
}

fn quiet_button(text: impl Into<String>, width: f32, height: f32) -> egui::Button<'static> {
    // 不覆盖 fill/stroke：让全局 hover/active 配色生效，界面才有反馈。
    egui::Button::new(RichText::new(text.into()).color(MUTED).size(13.0))
        .min_size(Vec2::new(width, height))
}

fn primary_button(
    ui: &mut egui::Ui,
    text: impl Into<String>,
    width: f32,
    height: f32,
    enabled: bool,
) -> egui::Response {
    let text = text.into();
    ui.scope(|ui| {
        let widgets = &mut ui.style_mut().visuals.widgets;
        widgets.inactive.weak_bg_fill = ACCENT;
        widgets.inactive.bg_fill = ACCENT;
        widgets.inactive.bg_stroke = Stroke::NONE;
        widgets.hovered.weak_bg_fill = ACCENT_HOVER;
        widgets.hovered.bg_fill = ACCENT_HOVER;
        widgets.hovered.bg_stroke = Stroke::NONE;
        widgets.active.weak_bg_fill = ACCENT_HOVER;
        widgets.active.bg_fill = ACCENT_HOVER;
        widgets.active.bg_stroke = Stroke::NONE;
        ui.add_enabled(
            enabled,
            egui::Button::new(RichText::new(text).color(Color32::WHITE).size(13.0))
                .min_size(Vec2::new(width, height)),
        )
    })
    .inner
}

fn stat_box(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    egui::Frame::NONE
        .fill(SUNKEN)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                ui.label(RichText::new(label).color(FAINT).size(11.0));
                ui.add_space(2.0);
                ui.label(RichText::new(value).color(color).size(17.0).strong());
            });
        });
}

fn cover_box(ui: &mut egui::Ui, tex: Option<&egui::TextureHandle>, size: Vec2) {
    if let Some(tex) = tex {
        ui.add(egui::Image::new(egui::load::SizedTexture::new(
            tex.id(),
            size,
        )));
    } else {
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().rect_filled(rect, 8.0, SUNKEN);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            "封面",
            FontId::proportional(11.0),
            FAINT,
        );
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

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\Deng.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            if bytes.is_empty() {
                continue;
            }
            fonts.font_data.insert(
                "cjk".to_string(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                list.insert(0, "cjk".to_string());
            }
            if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                list.push("cjk".to_string());
            }
            break;
        }
    }
    // 微软雅黑缺 ⭐/▤/⚠/◔/⌫/✓ 这类符号；补 Segoe UI Symbol 做后备字体，
    // 只在前面字体缺字时使用，避免界面里出现豆腐块。
    if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\seguisym.ttf") {
        if !bytes.is_empty() {
            fonts.font_data.insert(
                "symbols".to_string(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                if let Some(list) = fonts.families.get_mut(&family) {
                    list.push("symbols".to_string());
                }
            }
        }
    }
    ctx.set_fonts(fonts);
}

fn setup_visuals(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Light);
    ctx.all_styles_mut(|style| {
        style.visuals = egui::Visuals::light();
        style.visuals.panel_fill = BG;
        style.visuals.window_fill = CARD;
        style.visuals.window_stroke = Stroke::new(1.0, HAIRLINE);
        style.visuals.faint_bg_color = SUNKEN;
        style.visuals.extreme_bg_color = SUNKEN;
        style.visuals.hyperlink_color = SKY;
        style.visuals.selection.bg_fill = SKY_TINT;
        style.visuals.selection.stroke = Stroke::new(1.0, SKY);
        let radius = egui::CornerRadius::same(8);
        let w = &mut style.visuals.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
        w.inactive.bg_fill = CARD;
        w.inactive.weak_bg_fill = CARD;
        w.inactive.bg_stroke = Stroke::new(1.0, QUIET_BORDER);
        w.inactive.fg_stroke = Stroke::new(1.0, INK);
        w.inactive.corner_radius = radius;
        w.hovered.bg_fill = ACCENT_TINT;
        w.hovered.weak_bg_fill = ACCENT_TINT;
        w.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
        w.hovered.fg_stroke = Stroke::new(1.5, INK);
        w.hovered.corner_radius = radius;
        w.active.bg_fill = SKY_TINT;
        w.active.weak_bg_fill = SKY_TINT;
        w.active.bg_stroke = Stroke::new(1.0, SKY);
        w.active.fg_stroke = Stroke::new(1.5, INK);
        w.active.corner_radius = radius;
        w.open.bg_fill = SKY_TINT;
        w.open.weak_bg_fill = SKY_TINT;
        w.open.bg_stroke = Stroke::new(1.0, SKY);
        w.open.corner_radius = radius;
        style.visuals.override_text_color = Some(INK);
        style.spacing.item_spacing = Vec2::new(8.0, 7.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
    });
}

fn fmt_time(t: SystemTime) -> String {
    let dur = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(dur.as_secs() as i64, 0)
        .unwrap_or_else(chrono::Utc::now)
        .with_timezone(&Local);
    dt.format("%Y-%m-%d %H:%M").to_string()
}

fn contained_export_path(path: &Path, output_root: &Path) -> Option<PathBuf> {
    let root = fs::canonicalize(output_root).ok()?;
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let real = fs::canonicalize(path).ok()?;
    if real != root && real.starts_with(&root) {
        Some(path.to_path_buf())
    } else {
        None
    }
}

fn prepare_output_dir(path: &Path) -> Result<(), String> {
    if path.exists() && !path.is_dir() {
        return Err("这个路径不是文件夹，请换一个目录。".into());
    }
    fs::create_dir_all(path).map_err(|e| format!("无法创建或访问该目录：{e}"))?;
    if !path.is_dir() {
        return Err("这个路径不是文件夹，请换一个目录。".into());
    }
    Ok(())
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

fn dir_size(path: &Path) -> u64 {
    dir_size_bounded(path, 16)
}

fn dir_size_bounded(path: &Path, depth: u8) -> u64 {
    let mut budget = 20_000u32;
    dir_size_walk(path, depth, &mut budget)
}

fn dir_size_walk(path: &Path, depth: u8, budget: &mut u32) -> u64 {
    if depth == 0 || *budget == 0 {
        return 0;
    }
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                total += dir_size_walk(&entry.path(), depth - 1, budget);
            } else if kind.is_file() {
                if let Ok(meta) = entry.metadata() {
                    total += meta.len();
                }
            }
        }
    }
    total
}

fn scan_exports(output_root: &Path) -> Vec<ExportRow> {
    let root = output_root;
    let mut rows = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return rows;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() || !kind.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let size = dir_size(&path);
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH + std::time::Duration::from_secs(0));
        let has_epub = fs::read_dir(&path).ok().is_some_and(|it| {
            it.flatten().any(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .map(|x| x.eq_ignore_ascii_case("epub"))
                    .unwrap_or(false)
            })
        });
        let kind = if name.ends_with(".work") {
            "partial"
        } else if name.starts_with("_stale-") {
            "stale"
        } else if has_epub {
            "done"
        } else {
            "failed"
        };
        rows.push(ExportRow {
            name,
            book_id: String::new(),
            size_mb: size as f64 / 1_048_576.0,
            mtime,
            kind: kind.to_string(),
            path,
        });
        if let Some(last) = rows.last_mut() {
            last.book_id = export_book_id(&last.name);
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.mtime));
    rows
}

fn export_book_id(name: &str) -> String {
    let base = name.strip_suffix(".work").unwrap_or(name);
    let base = base.strip_prefix("_stale-").unwrap_or(base);
    let Some((_, tail)) = base.rsplit_once('-') else {
        return String::new();
    };
    if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
        tail.to_string()
    } else {
        String::new()
    }
}

fn default_history_path() -> PathBuf {
    core::private_dir().join("history-export.json")
}

fn imported_history_path() -> PathBuf {
    core::private_dir().join("history-imported.json")
}

fn history_to_value(entries: &[HistoryEntry]) -> Value {
    let items: Vec<Value> = entries
        .iter()
        .map(|e| {
            serde_json::json!({
                "time": e.stamp,
                "bookId": e.book_id,
                "title": e.title,
                "line": e.line,
            })
        })
        .collect();
    serde_json::json!({"version": 1, "entries": items})
}

fn parse_history_value(value: &Value) -> Vec<HistoryEntry> {
    let mut out = Vec::new();
    let Some(items) = value.get("entries").and_then(|v| v.as_array()) else {
        return out;
    };
    for item in items {
        let stamp = item
            .get("time")
            .or_else(|| item.get("stamp"))
            .and_then(|v| v.as_str())
            .unwrap_or("完成")
            .trim()
            .to_string();
        let title = item
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let book_id = item
            .get("bookId")
            .or_else(|| item.get("book_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let line = item
            .get("line")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() && book_id.is_empty() && line.is_empty() {
            continue;
        }
        let line = if line.is_empty() {
            if title.is_empty() {
                format!("已下载 · ID {book_id}")
            } else {
                format!("{title} · EPUB")
            }
        } else {
            line
        };
        let title = if title.is_empty() {
            line.clone()
        } else {
            title
        };
        out.push(HistoryEntry {
            stamp: if stamp.is_empty() {
                "完成".into()
            } else {
                stamp
            },
            title,
            book_id,
            line,
        });
    }
    out
}

fn load_imported_history() -> Vec<HistoryEntry> {
    fs::read_to_string(imported_history_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| parse_history_value(&v))
        .unwrap_or_default()
}

fn save_imported_history(entries: &[HistoryEntry]) -> Result<(), String> {
    let path = imported_history_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text =
        serde_json::to_string_pretty(&history_to_value(entries)).map_err(|e| e.to_string())?;
    fs::write(&path, text).map_err(|e| e.to_string())
}

fn export_history_to(path: &Path) -> Result<usize, String> {
    let entries = read_history();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let text =
        serde_json::to_string_pretty(&history_to_value(&entries)).map_err(|e| e.to_string())?;
    fs::write(path, text).map_err(|e| format!("无法写入 {}：{e}", path.display()))?;
    Ok(entries.len())
}

fn import_history_from(path: &Path) -> Result<usize, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("无法读取 {}：{e}", path.display()))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("不是有效的 JSON：{e}"))?;
    let incoming = parse_history_value(&value);
    if incoming.is_empty() {
        return Err("文件里没有可导入的下载记录。".into());
    }
    let mut merged = load_imported_history();
    let mut added = 0usize;
    for entry in incoming {
        if !merged
            .iter()
            .any(|e| e.book_id == entry.book_id && e.title == entry.title && e.line == entry.line)
        {
            merged.push(entry);
            added += 1;
        }
    }
    if added > 0 {
        save_imported_history(&merged)?;
    }
    Ok(added)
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

fn read_history() -> Vec<HistoryEntry> {
    let dir = core::log_dir();
    let mut rows: Vec<HistoryEntry> = Vec::new();
    let Ok(entries) = fs::read_dir(&dir) else {
        return rows;
    };
    let mut logs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("desktop-") && n.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    logs.sort_by_key(|p| {
        fs::metadata(p)
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH)
    });
    logs.reverse();
    let suffix_re = regex::Regex::new(r"-\d{6,}$").unwrap();
    for log in logs {
        let Ok(text) = fs::read_to_string(&log) else {
            continue;
        };
        for line in text.lines() {
            if let Some(body) = line.strip_prefix("DONE ") {
                let body = body.trim();
                if let Ok(payload) = serde_json::from_str::<Value>(body) {
                    let title = payload
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("未知书名")
                        .to_string();
                    let book_id = payload
                        .get("bookId")
                        .or_else(|| payload.get("book_id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let chapters = payload
                        .get("chapters")
                        .or_else(|| payload.get("total"))
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "?".into());
                    rows.push(HistoryEntry {
                        stamp: "完成".into(),
                        title,
                        book_id,
                        line: format!(
                            "{} · {} 章",
                            payload
                                .get("title")
                                .and_then(|v| v.as_str())
                                .unwrap_or("未知书名"),
                            chapters
                        ),
                    });
                    continue;
                }
                let path = PathBuf::from(body.replace('/', "\\"));
                let mut book = path
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|s| s.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| body.to_string());
                if let Some(stripped) = book.strip_suffix(".work") {
                    book = stripped.to_string();
                }
                let book_id = export_book_id(&book);
                let lower = body.to_lowercase();
                let artifact = if lower.ends_with(".epub") {
                    "EPUB"
                } else if lower.ends_with(".zip") {
                    "导入包"
                } else {
                    "文件"
                };
                let display = suffix_re.replace(&book, "").to_string();
                let display = if display.is_empty() { book } else { display };
                rows.push(HistoryEntry {
                    stamp: "完成".into(),
                    title: display.clone(),
                    book_id,
                    line: format!("{display} · {artifact}"),
                });
            }
        }
    }
    rows.reverse();
    for entry in load_imported_history() {
        if !rows
            .iter()
            .any(|e| e.book_id == entry.book_id && e.title == entry.title && e.line == entry.line)
        {
            rows.push(entry);
        }
    }
    rows.truncate(200);
    rows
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
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).status();
    }
}

pub fn reveal_dir(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("explorer");
        cmd.arg(path);
        cmd.creation_flags(0x0800_0000);
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omission_summary_formats_counts() {
        let v = serde_json::json!({
            "images_dropped": 2, "underline_ranges_dropped": 3,
            "chapters_with_dropped_images": 1, "chapters_with_unplaced_underlines": 2
        });
        let compact = describe_omissions(Some(&v), true);
        assert!(compact.contains("2 张插图无法取回"));
        assert!(compact.contains("3 条划线无法定位"));
        assert!(describe_omissions(Some(&serde_json::json!({})), true).is_empty());
    }

    #[test]
    fn plain_run_line_maps_common_worker_lines() {
        assert!(plain_run_line("LOGIN_QR C:/x").is_empty());
        assert!(plain_run_line("FAILED Credential file not found").contains("操作未完成"));
        assert!(plain_run_line("[2/11] Fetching chapter UID 2").contains("2/11"));
    }

    #[test]
    fn fmt_time_is_non_empty() {
        assert!(!fmt_time(SystemTime::now()).is_empty());
    }

    #[test]
    fn auth_failure_does_not_say_need_login_for_network_errors() {
        assert_eq!(
            auth_failure_label("连接微信读书服务失败，请检查网络和登录状态后重试。"),
            "检查失败"
        );
        assert_eq!(
            auth_failure_label("缺少下载组件 WeReadWorker.exe"),
            "检查失败"
        );
        assert_eq!(
            auth_failure_label(
                "微信读书的登录会话已失效，请点右上角账号按钮重新扫码登录，然后点“开始下载 / 继续下载”重试。已下载的章节会保留。"
            ),
            "需要登录"
        );
        assert_eq!(
            auth_failure_label(
                "还没有配置微信读书基础凭证。请点顶栏「登录 / 切换账号」完成登录后重试。"
            ),
            "需要登录"
        );
    }

    #[test]
    fn star_card_sits_at_sidebar_bottom_without_clipping() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(216.0, 650.0),
            )),
            ..Default::default()
        };
        let mut card_bottom = 0.0f32;
        let mut full = ctx.run_ui(raw, |ui| {
            // 模拟侧栏：上方导航占掉约 370px，下面放 Star 卡片。
            ui.set_width(216.0);
            ui.add_space(370.0);
            place_star_card(ui);
            card_bottom = ui.min_rect().max.y;
        });
        // run_ui 产出的纹理增量必须由后端处理；这里只是布局测试，显式清空再 drop，
        // 否则 epaint 会按「未应用的增量」panic。
        full.textures_delta.clear();
        assert!(
            card_bottom <= 650.0,
            "star card clipped below sidebar bottom: {card_bottom}"
        );
        assert!(
            card_bottom >= 600.0,
            "star card should sit near the bottom: {card_bottom}"
        );
    }

    #[test]
    fn release_notes_markdown_is_rendered() {
        assert_eq!(md_heading("### 界面"), Some("界面"));
        assert_eq!(md_heading("###"), None);
        assert_eq!(md_heading("- 普通行"), None);

        let mut job = egui::text::LayoutJob::default();
        append_inline_md(
            &mut job,
            "改 **星卡** 与 `代码`，见 [说明](https://example.test)",
            12.0,
            MUTED,
        );
        assert_eq!(job.text, "改 星卡 与 代码，见 说明");
        assert!(job
            .sections
            .iter()
            .any(|s| s.format.font_id.family == egui::FontFamily::Monospace));
        assert!(job
            .sections
            .iter()
            .any(|s| s.format.underline != Stroke::NONE));
    }

    fn collect_shape_text(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(v) => {
                for s in v {
                    collect_shape_text(s, out);
                }
            }
            _ => {}
        }
    }

    // 端到端检查：真的把更新弹窗画出来，断言屏幕上出现的文字不含 Markdown 标记。
    // 之前只测了纯函数和三个页面截图，弹窗没人渲染过，才会漏出原始 `###`/`- `。
    #[test]
    fn update_dialog_renders_markdown_notes_not_raw() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1120.0, 720.0),
            )),
            ..Default::default()
        };
        let mut app = App::demo_app(&ctx, Page::Workshop);
        app.modal = Modal::Update {
            release: updater::Release {
                version: "1.0.13".into(),
                raw_tag: "v1.0.13".into(),
                setup_url: "https://github.com/nianqianha/WeReadDownloader/releases/download/v1.0.13/WeReadDownloader-Setup.exe".into(),
                setup_sha256: "0".repeat(64),
                notes: "## Rust 重构版\n\n### 界面\n- 侧栏分组导航\n- **粗体**、`代码`、[链接](https://example.test)\n".into(),
                prerelease: false,
                draft: false,
                source: "api".into(),
            },
        };
        // egui 第一帧只做布局测量，Window 的内容第二帧才真正产出绘制形状。
        let mut first = ctx.run_ui(raw.clone(), |ui| app.paint(ui));
        first.textures_delta.clear();
        let mut full = ctx.run_ui(raw, |ui| app.paint(ui));
        full.textures_delta.clear();
        let mut text = String::new();
        for cs in &full.shapes {
            collect_shape_text(&cs.shape, &mut text);
        }
        assert!(
            text.contains("发现新版本 v1.0.13"),
            "dialog title missing: {text}"
        );
        assert!(text.contains("侧栏分组导航"), "bullet missing: {text}");
        assert!(
            text.contains("粗体") && text.contains("代码") && text.contains("链接"),
            "inline text missing: {text}"
        );
        for marker in ["## ", "### ", "**", "- 侧栏", "]("] {
            assert!(
                !text.contains(marker),
                "raw markdown {marker:?} leaked: {text}"
            );
        }
    }

    fn render_app_frames(app: &mut App, ctx: &egui::Context) -> String {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1120.0, 720.0),
            )),
            ..Default::default()
        };
        let mut first = ctx.run_ui(raw.clone(), |ui| app.paint(ui));
        first.textures_delta.clear();
        let mut full = ctx.run_ui(raw, |ui| app.paint(ui));
        full.textures_delta.clear();
        let mut text = String::new();
        for cs in &full.shapes {
            collect_shape_text(&cs.shape, &mut text);
        }
        text
    }

    #[test]
    fn queue_failed_dialog_renders_retry_and_close() {
        let ctx = egui::Context::default();
        let mut app = App::demo_app(&ctx, Page::Workshop);
        app.modal = Modal::QueueFailed {
            message: "成功 1 本，未完成 1 本。\n\n长夜行记：网络超时\n\n未完成的书已放回队列，点「重试失败项」会复用已有章节继续。".into(),
        };
        let text = render_app_frames(&mut app, &ctx);
        assert!(text.contains("队列结束（部分未完成）"), "{text}");
        assert!(text.contains("重试失败项"), "{text}");
        assert!(text.contains("关闭"), "{text}");
        assert!(
            text.contains("长夜行记") && text.contains("网络超时"),
            "{text}"
        );
    }

    #[test]
    fn output_dir_dialog_renders_path_actions() {
        let ctx = egui::Context::default();
        let mut app = App::demo_app(&ctx, Page::Settings);
        app.output_dir_input = r"D:\WeReadExport".into();
        app.modal = Modal::OutputDir;
        let text = render_app_frames(&mut app, &ctx);
        assert!(text.contains("新下载的 EPUB 会保存到这个目录"), "{text}");
        assert!(text.contains("恢复默认"), "{text}");
        assert!(text.contains("保存") && text.contains("取消"), "{text}");
    }

    #[test]
    fn periodic_auth_check_runs_silently_only_when_idle() {
        let ctx = egui::Context::default();
        let mut app = App::demo_app(&ctx, Page::Workshop);
        let status_before = app.status.clone();
        app.auth_recheck_at = Instant::now() - Duration::from_secs(1);
        app.maybe_periodic_auth_check(&ctx);
        assert!(app.silent_auth_pending);
        assert_eq!(app.auth_text, "检查中…");
        assert_eq!(app.status, status_before);
        assert!(app.jobs.values().any(|j| j.action == JobAction::Auth));
        assert!(app.auth_recheck_at > Instant::now());

        let mut busy = App::demo_app(&ctx, Page::Workshop);
        busy.queue_running = true;
        busy.auth_recheck_at = Instant::now() - Duration::from_secs(1);
        busy.maybe_periodic_auth_check(&ctx);
        assert!(!busy.jobs.values().any(|j| j.action == JobAction::Auth));
        assert!(busy.auth_recheck_at > Instant::now());
    }

    #[test]
    fn settings_page_offers_output_dir_change() {
        let ctx = egui::Context::default();
        let mut app = App::demo_app(&ctx, Page::Settings);
        let text = render_app_frames(&mut app, &ctx);
        assert!(text.contains("下载目录"), "{text}");
        assert!(text.contains("更改目录"), "{text}");
        assert!(text.contains("只影响之后的新下载"), "{text}");
    }

    #[test]
    fn prepare_output_dir_creates_nested_and_rejects_file() {
        let root =
            std::env::temp_dir().join(format!("weread-output-dir-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let nested = root.join("nested").join("exports");
        assert!(prepare_output_dir(&nested).is_ok());
        assert!(nested.is_dir());
        let file = root.join("not-a-dir");
        fs::write(&file, b"x").unwrap();
        assert!(prepare_output_dir(&file).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn export_book_id_parses_directory_suffix() {
        assert_eq!(export_book_id("山海旧闻-12000001"), "12000001");
        assert_eq!(export_book_id("山海旧闻-12000001.work"), "12000001");
        assert_eq!(export_book_id("_stale-山海旧闻-12000001"), "12000001");
        assert_eq!(export_book_id("没有编号的书"), "");
        assert_eq!(export_book_id("书-abc"), "");
    }

    #[test]
    fn book_state_uses_book_id_and_renders_stateful_button() {
        let ctx = egui::Context::default();
        let mut app = App::demo_app(&ctx, Page::Workshop);
        assert_eq!(app.book_state("12000001"), BookState::Done);
        assert_eq!(app.book_state("99999999"), BookState::Missing);
        app.exports.push(ExportRow {
            name: "山海旧闻-12000003.work".into(),
            book_id: "12000003".into(),
            size_mb: 1.0,
            mtime: UNIX_EPOCH + std::time::Duration::from_secs(1),
            kind: "partial".into(),
            path: PathBuf::from("C:/Users/Public/WeReadDemo/exports/山海旧闻-12000003.work"),
        });
        assert_eq!(app.book_state("12000003"), BookState::Partial);
        let text = render_app_frames(&mut app, &ctx);
        assert!(text.contains("状态：已下载"), "{text}");
        assert!(text.contains("重新下载"), "{text}");

        app.selected = Some(BookRow {
            book_id: "99999999".into(),
            title: "新书".into(),
            ..Default::default()
        });
        let text = render_app_frames(&mut app, &ctx);
        assert!(text.contains("状态：未下载"), "{text}");
        assert!(text.contains("立即下载"), "{text}");
    }

    #[test]
    fn download_runs_preflight_probe_before_export() {
        let ctx = egui::Context::default();
        let mut app = App::demo_app(&ctx, Page::Workshop);
        let book = app.selected.clone().unwrap();
        app.start_download_for(&book, &ctx);
        assert!(app.pending_export_after_probe.is_some());
        assert!(app.jobs.values().any(|j| j.action == JobAction::Probe));
        assert_eq!(app.status, format!("正在预检《{}》的第一章…", book.title));
    }

    #[test]
    fn history_dialog_renders_export_actions() {
        let ctx = egui::Context::default();
        let mut app = App::demo_app(&ctx, Page::Downloads);
        app.modal = Modal::History { export: true };
        let text = render_app_frames(&mut app, &ctx);
        assert!(text.contains("导出下载记录"), "{text}");
        assert!(text.contains("导出") && text.contains("取消"), "{text}");
        assert!(text.contains("JSON"), "{text}");
    }

    #[test]
    fn history_json_roundtrip_keeps_book_id() {
        let entries = vec![HistoryEntry {
            stamp: "完成".into(),
            title: "山海旧闻".into(),
            book_id: "12000001".into(),
            line: "山海旧闻 · EPUB".into(),
        }];
        let value = history_to_value(&entries);
        let parsed = parse_history_value(&value);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].book_id, "12000001");
        assert_eq!(parsed[0].title, "山海旧闻");
        assert_eq!(parsed[0].line, "山海旧闻 · EPUB");
        assert!(normalize_user_path("relative.json").is_err());
    }
}
