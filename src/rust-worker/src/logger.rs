// Engine log routing. CLI mode writes to stdout/stderr; --serve captures each
// line and emits it as a {"id": n, "line": "..."} JSON record (mirrors
// weread_desktop._FrameWriter).
use serde_json::json;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static CAPTURE: Mutex<Option<serde_json::Value>> = Mutex::new(None);
static CAPTURE_FAILURE: Mutex<Option<String>> = Mutex::new(None);
static EMIT_LOCK: Mutex<()> = Mutex::new(());
static SERVE_MODE: AtomicBool = AtomicBool::new(false);

pub fn set_serve_mode(on: bool) {
    SERVE_MODE.store(on, Ordering::SeqCst);
}

pub fn set_capture(id: Option<serde_json::Value>) {
    if id.is_some() {
        *CAPTURE_FAILURE.lock().unwrap() = None;
    }
    *CAPTURE.lock().unwrap() = id;
}

pub fn take_capture_failure() -> Option<String> {
    CAPTURE_FAILURE.lock().unwrap().take()
}

pub fn emit_json(record: &serde_json::Value) {
    let _guard = EMIT_LOCK.lock().unwrap();
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "{}", record);
    let _ = lock.flush();
}

fn captured() -> Option<serde_json::Value> {
    CAPTURE.lock().unwrap().clone()
}

pub fn line(is_err: bool, text: &str) {
    let cap = captured();
    let trimmed = text.strip_suffix('\n').unwrap_or(text);
    for seg in trimmed.split('\n') {
        // Strip ANSI/terminal control bytes from untrusted text before output.
        let clean: String = seg
            .chars()
            .map(|c| if c.is_control() && c != '\t' { ' ' } else { c })
            .collect();
        if let Some(id) = &cap {
            if is_err && (clean.starts_with("FAILED ") || clean.starts_with("error: ")) {
                *CAPTURE_FAILURE.lock().unwrap() = Some(clean.clone());
            }
            emit_json(&json!({"id": id, "line": clean}));
        } else if is_err || SERVE_MODE.load(Ordering::SeqCst) {
            // Serve mode reserves stdout exclusively for JSON frames.
            eprintln!("{}", clean);
        } else {
            println!("{}", clean);
        }
    }
}

pub fn out(text: &str) {
    line(false, text);
}
pub fn err(text: &str) {
    line(true, text);
}
