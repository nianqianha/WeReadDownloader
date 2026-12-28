// CLI subcommands mirroring weread_desktop main(): --check-auth, --search,
// --book-info, --shelf, --probe-book.
use crate::engine::{truthy, WeRead};
use crate::error::{EResult, EngErr};
use crate::logger;
use crate::lua_rt;
use serde_json::{json, Map, Value};
use std::time::Instant;

const SEARCH_FIELDS: [&str; 7] = [
    "bookId",
    "title",
    "author",
    "cover",
    "newRating",
    "newRatingCount",
    "category",
];

fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.replace(['\t', '\r', '\n'], " "),
        other => other.to_string().replace(['\t', '\r', '\n'], " "),
    }
}

fn clean_str(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.replace(['\t', '\r', '\n'], " ").trim().to_string(),
        Some(Value::Bool(b)) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other
            .to_string()
            .replace(['\t', '\r', '\n'], " ")
            .trim()
            .to_string(),
    }
}

pub fn search_row(book: &Value) -> String {
    let empty = Map::new();
    let obj = book.as_object().unwrap_or(&empty);
    SEARCH_FIELDS
        .iter()
        .map(|f| clean_str(obj.get(*f)))
        .collect::<Vec<_>>()
        .join("\t")
}

pub fn search_meta(book_id: Option<&Value>, category: Option<&Value>) -> String {
    format!(
        "SEARCH_META\t{}\t{}",
        clean_str(book_id),
        clean_str(category)
    )
}

pub fn check_auth(api: &mut WeRead) -> EResult<()> {
    let response = api.gateway("/shelf/sync", &json!({}))?;
    let shelf = response.get("books").cloned().unwrap_or(Value::Null);
    let count = match shelf {
        Value::Array(a) => a.len().to_string(),
        _ => "available".to_string(),
    };
    logger::out(&format!("AUTH_OK; shelf entries: {count}"));
    Ok(())
}

pub fn search(api: &mut WeRead, keyword: &str) -> EResult<()> {
    let response = api.gateway("/store/search", &json!({"keyword": keyword, "count": 20}))?;
    let mut books: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(groups) = response.get("results").and_then(|v| v.as_array()) {
        for group in groups {
            let gobj = match group.as_object() {
                Some(o) => o,
                None => continue,
            };
            let entries = match gobj.get("books").and_then(|v| v.as_array()) {
                Some(a) => a,
                None => continue,
            };
            for entry in entries {
                let eobj = match entry.as_object() {
                    Some(o) => o,
                    None => continue,
                };
                let book_val = if let Some(b) = eobj.get("bookInfo") {
                    if b.is_object() {
                        b.clone()
                    } else {
                        entry.clone()
                    }
                } else {
                    entry.clone()
                };
                let bobj = match book_val.as_object() {
                    Some(o) => o,
                    None => continue,
                };
                let book_id = clean_str(bobj.get("bookId"));
                if book_id.is_empty() || seen.contains(&book_id) {
                    continue;
                }
                seen.insert(book_id);
                books.push(book_val);
            }
        }
    }
    for book in &books {
        logger::out(&search_row(book));
    }
    // rich categories bounded to 6 books / 4s
    let started = Instant::now();
    for book in books.iter_mut().take(6) {
        if started.elapsed().as_secs_f64() > 4.0 {
            break;
        }
        let book_id = clean_str(book.get("bookId"));
        if book_id.is_empty() {
            continue;
        }
        let response = match api.gateway_timeout("/book/info", &json!({"bookId": book_id}), 8) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let source = response
            .get("book")
            .or_else(|| response.get("bookInfo"))
            .unwrap_or(&response);
        if source.is_object() {
            let cat = source.get("category").cloned().unwrap_or(Value::Null);
            let cat = if truthy(&cat) { cat } else { json!("") };
            if let Some(obj) = book.as_object_mut() {
                obj.insert("category".into(), cat);
            }
        }
    }
    for book in &books {
        let obj = book.as_object();
        logger::out(&search_meta(
            obj.and_then(|o| o.get("bookId")),
            obj.and_then(|o| o.get("category")),
        ));
    }
    Ok(())
}

const BOOK_INFO_FIELDS: [&str; 13] = [
    "bookId",
    "title",
    "author",
    "cover",
    "intro",
    "category",
    "publisher",
    "publishTime",
    "isbn",
    "newRating",
    "newRatingCount",
    "newRatingDetail",
    "deepLink",
];

