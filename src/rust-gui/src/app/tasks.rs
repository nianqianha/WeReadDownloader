use super::*;

impl App {
    pub(super) fn select_book(&mut self, row: BookRow) {
        if !self.backend.is_dry() {
            self.exports.refresh_if_stale();
        }
        self.selection.select(&row);
        if self.selection.details.is_some() || self.selection.request.is_some() {
            return;
        }
        if !self.files_busy() {
            self.set_status(format!("正在读取《{}》的详情…", row.title));
        }
        self.request_cover(&row);
        self.selection.request = Some(self.start_service(
            JobAction::BookInfo,
            "book-info",
            serde_json::json!({"bookId":row.book_id}),
            &row.book_id,
            &row.title,
        ));
    }

    pub(super) fn start_probe(&mut self) {
        if let Some(book) = self.selection.book.clone() {
            self.probe(&book, false);
        } else {
            self.set_status("请先选择一本书。");
        }
    }

    pub(super) fn start_download_selected(&mut self, ctx: &egui::Context) {
        if let Some(book) = self.selection.book.clone() {
            self.start_download_for(&book, ctx);
        } else {
            self.set_status("请先选择一本书。");
        }
    }

    pub(super) fn start_download_for(&mut self, book: &BookRow, ctx: &egui::Context) {
        self.probe(book, true);
        ctx.request_repaint();
    }

    fn probe(&mut self, book: &BookRow, download: bool) {
        if self.files_busy() {
            self.set_status("当前有任务正在运行，请等待它结束。");
            return;
        }
        if !self.creds_ok {
            self.set_status("凭证尚未配置完整，请先完成登录或填写凭证。");
            return;
        }
        if !core::is_valid_book_id(&book.book_id) {
            self.set_status("书籍 ID 无效，无法预检。");
            return;
        }
        if !self.selection.matches(&book.book_id) {
            self.select_book(book.clone());
        }
        self.retry_book = None;
        let job = self.start_service(
            JobAction::Probe,
            "probe",
            serde_json::json!({"bookId":book.book_id}),
            &book.book_id,
            &book.title,
        );
        if download {
            self.jobs.get_mut(&job).unwrap().after_probe = Some(book.clone());
            self.set_status(format!("正在预检《{}》的第一章…", book.title));
        } else {
            self.set_status(format!("正在检查《{}》的第一章…", book.title));
        }
    }

    fn start_export_for(&mut self, book: &BookRow, ctx: &egui::Context) -> Result<(), String> {
        if self.current_export_job.is_some() {
            return Err("当前有下载任务正在运行。".into());
        }
        if !self.creds_ok {
            return Err("请先完成登录或填写凭证。".into());
        }
        let args = service::export_args(
            &book.book_id,
            &self.output_dir,
            &self.annotation_mode,
            &self.translation_mode,
            self.underline_marks,
            1,
        )
        .ok_or("书籍 ID 无效，无法开始下载。")?;
        let command = self
            .job_command(&args)
            .ok_or_else(|| format!("下载组件未找到：{}", crate::core::WORKER_NAME))?;
        self.progress = 0.0;
        self.retry_book = None;
        let job = self.alloc_job(JobAction::Export, &book.book_id, &book.title);
        self.current_export_job = Some(job);
        self.pending_export = Some(command);
        self.try_start_export(ctx);
        if self.pending_export.is_some() {
            self.set_status("正在等待本机文件检查结束…");
        }
        ctx.request_repaint();
        Ok(())
    }

