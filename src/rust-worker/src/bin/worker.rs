// weread-worker: drop-in replacement for weread_worker.py's engine CLI
// (--check-auth / --search / --book-info / --probe-book / --shelf / <book_id> /
// --serve) plus --login QR flow.
use mlua::Lua;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use weread_worker::commands;
use weread_worker::creds;
use weread_worker::engine::{Env, WeRead};
use weread_worker::error::{error_kind_name, EngErr};
use weread_worker::export::export_book;
use weread_worker::logger;
use weread_worker::login;
use weread_worker::lua_rt;

struct Options {
    book_id: Option<String>,
    check_auth: bool,
    search: Option<String>,
    book_info: Option<String>,
    probe_book: Option<String>,
    probe_chapter: Option<String>,
    shelf: bool,
    output: Option<PathBuf>,
    jobs: i64,
    no_thoughts: bool,
    no_annotations: bool,
    no_underline_marks: bool,
    unified_appendix: bool,
    appendix_scope: String,
    translation: String,
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        book_id: None,
        check_auth: false,
        search: None,
        book_info: None,
        probe_book: None,
        probe_chapter: None,
        shelf: false,
        output: None,
        jobs: 1,
        no_thoughts: false,
        no_annotations: false,
        no_underline_marks: false,
        unified_appendix: false,
        appendix_scope: "both".into(),
        translation: "bilingual".into(),
    };
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        let mut next = |name: &str| -> Result<String, String> {
            i += 1;
            if i >= args.len() {
                return Err(format!("argument {name}: expected one argument"));
            }
            Ok(args[i].clone())
        };
        match a.as_str() {
            "--check-auth" => o.check_auth = true,
            "--shelf" => o.shelf = true,
            "--no-thoughts" => o.no_thoughts = true,
            "--no-annotations" => o.no_annotations = true,
            "--no-underline-marks" => o.no_underline_marks = true,
            "--unified-appendix" => o.unified_appendix = true,
            "--search" => o.search = Some(next("--search")?),
            "--book-info" => o.book_info = Some(next("--book-info")?),
            "--probe-book" => o.probe_book = Some(next("--probe-book")?),
            "--probe-chapter" => o.probe_chapter = Some(next("--probe-chapter")?),
            "--output" => o.output = Some(PathBuf::from(next("--output")?)),
            "--jobs" => {
                let v = next("--jobs")?;
                o.jobs = v
                    .parse::<i64>()
                    .map_err(|_| format!("argument --jobs: invalid int value: '{v}'"))?;
            }
            "--appendix-scope" => {
                let v = next("--appendix-scope")?;
                if !matches!(v.as_str(), "both" | "notes" | "thoughts") {
                    return Err(format!("argument --appendix-scope: invalid choice: '{v}' (choose from 'both', 'notes', 'thoughts')"));
                }
                o.appendix_scope = v;
            }
            "--translation" => {
                let v = next("--translation")?;
                if !matches!(v.as_str(), "bilingual" | "translation" | "original") {
                    return Err(format!("argument --translation: invalid choice: '{v}' (choose from 'bilingual', 'translation', 'original')"));
                }
                o.translation = v;
            }
            other if other.starts_with('-') => {
                return Err(format!("unrecognized arguments: {other}"))
            }
            other => {
                if o.book_id.is_none() {
                    o.book_id = Some(other.to_string());
                } else {
                    return Err(format!("unrecognized arguments: {other}"));
                }
            }
        }
        i += 1;
    }
    if !o.check_auth
        && o.search.is_none()
        && o.book_info.is_none()
        && o.probe_book.is_none()
        && !o.shelf
        && o.book_id.is_none()
    {
        return Err(
            "book_id is required unless --check-auth, --search, or --probe-book is used".into(),
        );
    }
    if o.jobs != 1 {
        return Err("--jobs 只支持 1：本软件只支持排队串行下载，不支持并发；并发请求容易触发微信读书风控甚至封号".into());
    }
    Ok(o)
}

