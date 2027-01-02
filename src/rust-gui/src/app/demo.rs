use super::*;

impl App {
    /// 离屏截图工具专用：用合成数据构造一个 App。
    /// 不读取真实凭证、不扫描本机目录、不启动 worker、不发任何网络请求。
    pub fn demo_app(ctx: &egui::Context, page: Page) -> Self {
        setup_fonts(ctx);
        Self::demo_with_current_fonts(ctx, page)
    }

    pub(super) fn demo_with_current_fonts(ctx: &egui::Context, page: Page) -> Self {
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
        let covers = books
            .iter()
            .enumerate()
            .map(|(index, book)| {
                let texture = ctx.load_texture(
                    format!("demo-cover-{index}"),
                    demo_cover(index),
                    egui::TextureOptions::LINEAR,
                );
                (book.book_id.clone(), texture)
            })
            .collect();
        let exports = vec![
            ExportRow {
                name: "山海旧闻-12000001".into(),
                book_id: "12000001".into(),
                size_mb: 4.2,
                mtime: UNIX_EPOCH + std::time::Duration::from_secs(1_770_000_000),
                kind: ExportKind::Done,
                verifiable: true,
                inventory: Default::default(),
                path: root.join("exports").join("山海旧闻-12000001"),
            },
            ExportRow {
                name: "长夜行记-12000002".into(),
                book_id: "12000002".into(),
                size_mb: 7.1,
                mtime: UNIX_EPOCH + std::time::Duration::from_secs(1_769_900_000),
                kind: ExportKind::Done,
                verifiable: true,
                inventory: Default::default(),
                path: root.join("exports").join("长夜行记-12000002"),
            },
        ];
        App {
            backend: service::dry_backend(),
            rx,
            exit_wait: ExitWait::Idle,
            page,
            status: match page {
                Page::Workshop => "书籍详情已加载。请核对封面、书名和作者后再下载。",
                Page::Shelf => "已加载 3 本书。",
                _ => "就绪",
            }
            .into(),
            auth_text: "登录有效".to_string(),
            auth_ok: true,
            silent_auth_pending: false,
            auth_recheck_at: Instant::now() + AUTH_RECHECK_INTERVAL,
            focus_search: false,
            search_query: "示例关键词".to_string(),
            results: books.clone(),
            search_state: SearchState::Finished,
            page_index: 0,
            selection: Selection {
                book: Some(books[0].clone()),
                details: Some(detail),
                request: None,
            },
            covers,
            cover_requested: HashSet::new(),
            cover_order: std::collections::VecDeque::new(),
            checked: HashSet::new(),
            queue: {
                let mut q = DownloadQueue::default();
                q.enqueue(&books[1]);
                q
            },
            retry_book: None,
            next_job: 1,
            jobs: HashMap::new(),
            current_export_job: None,
            pending_export: None,
            progress: 0.0,
            prefs: Map::new(),
            annotation_mode: "注释和想法".to_string(),
            translation_mode: "双语".to_string(),
            underline_marks: true,
            open_when_done: false,
            show_star_card: true,
            close_to_tray: true,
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

            exports: LocalList::loaded(exports),
            output_dir,
            output_dir_input: String::new(),
            output_dir_error: String::new(),
            history: LocalList::loaded(Vec::new()),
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
            // 离屏截图/测试不创建真实的 NSStatusItem。
            // 离屏截图/测试不创建真实的 NSStatusItem。
            #[cfg(target_os = "macos")]
            macos_shell: None,
        }
    }

    /// 离屏示例只使用内存中的合成数据，不启动登录、搜索或导出。
    pub fn demo_scenario(&mut self, name: &str) {
        match name {
            "signed-out" => {
                self.auth_ok = false;
                self.auth_text = "尚未登录".into();
                self.account_name.clear();
                self.has_api_key = false;
                self.has_session = false;
                self.creds_ok = false;
                self.results.clear();
                self.selection = Selection::default();
                self.search_query.clear();
                self.search_state = SearchState::Idle;
                self.status = "可在「我的书架」查看本机导出。".into();
            }
            "queue" => {
                self.queue.enqueue(&self.results[2]);
                self.open_queue_modal();
            }
            "search-error" => {
                self.results.clear();
                self.selection = Selection::default();
                self.search_state =
                    SearchState::Failed("无法连接到微信读书，请检查网络后重试。".into());
                self.status = "搜索失败，请检查网络后重新搜索。".into();
            }
            "long" => {
                self.account_name = "很长的账号昵称用于测试极端情况".repeat(4);
                self.status =
                    "此处是包含章节和文件信息的长任务状态，点击可查看全部内容。".repeat(6);
                self.results[0].title = "一部书名很长的作品，附作者访谈及写作笔记".repeat(4);
                self.results[0].author = "示例作者甲、示例作者乙、示例作者丙".repeat(3);
                self.selection.book = Some(self.results[0].clone());
                self.selection.details = None;
                for i in 0..RESULTS_PER_PAGE {
                    let mut other = self.results[2].clone();
                    other.book_id = format!("13{i:06}");
                    self.results.push(other);
                }
            }
            _ => {}
        }
    }
}

// Small, original landscape studies used only by the offline screenshot tool.
// Draw at twice display resolution so the same textures work at 200% scaling.
fn demo_cover(index: usize) -> egui::ColorImage {
    let (sky, sun, hills, land, offset) = match index {
        0 => (
            [244, 222, 183],
            [208, 78, 47],
            [79, 142, 143],
            [19, 66, 77],
            0.0,
        ),
        1 => (
            [42, 45, 79],
            [255, 228, 175],
            [108, 85, 116],
            [28, 27, 48],
            2.5,
        ),
        _ => (
            [168, 204, 200],
            [255, 247, 205],
            [57, 131, 117],
            [22, 71, 64],
            4.6,
        ),
    };
    let mut pixels = Vec::with_capacity(144 * 192);
    for y in 0..192 {
        for x in 0..144 {
            let u = x as f32 / 144.0;
            let v = y as f32 / 192.0;
            let [r, g, b] = if v > 0.69 + 0.09 * (u * 5.0 + offset).sin() + 0.02 * (u * 17.0).cos()
            {
                land
            } else if v > 0.51 + 0.12 * (u * 6.0 - offset).cos() + 0.024 * (u * 22.0).sin() {
                hills
            } else if (x - 93_i32).pow(2) + (y - 56_i32).pow(2) < 26 * 26
                || index != 0 && (x * 79 + y * 127) % 1357 < 2
            {
                sun
            } else {
                sky
            };
            pixels.push(Color32::from_rgb(r, g, b));
        }
    }
    egui::ColorImage::new([144, 192], pixels)
}