pub fn book_info(api: &mut WeRead, book_id: &str) -> EResult<()> {
    let response = api.gateway("/book/info", &json!({"bookId": book_id}))?;
    let source = response
        .get("book")
        .filter(|v| truthy(v))
        .or_else(|| response.get("bookInfo").filter(|v| truthy(v)))
        .unwrap_or(&response);
    let sobj = source.as_object();
    let mut data = Map::new();
    for key in BOOK_INFO_FIELDS {
        let val = sobj.and_then(|o| o.get(key)).cloned().unwrap_or(json!(""));
        data.insert(key.to_string(), val);
    }
    let bid = data.get("bookId").cloned().unwrap_or(json!(""));
    let bid = if truthy(&bid) {
        py_str(&bid)
    } else {
        book_id.to_string()
    };
    data.insert("bookId".into(), Value::String(bid));
    logger::out(&format!(
        "BOOK_INFO\t{}",
        serde_json::to_string(&Value::Object(data))?
    ));
    Ok(())
}

const SHELF_FIELDS: [&str; 10] = [
    "bookId",
    "title",
    "author",
    "cover",
    "category",
    "intro",
    "newRating",
    "newRatingCount",
    "finishReading",
    "secret",
];

pub fn shelf_books(api: &mut WeRead) -> EResult<()> {
    let response = api.gateway("/shelf/sync", &json!({}))?;
    let books = response.get("books").cloned().unwrap_or(Value::Null);
    let arr = match books.as_array() {
        Some(a) => a,
        None => {
            logger::out("SHELF\t[]");
            return Ok(());
        }
    };
    let mut rows: Vec<Value> = Vec::new();
    for book in arr {
        let obj = match book.as_object() {
            Some(o) => o,
            None => continue,
        };
        let mut row = Map::new();
        for key in SHELF_FIELDS {
            row.insert(key.to_string(), obj.get(key).cloned().unwrap_or(json!("")));
        }
        let bid = row.get("bookId").cloned().unwrap_or(json!(""));
        let bid = if truthy(&bid) {
            py_str(&bid)
        } else {
            String::new()
        };
        if bid.is_empty() {
            continue;
        }
        row.insert("bookId".into(), Value::String(bid));
        rows.push(Value::Object(row));
    }
    logger::out(&format!(
        "SHELF\t{}",
        serde_json::to_string(&Value::Array(rows))?
    ));
    Ok(())
}

pub fn probe_book(
    api: &mut WeRead,
    book_id: &str,
    chapter_uid: Option<&str>,
    want_thoughts: bool,
    want_underlines: bool,
) -> EResult<()> {
    let (book, chapters) = api.fetch_book(book_id)?;
    let chapter = match chapter_uid {
        Some(uid) => chapters
            .iter()
            .find(|row| crate::engine::str_of(row.get("chapterUid").unwrap_or(&Value::Null)) == uid)
            .cloned(),
        None => chapters.first().cloned(),
    }
    .ok_or_else(|| EngErr::Msg("chapter UID is not present in the book catalog".into()))?;
    let chapter_uid_val = chapter.get("chapterUid").cloned().unwrap_or(Value::Null);
    let (raw_xhtml, _css) = api.chapter_html(&book, &chapter)?;
    let (underlines, reviews) =
        api.annotations(book_id, &chapter_uid_val, want_thoughts, want_underlines)?;
    let (injected, _css2) = lua_rt::inject(
        &api.lua,
        &raw_xhtml,
        &underlines,
        &Value::Array(reviews.clone()),
        book_id,
    )
    .map_err(EngErr::Msg)?;
    let pages: usize = reviews
        .iter()
        .map(|row| {
            row.get("pageReviews")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
        })
        .sum();
    let has_body = regex::Regex::new(r"(?i)<body\b")
        .unwrap()
        .is_match(&raw_xhtml);
    let price = chapter.get("price").cloned().unwrap_or(json!(0));
    let paid = chapter.get("paid").cloned().unwrap_or(json!("unknown"));
    let underline_count = underlines
        .get("underlines")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    logger::out(&format!(
        "PROBE_OK; chapter_uid: {} catalog_chapters: {} source_bytes: {} has_xhtml_body: {} price: {} paid_flag: {} underlines: {} review_ranges: {} thought_pages: {} want_thoughts: {} embedded_markers: {}",
        py_str(&chapter_uid_val), chapters.len(), raw_xhtml.len(),
        if has_body { "True" } else { "False" }, py_str(&price), py_str(&paid),
        underline_count, reviews.len(), pages, if want_thoughts { "1" } else { "0" },
        injected.matches("wr-underline").count(),
    ));
    Ok(())
}
