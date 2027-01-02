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
use weread_worker::verify;

struct Options {
    book_id: Option<String>,
    check_auth: bool,
    search: Option<String>,
    book_info: Option<String>,
    probe_book: Option<String>,
    probe_chapter: Option<String>,
    verify_exports: Option<PathBuf>,
    shelf: bool,
    output: Option<PathBuf>,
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
        verify_exports: None,
        shelf: false,
        output: None,
        no_thoughts: false,
        no_annotations: false,
        no_underline_marks: false,
        unified_appendix: false,
        appendix_scope: "both".into(),
        translation: "bilingual".into(),
    };
    let mut jobs = 1;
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
            "--verify-exports" => o.verify_exports = Some(PathBuf::from(next("--verify-exports")?)),
            "--output" => o.output = Some(PathBuf::from(next("--output")?)),
            "--jobs" => {
                let v = next("--jobs")?;
                jobs = v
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
        && o.verify_exports.is_none()
        && !o.shelf
        && o.book_id.is_none()
    {
        return Err(
            "book_id is required unless --check-auth, --search, or --probe-book is used".into(),
        );
    }
    if jobs != 1 {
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
        if let Some(root) = &o.verify_exports {
            let summary = verify::verify_export_tree(root);
            for (name, reason) in &summary.failed {
                logger::out(&format!("VERIFY_FAIL {name}: {reason}"));
            }
            logger::out(&format!(
                "VERIFY_SUMMARY ok={} fail={}",
                summary.ok,
                summary.failed.len()
            ));
            if !summary.failed.is_empty() {
                return Err(EngErr::Msg(format!(
                    "EPUB 校验发现 {} 项问题",
                    summary.failed.len()
                )));
            }
            return Ok(None);
        }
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
            1,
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

fn serve_command_argv(command: &str, cmd_args: &Value) -> Result<Vec<String>, String> {
    let arg_str = |key: &str| -> String {
        match cmd_args.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::Null) | None => String::new(),
            Some(v) => v.to_string(),
        }
    };
    let flag = |key: &str| -> bool {
        match cmd_args.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(v)) => v == "1" || v.eq_ignore_ascii_case("true"),
            Some(Value::Number(n)) => n.as_i64() == Some(1),
            _ => false,
        }
    };
    match command {
        "auth" => Ok(vec!["--check-auth".into()]),
        "shelf" => Ok(vec!["--shelf".into()]),
        "search" => Ok(vec!["--search".into(), arg_str("keyword")]),
        "book-info" => Ok(vec!["--book-info".into(), arg_str("bookId")]),
        "probe" => {
            let mut v = vec!["--probe-book".into(), arg_str("bookId")];
            let chapter = arg_str("chapter");
            if !chapter.is_empty() {
                v.push("--probe-chapter".into());
                v.push(chapter);
            }
            Ok(v)
        }
        "export" => {
            let book_id = arg_str("bookId");
            if book_id.is_empty() {
                return Err("export requires bookId".into());
            }
            if cmd_args.get("jobs").is_some_and(|v| v.as_i64() != Some(1)) {
                return Err("export only supports serial mode (jobs=1)".into());
            }
            let mut v = vec![book_id];
            let output = arg_str("output");
            if !output.is_empty() {
                v.push("--output".into());
                v.push(output);
            }
            if flag("noThoughts") {
                v.push("--no-thoughts".into());
            }
            if flag("noAnnotations") {
                v.push("--no-annotations".into());
            }
            if flag("noUnderlineMarks") {
                v.push("--no-underline-marks".into());
            }
            if flag("unifiedAppendix") {
                v.push("--unified-appendix".into());
            }
            let scope = arg_str("appendixScope");
            if !scope.is_empty() {
                v.push("--appendix-scope".into());
                v.push(scope);
            }
            let translation = arg_str("translation");
            if !translation.is_empty() {
                v.push("--translation".into());
                v.push(translation);
            }
            Ok(v)
        }
        _ => Err(format!("unknown command '{command}'")),
    }
}