    pub(super) fn try_start_export(&mut self, ctx: &egui::Context) {
        let (Some(job), Some(command)) = (self.current_export_job, self.pending_export.take())
        else {
            return;
        };
        if !self.exports.cancel_for_write() {
            self.pending_export = Some(command);
            // The guard can be released before the reader finishes its I/O.
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        if let Some(meta) = self.jobs.get(&job) {
            let status = format!("正在下载《{}》…", meta.title);
            self.add_raw(format!("[START] {} ({})", meta.title, meta.book_id));
            self.set_status(status);
        }
        self.backend.spawn_job(job, command);
    }

    pub(super) fn pause_or_stop(&mut self, ctx: &egui::Context) {
        let Some(job) = self.current_export_job else {
            return;
        };
        if let Some(meta) = self.jobs.get_mut(&job) {
            meta.export.stopped = true;
        }
        if self.queue.running() {
            self.queue.request_pause();
            self.set_status("正在暂停队列…");
        } else {
            self.set_status("正在暂停下载…");
        }
        if self.pending_export.take().is_some() {
            self.handle_job_end(job, -1, ctx);
        } else {
            self.backend.kill_job(job);
        }
        ctx.request_repaint();
    }

    pub(super) fn enqueue_checked(&mut self) {
        let mut added = 0;
        for book in &self.results {
            if self.checked.contains(&book.book_id) && self.queue.enqueue(book) {
                added += 1;
            }
        }
        self.checked.clear();
        if added > 0 {
            self.set_status(format!(
                "已加入 {added} 本，队列中共 {} 本待下载。",
                self.queue.pending.len()
            ));
        } else {
            self.set_status("勾选的书籍已经在队列里了。");
        }
    }

    pub(super) fn start_queue(&mut self, ctx: &egui::Context) {
        if self.files_busy() {
            self.set_status("当前有任务正在运行，请等待它结束。");
            return;
        }
        if self.queue.start() {
            self.continue_queue(ctx);
        } else {
            self.set_status("队列为空。");
        }
    }

    fn continue_queue(&mut self, ctx: &egui::Context) {
        if let Some(book) = self.queue.next_book() {
            if let Err(reason) = self.start_export_for(&book, ctx) {
                self.queue.suspend();
                self.set_status(format!("队列已暂停，《{}》未能启动。{reason}", book.title));
            }
        }
    }

    fn finish_export(&mut self, meta: JobMeta, code: i32, ctx: &egui::Context) {
        self.current_export_job = None;
        self.exports.invalidate();
        let artifact = meta.artifact(code, &self.output_dir);
        let mut note = describe_omissions(meta.export.omissions.as_ref(), true);
        let mut history_warning = None;
        if artifact.is_ok() {
            self.progress = 1.0;
            let event = serde_json::json!({
                "time":Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true),
                "bookId":meta.book_id,"title":meta.title,"line":format!("{} · EPUB",meta.title)
            });
            let line = format!("DONE {event}");
            if let Err(error) = self.write_log(Some(&meta.book_id), &line) {
                let warning = format!("EPUB 已保存，下载记录写入失败。{error}");
                note.push_str(&warning);
                history_warning = Some(warning);
            }
            self.append_run_log(0, &line);
            self.history.invalidate();
            if !note.is_empty() {
                self.add_raw(format!("[OMISSIONS] {} | {}", meta.title, note));
            }
        }
        if self.queue.running() {
            let result = artifact.as_ref().map(|_| note).map_err(Clone::clone);
            match self.queue.finish(result) {
                Next::Paused => self.set_status(format!(
                    "队列已暂停，剩余 {} 本，已有 {} 本未完成。",
                    self.queue.pending.len(),
                    self.queue.failed()
                )),
                Next::Continue => self.continue_queue(ctx),
                Next::Complete {
                    succeeded,
                    failed,
                    details,
                } => {
                    self.set_status(format!("队列结束：{succeeded} 本成功，{failed} 本未完成。"));
                    if failed > 0 {
                        self.modal=Modal::QueueFailed {
                            message:format!(
                                "成功 {succeeded} 本，未完成 {failed} 本。\n\n{details}\n\n未完成的书已放回队列，可以重试。"
                            ),
                        };
                    } else {
                        if !details.is_empty() {
                            self.modal = Modal::Notice {
                                title: "队列下载完成（附说明）".into(),
                                message: details,
                            };
                        }
                        if self.open_when_done && !self.backend.is_dry() {
                            reveal_in_explorer(artifact.as_deref().ok(), &self.output_dir);
                        }
                    }
                }
            }
            return;
        }
        match artifact {
            Ok(path) => {
                if note.is_empty() {
                    self.set_status(format!("《{}》下载完成。", meta.title));
                } else {
                    self.set_status(note);
                    let mut message = describe_omissions(meta.export.omissions.as_ref(), false);
                    if let Some(warning) = history_warning {
                        if !message.is_empty() {
                            message.push_str("\n\n");
                        }
                        message.push_str(&warning);
                    }
                    self.modal = Modal::Notice {
                        title: "下载成功（附说明）".into(),
                        message,
                    };
                }
                if self.open_when_done && !self.backend.is_dry() {
                    reveal_in_explorer(Some(&path), &self.output_dir);
                }
            }
            Err(_) if meta.export.stopped => {
                self.set_status(format!("《{}》已暂停，可稍后继续下载。", meta.title));
            }
            Err(reason) => {
                self.set_status(format!("《{}》未完成：{reason}", meta.title));
                self.retry_book = Some(BookRow {
                    book_id: meta.book_id,
                    title: meta.title,
                    ..Default::default()
                });
            }
        }
    }

