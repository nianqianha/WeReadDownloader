// Full export pipeline (weread_desktop.export_book + download_one).
pub(crate) use weread_export_layout as layout;
pub(crate) mod assets;
pub(crate) mod paths;
use crate::appendix::{build_appendix, write_repacked_epub};
use crate::creds;
use crate::engine::{
    checkpoint_compatible, discover_checkpoint_files, resolve_export_workspace,
    row_has_fetch_failures, run_chapter_with_retries, summarize_underline_audit, truthy,
    validate_chapter_body, Env, Throttle, WeRead, DROPPED_ANNOTATION_FRAGMENTS,
};
use crate::error::{EResult, EngErr};
use crate::images::{self, ImageState};
use crate::logger;
use crate::lua_rt;
use crate::util::{atomic_text, body_fragment, join_url, json_dumps_py, read_text, safe_name};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

const BASE_CSS: &str = "\nbody{line-height:1.7;margin:5%}img{max-width:100%}.wr-underline{border-bottom:2px dashed #666;padding-bottom:2px}.wr-thought-count{font-size:.8em;color:#000;border:1px solid #777;padding:0 2px;margin-left:3px;vertical-align:super;font-weight:bold}.wr-thought-link{text-decoration:none;color:inherit}";
const APPENDIX_CSS: &str = include_str!("../data/appendix_css.txt");

fn s(v: &Value) -> String {
    crate::engine::str_of(v)
}

fn unique_ranges(rows: &[Value]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        if let Some(r) = row.get("range") {
            if truthy(r) {
                let key = s(r);
                if seen.insert(key.clone()) {
                    out.push(key);
                }
            }
        }
    }
    out
}

fn range_ok(value: &str) -> bool {
    Regex::new(r"^\d+-\d+$").unwrap().is_match(value.trim())
}

fn int_val(v: &Value) -> i64 {
    crate::engine::int_val(v)
}

