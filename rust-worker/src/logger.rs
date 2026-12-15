// Engine log routing. CLI mode writes to stdout/stderr; --serve captures each
// line and emits it as a {"id": n, "line": "..."} JSON record (mirrors
// weread_desktop._FrameWriter).
use serde_json::json;
use std::io::Write;
use std::sync::Mutex;

static CAPTURE: Mutex<Option<serde_json::Value>> = Mutex::new(None);
static EMIT_LOCK: Mutex<()> = Mutex::new(());

pub fn set_capture(id: Option<serde_json::Value>) {
    *CAPTURE.lock().unwrap() = id;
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
        if let Some(id) = &cap {
            emit_json(&json!({"id": id, "line": seg}));
        } else if is_err {
            eprintln!("{}", seg);
        } else {
            println!("{}", seg);
        }
    }
}

pub fn out(text: &str) {
    line(false, text);
}
pub fn err(text: &str) {
    line(true, text);
}