fn terminal_event(request_id: &Value, code: i32, book_id: &str, failure: Option<String>) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("id".into(), request_id.clone());
    out.insert(
        "event".into(),
        Value::String(if code == 0 { "done" } else { "error" }.into()),
    );
    if !book_id.is_empty() {
        out.insert("bookId".into(), Value::String(book_id.to_string()));
    }
    if code != 0 {
        out.insert(
            "message".into(),
            Value::String(
                failure.unwrap_or_else(|| format!("command failed with exit code {code}")),
            ),
        );
    }
    Value::Object(out)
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
        let cmd_args_val = Value::Object(cmd_args);
        let book_id = cmd_args_val
            .get("bookId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let argv = match serve_command_argv(command.as_str(), &cmd_args_val) {
            Ok(a) => a,
            Err(detail) => {
                logger::emit_json(&terminal_event(
                    &request_id,
                    2,
                    &book_id,
                    Some(detail.clone()),
                ));
                logger::emit_json(&json!({
                    "id": request_id, "event": "end", "code": 2,
                    "detail": detail,
                }));
                continue;
            }
        };
        logger::emit_json(&json!({"id": request_id, "event": "begin"}));
        logger::set_capture(Some(request_id.clone()));
        let code = run_main_args(&argv, Some(&warm_lua));
        let failure = logger::take_capture_failure();
        logger::set_capture(None);
        logger::emit_json(&terminal_event(&request_id, code, &book_id, failure));
        logger::emit_json(&json!({"id": request_id, "event": "end", "code": code}));
    }
    0
}

fn print_help() {
    println!("usage: weread-worker [-h] [--check-auth] [--search SEARCH] [--book-info BOOK_INFO]");
    println!("                     [--probe-book PROBE_BOOK] [--probe-chapter PROBE_CHAPTER]");
    println!("                     [--verify-exports DIR] [--shelf] [--serve] [--login]");
    println!("                     [--output OUTPUT] [--jobs 1]");
    println!("                     [--no-thoughts] [--no-annotations] [--no-underline-marks]");
    println!("                     [--unified-appendix] [--appendix-scope both|notes|thoughts]");
    println!("                     [--translation bilingual|translation|original] [book_id]");
    println!(
        "下载只支持排队串行（--jobs 固定为 1），不支持并发；并发请求容易触发微信读书风控甚至封号。"
    );
}

fn bridge_exit(value: Value) -> i32 {
    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
    println!("{value}");
    let _ = std::io::stdout().flush();
    if ok {
        0
    } else {
        1
    }
}

fn bridge_error(message: impl Into<String>) -> Value {
    json!({"ok": false, "error": message.into()})
}

fn read_stdin_json() -> Result<Value, String> {
    use std::io::Read;
    let mut raw = String::new();
    std::io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| format!("读取输入失败：{e}"))?;
    serde_json::from_str(&raw).map_err(|_| "输入不是有效 JSON".to_string())
}

fn input_string(input: &Value, key: &str) -> Result<String, String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("缺少 {key}"))
}

fn run_credential_status() -> i32 {
    match creds::credential_status() {
        Ok(st) => bridge_exit(json!({
            "ok": true,
            "has_api_key": st.has_api_key,
            "has_session": st.has_session,
            "creds_ok": st.creds_ok,
            "account_name": st.account_name,
        })),
        Err(e) => bridge_exit(bridge_error(e)),
    }
}

fn run_save_manual_credentials() -> i32 {
    let result = read_stdin_json().and_then(|input| {
        let api_key = input_string(&input, "api_key")?;
        let skey = input_string(&input, "skey")?;
        creds::save_manual_credentials(&api_key, &skey)
    });
    match result {
        Ok(()) => bridge_exit(json!({"ok": true})),
        Err(e) => bridge_exit(bridge_error(e)),
    }
}