fn download_one(
    api: &mut WeRead,
    book: &Value,
    book_id: &str,
    index: usize,
    total: usize,
    chapter: &Value,
    body_path: &Path,
    review_path: &Path,
    css_path: &Path,
    images_state: &Mutex<ImageState>,
    state: &Mutex<Value>,
    state_path: &Path,
    want_thoughts: bool,
    want_underlines: bool,
    underline_marks: bool,
) -> EResult<()> {
    let uid_val = chapter.get("chapterUid").unwrap_or(&Value::Null).clone();
    let uid = s(&uid_val);
    logger::err(&format!("[{index}/{total}] Fetching chapter UID {uid}"));
    let (raw_xhtml, chapter_css) = api.chapter_html(book, chapter)?;
    validate_chapter_body(&raw_xhtml, chapter)?;
    let price = int_val(chapter.get("price").unwrap_or(&Value::Null));
    let paid = int_val(chapter.get("paid").unwrap_or(&Value::Null));
    if raw_xhtml.len() < 1024 && price > 0 && paid == 0 {
        return Err(EngErr::Msg(format!(
            "Chapter {uid} is marked paid ({}) but returned only a placeholder body; credentials/access did not provide the paid text",
            s(chapter.get("price").unwrap_or(&Value::Null)))));
    }
    let (underlines, reviews) =
        api.annotations(book_id, &uid_val, want_thoughts, want_underlines)?;

    let inject_underlines = if underline_marks {
        underlines.clone()
    } else {
        json!({"underlines": [], "chapterUid": uid_val.clone()})
    };
    let (processed, annotation_css) = lua_rt::inject(
        &api.lua,
        &raw_xhtml,
        &inject_underlines,
        &Value::Array(reviews.clone()),
        book_id,
    )
    .map_err(EngErr::Msg)?;
    if !Regex::new(r"(?i)<body\b").unwrap().is_match(&processed) {
        return Err(EngErr::Msg(format!(
            "Chapter {uid} decoded without an XHTML body; refusing to export malformed content"
        )));
    }
    let underline_audit = if underline_marks {
        summarize_underline_audit(&api.lua, &raw_xhtml, &underlines, &reviews, book_id, &uid)
    } else {
        let mut m = Map::new();
        for k in [
            "verified_underlines",
            "unverified_underlines",
            "refused_underlines",
            "refused_underline_reasons",
            "quote_mismatch_samples",
        ] {
            m.insert(k.to_string(), Value::Null);
        }
        m
    };
    let final_css = {
        let mut parts = Vec::new();
        if !chapter_css.is_empty() {
            parts.push(chapter_css.as_str());
        }
        if !annotation_css.is_empty() {
            parts.push(annotation_css.as_str());
        }
        parts.join("\n")
    };
    let underline_rows: Vec<Value> = if underline_marks {
        underlines
            .get("underlines")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let expected_ranges = unique_ranges(&underline_rows).len();
    let expected_ids: HashSet<String> = underline_rows
        .iter()
        .filter_map(|row| row.get("range"))
        .filter(|r| truthy(r))
        .map(s)
        .filter(|x| range_ok(x))
        .map(|x| x.trim().to_string())
        .collect();
    let href_re = Regex::new(r"wrthought-\d+-\d+-(\d+-\d+)").unwrap();
    let embedded_ids: HashSet<String> = href_re
        .captures_iter(&processed)
        .map(|c| c.get(1).unwrap().as_str().to_string())
        .collect();
    let mut missing_ids: Vec<String> = expected_ids.difference(&embedded_ids).cloned().collect();
    missing_ids.sort();
    let embedded_markers = processed.matches("wr-underline").count();
    let dropped_ranges = missing_ids.len();
    if dropped_ranges > 0 {
        let sample = missing_ids
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let more = if dropped_ranges > 6 { " ..." } else { "" };
        logger::out(&format!(
            "[ANNOTATION] chapter UID {uid}: text kept, {dropped_ranges} of {expected_ranges} underline(s) not placed by WeRead: {sample}{more}"));
    }
    let referer = api.reader_url(book_id, Some(&uid)).map_err(EngErr::Msg)?;
    let ((mut image_map, mut archive_dropped), (processed, remote_map, remote_dropped)) = {
        let mut imgs = images_state
            .lock()
            .map_err(|_| EngErr::Msg("image state lock poisoned".into()))?;
        let result = (|| -> EResult<_> {
            let ext = images::extract_images(
                chapter,
                &mut api.http,
                &referer,
                &mut imgs,
                &api.env.web_base,
            )?;
            let rem = images::download_remote_images(
                &processed,
                &mut api.http,
                &referer,
                &mut imgs,
                &uid,
                &api.env.web_base,
            )?;
            Ok((ext, rem))
        })();
        let mut st = state
            .lock()
            .map_err(|_| EngErr::Msg("state lock poisoned".into()))?;
        assets::save_downloads(&imgs, &mut st, state_path)?;
        result?
    };
    image_map.extend(remote_map);
    let mut processed = processed;
    if archive_dropped.iter().any(|x| x.starts_with("archive:")) {
        let (p2, missing_refs) = images::drop_unresolved_images(&processed, &image_map);
        processed = p2;
        if missing_refs > 0 {
            archive_dropped.retain(|x| !x.starts_with("archive:"));
            let tar_ref = join_url(
                &format!("{}/", api.env.web_base),
                chapter.get("tar").and_then(|v| v.as_str()).unwrap_or(""),
            );
            for _ in 0..missing_refs {
                archive_dropped.push(format!("archive:{tar_ref}"));
            }
        }
    }
    let mut dropped_image_urls: Vec<String> = archive_dropped;
    dropped_image_urls.extend(remote_dropped);
    let dropped_image_count = dropped_image_urls.len();
    let dropped_note_markers = dropped_image_urls
        .iter()
        .filter(|u| u.to_lowercase().contains("note.png"))
        .count();
    let body = {
        let rewritten = images::rewrite_images(&body_fragment(&processed), &image_map);
        images::strip_blank_images(&rewritten)
    };

    let mut row = Map::new();
    row.insert("chapter_uid".into(), Value::String(uid.clone()));
    row.insert("reviews".into(), Value::Array(reviews));
    let failures = underlines
        .get("annotation_fetch_failures")
        .cloned()
        .unwrap_or_else(|| json!({}));
    row.insert("annotation_fetch_failures".into(), failures);
    row.insert("underline_marks".into(), Value::Bool(underline_marks));
    row.insert("underline_ranges".into(), json!(expected_ranges));
    row.insert("embedded_markers".into(), json!(embedded_markers));
    row.insert(
        "missing_underline_ids".into(),
        Value::Array(
            missing_ids
                .iter()
                .take(20)
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    row.insert("dropped_underline_ranges".into(), json!(dropped_ranges));
    for (k, v) in underline_audit {
        row.insert(k, v);
    }
    row.insert("dropped_images".into(), json!(dropped_image_count));
    row.insert(
        "dropped_note_marker_images".into(),
        json!(dropped_note_markers),
    );
    row.insert(
        "dropped_image_urls".into(),
        Value::Array(
            dropped_image_urls
                .iter()
                .take(5)
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    let row_value = Value::Object(row);

    let temp_body = body_path.with_extension("body.part");
    let temp_review = review_path.with_extension("json.part");
    let temp_css = css_path.with_extension("css.part");
    crate::appendix::write_text_py(&temp_body, &body)?;
    crate::appendix::write_text_py(&temp_review, &json_dumps_py(&row_value))?;
    crate::appendix::write_text_py(&temp_css, &final_css)?;
    fs::rename(&temp_body, body_path)?;
    fs::rename(&temp_review, review_path)?;
    fs::rename(&temp_css, css_path)?;
    {
        let mut st = state
            .lock()
            .map_err(|_| EngErr::Msg("state lock poisoned".into()))?;
        if let Some(obj) = st.as_object_mut() {
            let completed = int_val(obj.get("completed").unwrap_or(&Value::Null));
            obj.insert("completed".into(), json!(completed + 1));
        }
        atomic_text(state_path, &json_dumps_py(&st))?;
    }
    api.persist_cookies();
    Ok(())
}

pub fn export_book(
    book_id: &str,
    output: &Path,
    _jobs: usize,
    want_thoughts: bool,
    want_underlines: bool,
    unified_appendix: bool,
    appendix_scope: &str,
    translation: &str,
    underline_marks: bool,
) -> EResult<PathBuf> {
    // 只支持排队串行：并发章节请求容易触发微信读书风控甚至封号；CLI 也拒绝 --jobs != 1。
    let jobs = 1usize;
    if !matches!(translation, "bilingual" | "translation" | "original") {
        return Err(EngErr::Msg(format!(
            "Unknown translation mode: {translation}"
        )));
    }
    let env = Env::from_env(Some(output.to_path_buf())).map_err(EngErr::Msg)?;
    crate::util::prepare_output(output)?;
    DROPPED_ANNOTATION_FRAGMENTS.store(0, Ordering::SeqCst);
    let credentials = creds::load_credentials().map_err(EngErr::Msg)?;
    let lua = lua_rt::load_lua(&env.plugin_dir).map_err(EngErr::Msg)?;
    let mut api = WeRead::new(&credentials, lua, env.clone())?;
    let (book, chapters) = api.fetch_book(book_id)?;
    let title_val = book.get("title").cloned().unwrap_or(Value::Null);
    let stem = safe_name(&format!("{} - full", s(&title_val)));
    let package_name = safe_name(&format!("{}-{}", s(&title_val), book_id));
    let workspace = resolve_export_workspace(output, book_id, &package_name)?;
    let package_dir = workspace.with_extension("");
    let chapter_uids: Vec<Value> = chapters
        .iter()
        .map(|ch| Value::String(s(ch.get("chapterUid").unwrap_or(&Value::Null))))
        .collect();
    let mut state = json!({
        "version": 1,
        "book_id": book_id,
        "title": title_val.clone(),
        "total": chapters.len(),
        "chapter_uids": chapter_uids,
        "completed": 0,
        "want_thoughts": want_thoughts,
        "want_underlines": want_underlines,
        "underline_marks": underline_marks,
    });

    let (
        paths::Checkpoint {
            state: old,
            chapters: stale,
        },
        _lock,
    ) = paths::prepare_workspace(&workspace, &package_dir, book_id, &state)?;
    let workspace_images = workspace.join("images");
    fs::create_dir_all(&workspace_images)?;
    let state_path = workspace.join("state.json");
    let dead_path = workspace.join("dead-images.json");
    let reused_dead = images::load_dead_cache_into(&dead_path).len();
    if reused_dead > 0 {
        logger::out(&format!("[IMAGE] reusing {reused_dead} known-dead image URL(s) from the previous run; they will not be requested again"));
    }
    state["image_files"] = old.get("image_files").cloned().unwrap_or_else(|| json!({}));
    let mut compatible = checkpoint_compatible(&old, &state);
    if compatible {
        if let Some(old_obj) = old.as_object() {
            let old_total = int_val(old_obj.get("total").unwrap_or(&Value::Null));
            if old_total > (chapters.len() as i64) * 2 && old_total > 200 {
                logger::out(&format!("[CHECKPOINT] discarding stale state: total={old_total} but the current catalog has {} chapters; refreshing staged chapters", chapters.len()));
                compatible = false;
            }
        }
    }
    if !compatible && !stale.is_empty() {
        logger::out("[ANNOTATIONS] checkpoint mode differs or is unknown; refreshing staged chapters for the requested mode");
        // Preserve the legacy image evidence before removing the bodies that reference it.
        if old["image_files"].is_object() {
            atomic_text(&state_path, &serde_json::to_string(&old)?)?;
        }
        for p in stale {
            fs::remove_file(p)?;
        }
    }
    let mut cached_by_uid = discover_checkpoint_files(&workspace, &chapters);
    cached_by_uid.retain(|_, (_, review_path, _)| {
        let row: Value = fs::read_to_string(review_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        !row_has_fetch_failures(&row)
    });
    let mut body_paths: Vec<PathBuf> = Vec::new();
    let mut review_paths: Vec<PathBuf> = Vec::new();
    let mut css_paths: Vec<PathBuf> = Vec::new();
    for chapter in &chapters {
        let uid = s(chapter.get("chapterUid").unwrap_or(&Value::Null));
        if let Some((b, r, c)) = cached_by_uid.get(&uid) {
            body_paths.push(b.clone());
            review_paths.push(r.clone());
            css_paths.push(c.clone());
        } else {
            let token = safe_name(&uid);
            body_paths.push(workspace.join(format!("chapter-uid-{token}.body")));
            review_paths.push(workspace.join(format!("chapter-uid-{token}.json")));
            css_paths.push(workspace.join(format!("chapter-uid-{token}.css")));
        }
    }
    let mut styles: Vec<String> = Vec::new();
    let mut style_set: HashSet<String> = HashSet::new();
    let mut pending: Vec<(usize, Value)> = Vec::new();
    let mut cached_count = 0usize;
    for (idx, chapter) in chapters.iter().enumerate() {
        let uid = s(chapter.get("chapterUid").unwrap_or(&Value::Null));
        let valid_cached = cached_by_uid
            .get(&uid)
            .map(|(b, r, c)| {
                *b == body_paths[idx] && *r == review_paths[idx] && *c == css_paths[idx]
            })
            .unwrap_or(false);
        if valid_cached {
            cached_count += 1;
            let chapter_css = read_text(&css_paths[idx]).unwrap_or_default();
            if !chapter_css.is_empty() && !style_set.contains(&chapter_css) {
                styles.push(chapter_css.clone());
                style_set.insert(chapter_css);
            }
        } else {
            pending.push((idx + 1, chapter.clone()));
        }
    }
    if let Some(obj) = state.as_object_mut() {
        obj.insert("completed".into(), json!(cached_count));
    }
    atomic_text(&state_path, &json_dumps_py(&state))?;
    logger::out(&format!(
        "[RESUME] Reusing {cached_count} complete chapter(s) by UID; {} remain",
        pending.len()
    ));

    let mut images_state = ImageState::new(&workspace, &dead_path);
    let downloads = if pending.is_empty() {
        None
    } else {
        Some(assets::Downloads::begin(&workspace, &mut images_state)?)
    };
    let images_guard = Mutex::new(images_state);
    let state_guard = Mutex::new(state);
    let unresolved_guard: Mutex<HashMap<String, String>> = Mutex::new(HashMap::new());
    let throttle_guard = Mutex::new(Throttle::new(jobs.clamp(1, 4)));
    let total_chapters = chapters.len();
    let workers = jobs.clamp(1, 4).min(pending.len().max(1));
    let queue: Mutex<VecDeque<(usize, Value)>> = Mutex::new(VecDeque::from(pending));
    if workers <= 1 {
        loop {
            let next = { queue.lock().unwrap().pop_front() };
            let Some((index, chapter)) = next else {
                break;
            };
            let uid = s(chapter.get("chapterUid").unwrap_or(&Value::Null));
            let body_path = body_paths[index - 1].clone();
            let review_path = review_paths[index - 1].clone();
            let css_path = css_paths[index - 1].clone();
            let mut attempt = || {
                download_one(
                    &mut api,
                    &book,
                    book_id,
                    index,
                    total_chapters,
                    &chapter,
                    &body_path,
                    &review_path,
                    &css_path,
                    &images_guard,
                    &state_guard,
                    &state_path,
                    want_thoughts,
                    want_underlines,
                    underline_marks,
                )
            };
            run_chapter_with_retries(&uid, &mut attempt, &throttle_guard, &unresolved_guard);
        }
    } else {
        let credentials_ref = &credentials;
        let env_ref = &env;
        let book_ref = &book;
        let body_paths_ref = &body_paths;
        let review_paths_ref = &review_paths;
        let css_paths_ref = &css_paths;
        let state_path_ref = &state_path;
        let queue_ref = &queue;
        let images_ref = &images_guard;
        let state_ref = &state_guard;
        let unresolved_ref = &unresolved_guard;
        let throttle_ref = &throttle_guard;
        std::thread::scope(|scope| {
            for worker_id in 0..workers {
                scope.spawn(move || {
                    let lua = match lua_rt::load_lua(&env_ref.plugin_dir) {
                        Ok(l) => l,
                        Err(e) => {
                            logger::err(&format!(
                                "[WORKER] thread {worker_id} failed to load Lua runtime: {e}"
                            ));
                            let mut q = queue_ref.lock().unwrap();
                            let mut unresolved = unresolved_ref.lock().unwrap();
                            while let Some((_, ch)) = q.pop_front() {
                                let uid = s(ch.get("chapterUid").unwrap_or(&Value::Null));
                                unresolved
                                    .entry(uid)
                                    .or_insert_with(|| "worker initialization failed".to_string());
                            }
                            return;
                        }
                    };
                    let mut thread_api = match WeRead::new(credentials_ref, lua, env_ref.clone()) {
                        Ok(a) => a,
                        Err(e) => {
                            logger::err(&format!(
                                "[WORKER] thread {worker_id} failed to initialize HTTP client: {e}"
                            ));
                            let mut q = queue_ref.lock().unwrap();
                            let mut unresolved = unresolved_ref.lock().unwrap();
                            while let Some((_, ch)) = q.pop_front() {
                                let uid = s(ch.get("chapterUid").unwrap_or(&Value::Null));
                                unresolved
                                    .entry(uid)
                                    .or_insert_with(|| "worker initialization failed".to_string());
                            }
                            return;
                        }
                    };
                    loop {
                        let next = { queue_ref.lock().unwrap().pop_front() };
                        let Some((index, chapter)) = next else {
                            break;
                        };
                        let uid = s(chapter.get("chapterUid").unwrap_or(&Value::Null));
                        let body_path = body_paths_ref[index - 1].clone();
                        let review_path = review_paths_ref[index - 1].clone();
                        let css_path = css_paths_ref[index - 1].clone();
                        let mut attempt = || {
                            download_one(
                                &mut thread_api,
                                book_ref,
                                book_id,
                                index,
                                total_chapters,
                                &chapter,
                                &body_path,
                                &review_path,
                                &css_path,
                                images_ref,
                                state_ref,
                                state_path_ref,
                                want_thoughts,
                                want_underlines,
                                underline_marks,
                            )
                        };
                        run_chapter_with_retries(&uid, &mut attempt, throttle_ref, unresolved_ref);
                    }
                });
            }
        });
    }
    let images_state = images_guard.into_inner().unwrap();
    drop(downloads);
    let unresolved = unresolved_guard.into_inner().unwrap();
    let throttle = throttle_guard.into_inner().unwrap();
    let saved_dead = images::save_dead_cache(&images_state);
    if saved_dead > 0 {
        logger::out(&format!(
            "[IMAGE] remembered {saved_dead} dead image URL(s) for the next run"
        ));
    }
    let failed_path = workspace.join("failed_chapters.json");
    if !unresolved.is_empty() {
        let mut keys: Vec<&String> = unresolved.keys().collect();
        keys.sort();
        let map: Map<String, Value> = keys
            .into_iter()
            .map(|k| (k.clone(), Value::String(unresolved[k].clone())))
            .collect();
        atomic_text(
            &failed_path,
            &serde_json::to_string_pretty(&Value::Object(map))?,
        )?;
        if throttle.throttled {
            logger::out(&format!("[THROTTLED] WeRead rate limiting did not clear before the run finished; {} chapter(s) are missing for that reason. The checkpoint is intact -- run again to continue.", unresolved.len()));
        } else {
            logger::out(&format!("[INCOMPLETE] Scan reached all pending UIDs; {} unresolved chapter(s) remain. No EPUB/bundle will be published.", unresolved.len()));
        }
        return Err(EngErr::Msg(format!("{} chapter(s) remain unresolved; checkpoint is retained and EPUB publication was refused", unresolved.len())));
    } else {
        let _ = fs::remove_file(&failed_path);
    }

    // ---- aggregate coverage / omissions
    let mut annotation_coverage = Map::new();
    for k in [
        "underline_ranges",
        "embedded_markers",
        "chapters_with_underlines",
        "dropped_underline_ranges",
        "chapters_with_dropped_underlines",
    ] {
        annotation_coverage.insert(k.to_string(), json!(0));
    }
    let mut dropped_images = 0i64;
    let mut dropped_note_markers = 0i64;
    let mut chapters_with_dropped_images = 0i64;
    let mut chapters_with_missing_archive = 0i64;
    let mut dropped_image_samples: Vec<String> = Vec::new();
    let mut missing_underline_samples: Vec<String> = Vec::new();
    let mut audit_measured_chapters = 0i64;
    let mut audit_unmeasured_chapters = 0i64;
    let mut audit_verified = 0i64;
    let mut audit_unverified = 0i64;
    let mut audit_refused = 0i64;
    let mut chapters_with_unverified = 0i64;
    let mut chapters_with_refused = 0i64;
    let mut refused_reasons: Map<String, Value> = Map::new();
    let mut quote_mismatch_samples: Vec<Value> = Vec::new();
    let mut unplaced_details: Vec<Value> = Vec::new();
    let mut unplaced_total = 0i64;
    let mut fetch_failures: Map<String, Value> = Map::new();
    fetch_failures.insert("underlines".into(), json!(0));
    fetch_failures.insert("reviews".into(), json!(0));
    let mut chapters_with_fetch_failures = 0i64;
    for index in 1..=chapters.len() {
        let chapter_css = read_text(&css_paths[index - 1]).unwrap_or_default();
        if !chapter_css.is_empty() && !style_set.contains(&chapter_css) {
            styles.push(chapter_css.clone());
            style_set.insert(chapter_css);
        }
        let row: Value = serde_json::from_str(&read_text(&review_paths[index - 1])?)
            .map_err(|e| EngErr::Msg(format!("review row JSON: {e}")))?;
        let obj = row.as_object().cloned().unwrap_or_default();
        let failures = obj
            .get("annotation_fetch_failures")
            .and_then(|v| v.as_object());
        if let Some(fm) = failures {
            if fm.values().any(truthy) {
                chapters_with_fetch_failures += 1;
            }
            for kind in ["underlines", "reviews"] {
                let add = fm.get(kind).map(int_val).unwrap_or(0);
                let prev = fetch_failures.get(kind).map(int_val).unwrap_or(0);
                fetch_failures.insert(kind.to_string(), json!(prev + add));
            }
        }
        let cov_add = |k: &str| -> i64 { int_val(obj.get(k).unwrap_or(&Value::Null)) };
        annotation_coverage.insert(
            "underline_ranges".into(),
            json!(int_val(&annotation_coverage["underline_ranges"]) + cov_add("underline_ranges")),
        );
        annotation_coverage.insert(
            "embedded_markers".into(),
            json!(int_val(&annotation_coverage["embedded_markers"]) + cov_add("embedded_markers")),
        );
        let dropped = cov_add("dropped_underline_ranges");
        annotation_coverage.insert(
            "dropped_underline_ranges".into(),
            json!(int_val(&annotation_coverage["dropped_underline_ranges"]) + dropped),
        );
        if dropped > 0 {
            annotation_coverage.insert(
                "chapters_with_dropped_underlines".into(),
                json!(int_val(&annotation_coverage["chapters_with_dropped_underlines"]) + 1),
            );
        }
        let missing_ids: Vec<String> = obj
            .get("missing_underline_ids")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().map(s).collect())
            .unwrap_or_default();
        unplaced_total += missing_ids.len() as i64;
        let chapter = &chapters[index - 1];
        for ident in &missing_ids {
            if !missing_underline_samples.contains(ident) {
                missing_underline_samples.push(ident.clone());
            }
            if unplaced_details.len() < 200 {
                unplaced_details.push(json!({
                    "chapter": s(chapter.get("chapterUid").unwrap_or(&Value::Null)),
                    "title": s(chapter.get("title").unwrap_or(&Value::Null)),
                    "range": ident,
                }));
            }
        }
        let gone = cov_add("dropped_images");
        dropped_images += gone;
        dropped_note_markers += cov_add("dropped_note_marker_images");
        if gone > 0 {
            chapters_with_dropped_images += 1;
            if let Some(arr) = obj.get("dropped_image_urls").and_then(|v| v.as_array()) {
                for name_val in arr.iter().take(3) {
                    let name = s(name_val);
                    if !dropped_image_samples.contains(&name) {
                        dropped_image_samples.push(name);
                    }
                }
            }
        }
        let dropped_urls: Vec<String> = obj
            .get("dropped_image_urls")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().map(s).collect())
            .unwrap_or_default();
        if dropped_urls.iter().any(|x| x.starts_with("archive:")) {
            chapters_with_missing_archive += 1;
        }
        if cov_add("underline_ranges") > 0 {
            annotation_coverage.insert(
                "chapters_with_underlines".into(),
                json!(int_val(&annotation_coverage["chapters_with_underlines"]) + 1),
            );
        }
        let verified_v = obj.get("verified_underlines");
        let verified_is_int = matches!(verified_v, Some(Value::Number(n)) if n.as_i64().is_some());
        if !verified_is_int {
            audit_unmeasured_chapters += 1;
        } else {
            audit_measured_chapters += 1;
            let verified = int_val(verified_v.unwrap());
            let unverified = cov_add("unverified_underlines");
            let refused = cov_add("refused_underlines");
            audit_verified += verified;
            audit_unverified += unverified;
            audit_refused += refused;
            if unverified > 0 {
                chapters_with_unverified += 1;
            }
            if refused > 0 {
                chapters_with_refused += 1;
            }
            if let Some(rm) = obj
                .get("refused_underline_reasons")
                .and_then(|v| v.as_object())
            {
                for (reason, cnt) in rm {
                    let prev = refused_reasons.get(reason).map(int_val).unwrap_or(0);
                    refused_reasons.insert(reason.clone(), json!(prev + int_val(cnt)));
                }
            }
            if let Some(samples) = obj.get("quote_mismatch_samples").and_then(|v| v.as_array()) {
                for sample in samples {
                    if quote_mismatch_samples.len() < 10 {
                        quote_mismatch_samples.push(sample.clone());
                    }
                }
            }
        }
    }
    let n_dropped_ranges = int_val(&annotation_coverage["dropped_underline_ranges"]);
    if n_dropped_ranges > 0 {
        logger::out(&format!("[ANNOTATION] {n_dropped_ranges} underline(s) across {} chapter(s) were not placed in the text. Every chapter's prose is intact; only these highlights are missing, because WeRead would not supply an anchor this text could verify, and an unverified anchor would highlight the wrong words.", int_val(&annotation_coverage["chapters_with_dropped_underlines"])));
    }
    if dropped_images > 0 {
        logger::out(&format!("[ANNOTATION] {dropped_images} image(s) across {chapters_with_dropped_images} chapter(s) are no longer served by WeRead and were left out. Every chapter's text is complete."));
    }
    if audit_measured_chapters > 0 {
        let mut scope = format!("{audit_measured_chapters} chapter(s)");
        if audit_unmeasured_chapters > 0 {
            scope.push_str(&format!(", {audit_unmeasured_chapters} not measured"));
        }
        let reasons = refused_reasons
            .iter()
            .map(|(k, v)| format!("{k}={}", int_val(v)))
            .collect::<Vec<_>>()
            .join(", ");
        let reason_part = if reasons.is_empty() {
            String::new()
        } else {
            format!("; refused by reason: {reasons}")
        };
        logger::out(&format!("[ANNOTATION] Underline placement checked against the quoted text: {audit_verified} verified, {audit_unverified} placed but unproven, {audit_refused} refused, over {scope}{reason_part}."));
    } else {
        logger::out(&format!("[ANNOTATION] Underline placement was NOT checked against the quoted text on any of the {} chapter(s): every highlight in this book is unverified, and one sitting a few characters off the intended words would look identical to a correct one here.", chapters.len()));
    }

    let measured = audit_measured_chapters > 0;
    let mut omission_report = Map::new();
    omission_report.insert("text_complete".into(), json!(true));
    omission_report.insert("thoughts_requested".into(), json!(want_thoughts));
    omission_report.insert("underline_marks".into(), json!(underline_marks));
    omission_report.insert(
        "annotation_fetch_failures".into(),
        Value::Object(fetch_failures.clone()),
    );
    omission_report.insert(
        "chapters_with_annotation_fetch_failures".into(),
        json!(chapters_with_fetch_failures),
    );
    omission_report.insert(
        "underline_ranges_expected".into(),
        annotation_coverage["underline_ranges"].clone(),
    );
    omission_report.insert(
        "underline_marker_spans".into(),
        annotation_coverage["embedded_markers"].clone(),
    );
    omission_report.insert(
        "underlines_not_placed".into(),
        annotation_coverage["dropped_underline_ranges"].clone(),
    );
    omission_report.insert(
        "chapters_with_unplaced_underlines".into(),
        annotation_coverage["chapters_with_dropped_underlines"].clone(),
    );
    omission_report.insert(
        "underline_ranges_dropped".into(),
        annotation_coverage["dropped_underline_ranges"].clone(),
    );
    omission_report.insert(
        "chapters_with_dropped_underlines".into(),
        annotation_coverage["chapters_with_dropped_underlines"].clone(),
    );
    omission_report.insert(
        "missing_underline_examples".into(),
        Value::Array(
            missing_underline_samples
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    omission_report.insert(
        "underline_text_audit_measured".into(),
        json!(audit_measured_chapters > 0 && audit_unmeasured_chapters == 0),
    );
    omission_report.insert(
        "underlines_verified_by_text".into(),
        if measured {
            json!(audit_verified)
        } else {
            Value::Null
        },
    );
    omission_report.insert(
        "underlines_unverified_by_text".into(),
        if measured {
            json!(audit_unverified)
        } else {
            Value::Null
        },
    );
    omission_report.insert(
        "underlines_refused_by_audit".into(),
        if measured {
            json!(audit_refused)
        } else {
            Value::Null
        },
    );
    omission_report.insert(
        "chapters_with_unverified_underlines".into(),
        if measured {
            json!(chapters_with_unverified)
        } else {
            Value::Null
        },
    );
    omission_report.insert(
        "chapters_with_refused_underlines".into(),
        if measured {
            json!(chapters_with_refused)
        } else {
            Value::Null
        },
    );
    omission_report.insert(
        "underlines_refused_by_reason".into(),
        if measured {
            Value::Object(refused_reasons.clone())
        } else {
            Value::Null
        },
    );
    omission_report.insert(
        "underline_mismatch_examples".into(),
        if measured {
            Value::Array(quote_mismatch_samples)
        } else {
            Value::Null
        },
    );
    omission_report.insert("images_dropped".into(), json!(dropped_images));
    omission_report.insert("translation_mode".into(), json!(translation));
    omission_report.insert("translation_paragraphs".into(), json!(0));
    omission_report.insert("chapters_with_translation".into(), json!(0));
    omission_report.insert(
        "images_dropped_note_markers".into(),
        json!(dropped_note_markers),
    );
    omission_report.insert(
        "chapters_with_dropped_images".into(),
        json!(chapters_with_dropped_images),
    );
    omission_report.insert(
        "chapters_with_missing_archive".into(),
        json!(chapters_with_missing_archive),
    );
    omission_report.insert(
        "dropped_image_examples".into(),
        Value::Array(
            dropped_image_samples
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    omission_report.insert("reason_underlines".into(), json!("WeRead reported these highlights but would not supply an anchor this chapter's text could verify, so they were not placed. An unverified anchor would highlight the wrong words. This is deliberate, not a download failure."));
    omission_report.insert("reason_images".into(), json!("WeRead no longer serves these images (HTTP 403/404/410), or a single image exceeded the size cap and was skipped, or the chapter's image archive was unavailable (HTTP 4xx) and every image in it was skipped."));
    omission_report.insert("reason_placement_audit".into(), json!("underlines_verified_by_text counts highlights whose marked text equals the quote WeRead holds, proved by the plugin's own placement pass; underlines_unverified_by_text counts highlights that landed but could not be proved to sit on those words; underlines_refused_by_audit counts highlights WeRead reported that were deliberately not painted, broken down in underlines_refused_by_reason. All are null when the audit did not run."));
    omission_report.insert("unplaced_underline_total".into(), json!(unplaced_total));
    if !unplaced_details.is_empty() {
        omission_report.insert(
            "unplaced_underline_details".into(),
            Value::Array(unplaced_details),
        );
    }
    let dropped_annotations = DROPPED_ANNOTATION_FRAGMENTS.load(Ordering::SeqCst);
    if dropped_annotations > 0 {
        omission_report.insert(
            "annotation_fragments_dropped".into(),
            json!(dropped_annotations),
        );
        omission_report.insert("reason_annotations".into(), json!(format!(
            "这本书的目录把原文夹注拆成了独立章节（{dropped_annotations} 条），导出时已剔除：它们不是正文，逐条当章节下载会产出一个上万页、每页几十字的重复文件。结果是正文完整、注角标与注文不在成品里。")));
    }

    let mut css = format!("{}{}", styles.join("\n"), BASE_CSS);

    // cover
    let mut cover_path: Option<PathBuf> = None;
    let cover_url_opt = book
        .get("cover")
        .and_then(|v| v.as_str())
        .filter(|x| !x.is_empty())
        .map(|x| x.to_string());
    if let Some(cover_url) = cover_url_opt {
        let path = workspace.join("cover.image");
        let mut candidates: Vec<String> = Vec::new();
        for u in [images::hd_cover_url(&cover_url), cover_url.clone()] {
            if !candidates.contains(&u) {
                candidates.push(u);
            }
        }
        let mut ok = false;
        let web_base = api.env.web_base.clone();
        let cover_guard = |u: &str| crate::http_client::is_allowed_asset_url(u, &web_base);
        for url in candidates {
            if !cover_guard(&url) {
                continue;
            }
            match api.http.get_guarded_limited(
                &url,
                &[],
                30,
                true,
                &cover_guard,
                images::IMAGE_LIMIT,
            ) {
                Ok(resp) => {
                    if !(200..300).contains(&resp.status) {
                        continue;
                    }
                    if resp.body.len() > images::IMAGE_LIMIT {
                        return Err(EngErr::Msg("cover exceeds image size limit".into()));
                    }
                    if fs::write(&path, &resp.body).is_err() {
                        continue;
                    }
                    let data = fs::read(&path).unwrap_or_default();
                    if crate::appendix::image_extension(&data[..data.len().min(12)]).is_some() {
                        ok = true;
                        break;
                    }
                    let _ = fs::remove_file(&path);
                }
                Err(_) => continue,
            }
        }
        if ok {
            cover_path = Some(path);
        }
    }

    // Recheck after the network phase, immediately before publication.
    let previous = paths::package_manifest(&package_dir, book_id)?;
    let prev_manifest = previous.as_ref().unwrap_or(&Value::Null);
    if want_thoughts
        && omission_report
            .get("annotation_fetch_failures")
            .and_then(|v| v.as_object())
            .map(|m| m.values().any(truthy))
            .unwrap_or(false)
        && previous.is_some()
    {
        let prev = prev_manifest
            .get("omissions")
            .cloned()
            .unwrap_or(Value::Null);
        let prev_epub_name = prev_manifest
            .get("epub")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let prev_epub = package_dir.join(prev_epub_name);
        let prev_complete = prev.get("text_complete").map(truthy).unwrap_or(false)
            && prev.get("thoughts_requested").map(truthy).unwrap_or(false)
            && !prev
                .get("annotation_fetch_failures")
                .and_then(|v| v.as_object())
                .map(|m| m.values().any(truthy))
                .unwrap_or(false)
            && prev_epub.is_file();
        if prev_complete {
            return Err(EngErr::Msg("Annotation requests failed; preserved the previous complete export. Retry to fetch failed chapters.".into()));
        }
    }

    // Keep interrupted packaging inside the checkpoint. An unmarked sibling
    // cannot be safely reclaimed on the next run.
    let review_temp = workspace.join("reviews.jsonl.part");
    {
        use std::io::Write;
        let mut out = fs::File::create(&review_temp)?;
        for (local_index, chapter) in chapters.iter().enumerate() {
            let row_path = &review_paths[local_index];
            if !row_path.is_file() {
                return Err(EngErr::Msg("chapter review checkpoint is missing".into()));
            }
            let row: Value = serde_json::from_str(&read_text(row_path)?)?;
            if s(row.get("chapter_uid").unwrap_or(&Value::Null))
                != s(chapter.get("chapterUid").unwrap_or(&Value::Null))
            {
                return Err(EngErr::Msg("chapter review checkpoint UID mismatch".into()));
            }
            let line = serde_json::to_string(&row)?;
            out.write_all(line.as_bytes())?;
            out.write_all(b"\n")?;
        }
        out.flush()?;
    }

    // unified appendix
    let mut appendix_arg: Option<(Vec<(String, Vec<u8>)>, HashMap<String, PathBuf>)> = None;
    let mut appendix_manifest: Value = Value::Null;
    if unified_appendix {
        css.push('\n');
        css.push_str(APPENDIX_CSS);
        let entries: Vec<(String, String, PathBuf)> = chapters
            .iter()
            .enumerate()
            .map(|(i, ch)| {
                let uid = s(ch.get("chapterUid").unwrap_or(&Value::Null));
                let raw_title = ch.get("title").cloned().unwrap_or(Value::Null);
                let title = if truthy(&raw_title) {
                    s(&raw_title)
                } else {
                    format!("Chapter {}", i + 1)
                };
                (uid, title, body_paths[i].clone())
            })
            .collect();
        let include_notes = matches!(appendix_scope, "both" | "notes");
        let include_thoughts = matches!(appendix_scope, "both" | "thoughts");
        let (files, rewritten, mex) =
            build_appendix(&entries, &review_temp, include_notes, include_thoughts)
                .map_err(|e| EngErr::Msg(e.to_string()))?;
        appendix_manifest = mex;
        let bodies_dir = workspace.join("appendix-bodies");
        crate::util::secure_dir(&bodies_dir)?;
        let mut appendix_bodies: HashMap<String, PathBuf> = HashMap::new();
        for (uid, xhtml) in &rewritten {
            let body_copy = bodies_dir.join(format!("chapter-{}.body", safe_name(uid)));
            atomic_text(&body_copy, xhtml)?;
            appendix_bodies.insert(uid.clone(), body_copy);
        }
        appendix_arg = Some((files, appendix_bodies));
    }
    let appendix_notes = appendix_manifest
        .pointer("/appendix/notes")
        .map(truthy)
        .unwrap_or(false);
    omission_report.insert("notes_in_appendix".into(), json!(appendix_notes));
    let assets = assets::Assets::prepare(
        &workspace_images,
        &body_paths,
        &state_guard.into_inner().unwrap(),
        appendix_notes,
    )?;
    let epub_name = format!("{stem}.epub");
    let epub_path = package_dir.join(prev_manifest["epub"].as_str().unwrap_or(&epub_name));
    let temp_epub = workspace.join("book.epub.part");
    let appendix_ref = appendix_arg.as_ref().map(|(f, m)| (f.clone(), m.clone()));
    let (translated_paragraphs, chapters_with_translation) = write_repacked_epub(
        &temp_epub,
        &book,
        &chapters,
        &body_paths,
        &css,
        &assets.dir,
        cover_path.as_deref(),
        appendix_ref.as_ref(),
        translation,
    )
    .map_err(|e| EngErr::Msg(e.to_string()))?;
    drop(assets);
    omission_report.insert("translation_mode".into(), json!(translation));
    omission_report.insert(
        "translation_paragraphs".into(),
        json!(translated_paragraphs),
    );
    omission_report.insert(
        "chapters_with_translation".into(),
        json!(chapters_with_translation),
    );

    let manifest_chapters: Vec<Value> = chapters
        .iter()
        .enumerate()
        .map(|(i, ch)| {
            let title = ch.get("title").cloned().unwrap_or(Value::Null);
            let chap_idx = ch
                .get("chapterIdx")
                .cloned()
                .unwrap_or_else(|| json!(i + 1));
            json!({
                "chapterUid": s(ch.get("chapterUid").unwrap_or(&Value::Null)),
                "title": title,
                "chapterIdx": chap_idx,
            })
        })
        .collect();
    let mut manifest = Map::new();
    manifest.insert("version".into(), json!(1));
    manifest.insert("book_id".into(), Value::String(book_id.to_string()));
    manifest.insert(
        "title".into(),
        book.get("title").cloned().unwrap_or(Value::Null),
    );
    manifest.insert(
        "author".into(),
        Value::String(s(book.get("author").unwrap_or(&Value::Null))),
    );
    manifest.insert(
        "epub".into(),
        Value::String(
            epub_path
                .file_name()
                .and_then(|x| x.to_str())
                .unwrap_or("")
                .to_string(),
        ),
    );
    manifest.insert("epub_size".into(), json!(fs::metadata(&temp_epub)?.len()));
    manifest.insert("chapters".into(), Value::Array(manifest_chapters));
    manifest.insert("review_file".into(), json!("reviews.jsonl"));
    manifest.insert("embedded".into(), json!(true));
    manifest.insert(
        "annotation_coverage".into(),
        Value::Object(annotation_coverage),
    );
    let omission_value = Value::Object(omission_report);
    manifest.insert("omissions".into(), omission_value.clone());
    if let Some(obj) = appendix_manifest.as_object() {
        for (k, v) in obj {
            manifest.insert(k.clone(), v.clone());
        }
    }
    manifest.insert("epub_sha256".into(), json!(paths::file_digest(&temp_epub)?));
    let manifest = Value::Object(manifest);
    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    if paths::package_manifest(&package_dir, book_id)? != previous {
        return Err(EngErr::Msg(
            "Export directory changed during packaging".into(),
        ));
    }
    if let Some(prior) = &previous {
        crate::util::secure_dir(&package_dir)?;
        if paths::stage_replacement(&package_dir, prior, &manifest)? {
            fs::rename(&temp_epub, &epub_path)?;
        } else {
            crate::util::publish_new(&temp_epub, &epub_path)?;
        }
    } else {
        paths::publish_manifest(&workspace, &package_dir, &manifest_json)?;
        crate::util::publish_new(&temp_epub, &epub_path)?;
    }
    fs::rename(&review_temp, package_dir.join("reviews.jsonl"))?;
    if previous.is_some() {
        atomic_text(&package_dir.join("manifest.json"), &manifest_json)?;
    }
    let descriptor = json!({
        "version": 1,
        "manifest": "manifest.json",
        "reviews": "reviews.jsonl",
        "epub": epub_path.file_name().and_then(|x| x.to_str()).unwrap_or("").to_string(),
    });
    atomic_text(
        &package_dir.join("bundle.json"),
        &serde_json::to_string_pretty(&descriptor)?,
    )?;
    logger::out(&format!(
        "OMISSIONS {}",
        serde_json::to_string(&omission_value)?
    ));
    logger::out(&format!("EPUB {}", epub_path.display()));
    Ok(epub_path)
}