fn run_main_args(args: &[String], warm_lua: Option<&Lua>) -> i32 {
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            logger::err(&format!("error: {e}"));
            return 2;
        }
    };
    let underline_marks = !o.no_underline_marks;
    let mut want_thoughts = !o.no_thoughts;
    let want_underlines = !o.no_annotations && (underline_marks || want_thoughts);
    if !want_underlines {
        want_thoughts = false;
    }
    let mut unified_appendix = o.unified_appendix;
    let mut appendix_scope = if unified_appendix {
        o.appendix_scope.clone()
    } else {
        "both".to_string()
    };
    if unified_appendix && matches!(appendix_scope.as_str(), "both" | "thoughts") && !want_thoughts
    {
        logger::out(&format!("[APPENDIX] --appendix-scope {appendix_scope} needs thoughts, but --no-thoughts/--no-annotations disabled them; the appendix will carry notes only"));
        appendix_scope = if appendix_scope == "both" {
            "notes".to_string()
        } else {
            String::new()
        };
    }
    if unified_appendix && appendix_scope.is_empty() {
        unified_appendix = false;
        logger::out("[APPENDIX] --unified-appendix ignored: the requested scope was thoughts but thoughts are disabled");
    }
    let run = || -> Result<Option<PathBuf>, EngErr> {
        let env = Env::from_env(o.output.clone()).map_err(EngErr::Msg)?;
        let credentials = creds::load_credentials().map_err(EngErr::Msg)?;
        let lua = match warm_lua {
            Some(l) => l.clone(),
            None => lua_rt::load_lua(&env.plugin_dir).map_err(EngErr::Msg)?,
        };
        let mut api = WeRead::new(&credentials, lua, env)?;
        if o.check_auth {
            commands::check_auth(&mut api)?;
            return Ok(None);
        }
        if let Some(kw) = &o.search {
            commands::search(&mut api, kw)?;
            return Ok(None);
        }
        if let Some(bid) = &o.book_info {
            commands::book_info(&mut api, bid)?;
            return Ok(None);
        }
        if let Some(bid) = &o.probe_book {
            commands::probe_book(
                &mut api,
                bid,
                o.probe_chapter.as_deref(),
                want_thoughts,
                want_underlines,
            )?;
            return Ok(None);
        }
        if o.shelf {
            commands::shelf_books(&mut api)?;
            return Ok(None);
        }
        let book_id = o.book_id.clone().unwrap();
        let output = o
            .output
            .clone()
            .unwrap_or_else(|| creds::private_dir().join("exports"));
        drop(api);
        let epub = export_book(
            &book_id,
            &output,
            o.jobs as usize,
            want_thoughts,
            want_underlines,
            unified_appendix,
            &appendix_scope,
            &o.translation,
            underline_marks,
        )?;
        Ok(Some(epub))
    };
    match run() {
        Ok(Some(path)) => {
            logger::out(&format!("DONE {}", path.display()));
            0
        }
        Ok(None) => 0,
        Err(e) => {
            let msg: String = e.to_string().chars().take(300).collect();
            logger::err(&format!("FAILED {} {}", error_kind_name(&e), msg));
            1
        }
    }
}

fn serve_forever() -> i32 {
    logger::set_serve_mode(true);
    let warm_lua = match Env::from_env(None).and_then(|env| lua_rt::load_lua(&env.plugin_dir)) {
        Ok(l) => l,
        Err(e) => {
            println!(
                "{}",
                json!({"event": "fatal", "detail": format!("RuntimeError: {e}")})
            );
            let _ = std::io::stdout().flush();
            return 1;
        }
    };
    println!("{}", json!({"event": "ready"}));
    let _ = std::io::stdout().flush();
    let stdin = std::io::stdin();
    for raw in stdin.lock().lines() {
        let raw = match raw {
            Ok(l) => l,
            Err(_) => break,
        };
        let text = raw.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let obj = match request.as_object() {
            Some(o) => o,
            None => continue,
        };
        let request_id = obj.get("id").cloned().unwrap_or(Value::Null);
        let command = obj
            .get("cmd")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if command == "quit" {
            logger::emit_json(&json!({"id": request_id, "event": "end", "code": 0}));
            break;
        }
        let cmd_args = obj
            .get("args")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let arg_str = |key: &str| -> String {
            match cmd_args.get(key) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(v) => v.to_string(),
            }
        };
        let argv: Option<Vec<String>> = match command.as_str() {
            "auth" => Some(vec!["--check-auth".into()]),
            "shelf" => Some(vec!["--shelf".into()]),
            "search" => Some(vec!["--search".into(), arg_str("keyword")]),
            "book-info" => Some(vec!["--book-info".into(), arg_str("bookId")]),
            "probe" => {
                let mut v = vec!["--probe-book".into(), arg_str("bookId")];
                let chapter = arg_str("chapter");
                if !chapter.is_empty() {
                    v.push("--probe-chapter".into());
                    v.push(chapter);
                }
                Some(v)
            }
            _ => None,
        };
        let argv = match argv {
            Some(a) => a,
            None => {
                logger::emit_json(&json!({
                    "id": request_id, "event": "end", "code": 2,
                    "detail": format!("unknown command '{command}'"),
                }));
                continue;
            }
        };
        logger::emit_json(&json!({"id": request_id, "event": "begin"}));
        logger::set_capture(Some(request_id.clone()));
        let code = run_main_args(&argv, Some(&warm_lua));
        logger::set_capture(None);
        logger::emit_json(&json!({"id": request_id, "event": "end", "code": code}));
    }
    0
}

fn print_help() {
    println!("usage: weread-worker [-h] [--check-auth] [--search SEARCH] [--book-info BOOK_INFO]");
    println!("                     [--probe-book PROBE_BOOK] [--probe-chapter PROBE_CHAPTER]");
    println!("                     [--shelf] [--serve] [--login] [--output OUTPUT] [--jobs 1]");
    println!("                     [--no-thoughts] [--no-annotations] [--no-underline-marks]");
    println!("                     [--unified-appendix] [--appendix-scope both|notes|thoughts]");
    println!("                     [--translation bilingual|translation|original] [book_id]");
    println!(
        "下载只支持排队串行（--jobs 固定为 1），不支持并发；并发请求容易触发微信读书风控甚至封号。"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        print_help();
        std::process::exit(0);
    }
    if args.len() > 1 && args[1..].iter().any(|a| a == "--login") {
        std::process::exit(login::run_login());
    }
    if args.iter().skip(1).any(|a| a == "--serve") {
        std::process::exit(serve_forever());
    }
    let code = run_main_args(&args[1..], None);
    std::process::exit(code);
}