fn run_set_api_key() -> i32 {
    let result = read_stdin_json().and_then(|input| {
        let api_key = input_string(&input, "api_key")?;
        creds::set_api_key(&api_key)
    });
    match result {
        Ok(()) => bridge_exit(json!({"ok": true})),
        Err(e) => bridge_exit(bridge_error(e)),
    }
}

fn run_clear_session() -> i32 {
    match creds::clear_session_preserving_api_key() {
        Ok(removed) => bridge_exit(json!({"ok": true, "removed": removed})),
        Err(e) => bridge_exit(bridge_error(e)),
    }
}

fn run_clear_all_credentials() -> i32 {
    match creds::clear_all_credentials() {
        Ok(removed) => bridge_exit(json!({"ok": true, "removed": removed})),
        Err(e) => bridge_exit(bridge_error(e)),
    }
}

fn main() {
    if std::env::args_os().nth(1).is_some_and(|v| v == "--version") {
        println!(concat!("WeReadWorker@", env!("CARGO_PKG_VERSION"), ";"));
        return;
    }
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        print_help();
        std::process::exit(0);
    }
    for arg in args.iter().skip(1) {
        let code = match arg.as_str() {
            "--credential-status" => Some(run_credential_status()),
            "--save-manual-credentials" => Some(run_save_manual_credentials()),
            "--set-api-key" => Some(run_set_api_key()),
            "--clear-session" => Some(run_clear_session()),
            "--clear-all-credentials" => Some(run_clear_all_credentials()),
            _ => None,
        };
        if let Some(code) = code {
            std::process::exit(code);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_only_accepts_serial_jobs() {
        assert!(parse_args(&["123".into()]).is_ok());
        assert!(parse_args(&["123".into(), "--jobs".into(), "1".into()]).is_ok());
        for value in ["-1", "0", "2", "bad"] {
            assert!(parse_args(&["123".into(), "--jobs".into(), value.into()]).is_err());
        }
        let default = serve_command_argv("export", &json!({"bookId":"123"})).unwrap();
        assert_eq!(
            default,
            serve_command_argv("export", &json!({"bookId":"123","jobs":1})).unwrap()
        );
        for value in [
            json!(-1),
            json!(0),
            json!(2),
            json!(1.0),
            json!(1.5),
            json!("1"),
            json!("2"),
            json!(true),
            json!(false),
            json!(null),
            json!([]),
            json!({}),
        ] {
            assert!(serve_command_argv("export", &json!({"bookId":"123","jobs":value})).is_err());
        }
    }

    #[test]
    fn serve_maps_probe_and_export_commands() {
        let probe = serve_command_argv("probe", &json!({"bookId": "123", "chapter": "7"})).unwrap();
        assert_eq!(probe, vec!["--probe-book", "123", "--probe-chapter", "7"]);

        let export = serve_command_argv(
            "export",
            &json!({
                "bookId": "123",
                "output": "C:/out",
                "noThoughts": true,
                "unifiedAppendix": true,
                "appendixScope": "notes",
                "translation": "original",
                "jobs": 1
            }),
        )
        .unwrap();
        assert_eq!(export[0], "123");
        assert!(export.contains(&"--output".to_string()));
        assert!(export.contains(&"--no-thoughts".to_string()));
        assert!(export.contains(&"--unified-appendix".to_string()));
        assert!(export.contains(&"--appendix-scope".to_string()));
        assert!(export.contains(&"--translation".to_string()));
        assert!(serve_command_argv("export", &json!({})).is_err());
        assert!(serve_command_argv("nope", &json!({})).is_err());
    }

    #[test]
    fn serve_terminal_events_include_book_id_and_message() {
        let ok = terminal_event(&json!(7), 0, "123", None);
        assert_eq!(ok["event"], "done");
        assert_eq!(ok["bookId"], "123");
        assert!(ok.get("message").is_none());

        let err = terminal_event(&json!(8), 1, "123", Some("FAILED RuntimeError: x".into()));
        assert_eq!(err["event"], "error");
        assert_eq!(err["bookId"], "123");
        assert_eq!(err["message"], "FAILED RuntimeError: x");
    }
}