    pub(super) fn handle_line(&mut self, job: u64, line: &str) {
        let Some(meta) = self.jobs.get_mut(&job) else {
            return;
        };
        if let Some(failed) = line.strip_prefix("FAILED ") {
            let reason = clean_worker_text(&core::friendly_error(failed), 500);
            meta.failure = Some(reason);
            return;
        }
        match meta.action {
            JobAction::Verify => meta.verification.push(&clean_worker_text(line, 500)),
            JobAction::Auth => {}
            JobAction::Probe => {
                if line.starts_with("PROBE_OK;") {
                    meta.probe_passed = true;
                }
            }
            JobAction::BookInfo => {
                if let Some(info) = core::parse_book_info_message(line) {
                    self.selection.receive(job, &meta.book_id, info);
                }
            }
            JobAction::Shelf => {
                if let Some(rows) = service::parse_shelf(line) {
                    if meta.shelf.replace(rows).is_some() {
                        meta.failure = Some("重复的书架数据，请重试。".into());
                    }
                }
            }
            JobAction::Search => {
                if let Some((book_id, category)) = core::parse_search_meta(line) {
                    if let Some(row) = self.results.iter_mut().find(|r| r.book_id == book_id) {
                        if !category.is_empty() {
                            row.category = category;
                        }
                    }
                } else if let Some(row) = core::parse_search_row(line) {
                    if !self.results.iter().any(|r| r.book_id == row.book_id) {
                        self.request_cover(&row);
                        self.results.push(row);
                    }
                }
            }
            JobAction::Export if self.current_export_job == Some(job) => {
                if let Some(artifact) = line.strip_prefix("DONE ") {
                    if meta
                        .export
                        .artifact
                        .replace(PathBuf::from(artifact.trim()))
                        .is_some()
                    {
                        meta.failure = Some("下载组件返回了重复完成标记。".into());
                    }
                } else if let Some((done, total)) = service::parse_export_workflow_line(line) {
                    self.progress = (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                    let title = meta.title.clone();
                    self.set_status(format!("正在下载《{title}》 · 第 {done}/{total} 章"));
                } else if let Some(rest) = line.strip_prefix("OMISSIONS ") {
                    meta.export.omissions = serde_json::from_str(rest).ok();
                } else if line.starts_with("[INCOMPLETE]") || line.starts_with("[UNRESOLVED]") {
                    meta.export.unresolved = true;
                    self.set_status("仍有章节需要处理，详情请查看技术日志。");
                } else if line.starts_with("[RESUME]") {
                    self.set_status("已找到本地进度，将复用已完成的章节。");
                } else if line.starts_with("[IMAGE]") {
                    self.set_status("正在处理插图，缺失信息将在完成后汇总。");
                } else if line.starts_with("[ANNOTATION]") && line.contains("were not") {
                    self.set_status("部分划线未能嵌入，正文已保留。");
                } else if line.starts_with("[THROTTLE]") {
                    self.set_status("访问频率受限，正在等待重试。");
                } else if line.starts_with("[THROTTLED]") && line.contains("did not clear") {
                    self.set_status("访问频率仍受限，请稍后继续下载。");
                }
            }
            JobAction::Export => {}
        }
    }

    pub(super) fn handle_job_end(&mut self, job: u64, code: i32, ctx: &egui::Context) {
        let Some(meta) = self.jobs.remove(&job) else {
            return;
        };
        let ok = code == 0 && meta.failure.is_none();
        match meta.action {
            JobAction::Auth => {
                self.auth_ok = ok;
                if ok {
                    self.auth_text = "登录有效".into();
                    if !self.silent_auth_pending {
                        self.set_status("登录状态正常，可以搜索书籍。");
                    }
                } else {
                    let friendly = meta
                        .failure
                        .unwrap_or_else(|| "登录状态检查未通过。".into());
                    self.auth_text = auth_failure_label(&friendly).into();
                    if !self.silent_auth_pending || self.auth_text != "需要登录" {
                        self.set_status(friendly);
                    }
                }
                self.silent_auth_pending = false;
                self.auth_recheck_at = Instant::now() + AUTH_RECHECK_INTERVAL;
            }
            JobAction::Search => {
                if !ok {
                    let reason = meta
                        .failure
                        .unwrap_or_else(|| format!("下载组件退出，退出码 {code}。"));
                    self.search_state = SearchState::Failed(reason.clone());
                    self.set_status(format!("搜索未完成：{reason}"));
                } else {
                    self.search_state = SearchState::Finished;
                    if self.results.is_empty() {
                        self.set_status("没有找到匹配的书籍。换一个书名或作者关键词试试。");
                    } else {
                        self.set_status(format!(
                            "找到 {} 本书。点击左侧任意一本查看详情。",
                            self.results.len()
                        ));
                    }
                }
            }
            JobAction::BookInfo => {
                if self.selection.request != Some(job) {
                    return;
                }
                self.selection.request = None;
                if !self.files_busy() {
                    if ok && self.selection.details.is_some() {
                        self.set_status("书籍详情已加载。请核对封面、书名和作者后再下载。");
                    } else {
                        self.set_status("书籍详情暂时读不到，仍可检查首章或下载。");
                    }
                }
            }
            JobAction::Shelf => {
                self.shelf_loading = false;
                self.shelf_loaded = ok && meta.shelf.is_some();
                if let Some(rows) = meta.shelf.filter(|_| ok) {
                    for row in &rows {
                        self.request_cover(row);
                    }
                    self.shelf_rows = rows;
                    if !self.files_busy() {
                        self.set_status(format!("书架已加载，共 {} 本。", self.shelf_rows.len()));
                    }
                } else if !self.files_busy() {
                    self.set_status(
                        meta.failure
                            .unwrap_or_else(|| "书架数据读不到，请重试或检查登录状态。".into()),
                    );
                }
            }
            JobAction::Probe => {
                if !ok || !meta.probe_passed {
                    let reason = meta
                        .failure
                        .unwrap_or_else(|| "没有收到首章检查通过的结果。".into());
                    self.set_status(format!(
                        "《{}》首章检查未通过，未开始下载。{reason}",
                        meta.title
                    ));
                    self.retry_book = meta.after_probe;
                } else if let Some(book) = meta.after_probe {
                    if let Err(reason) = self.start_export_for(&book, ctx) {
                        self.set_status(reason);
                        self.retry_book = Some(book);
                    }
                } else {
                    self.set_status(format!("《{}》首章检查通过，可以开始下载。", meta.title));
                }
            }
            JobAction::Verify => {
                self.exports.invalidate();
                let (title, count, details) =
                    meta.verification.report(code, meta.failure.as_deref());
                self.set_status(format!("{title} · {count}"));
                self.modal = Modal::Notice {
                    title,
                    message: format!("{count}\n\n{details}").trim_end().to_string(),
                };
            }
            JobAction::Export if self.current_export_job == Some(job) => {
                self.finish_export(meta, code, ctx)
            }
            JobAction::Export => {}
        }
    }
}
