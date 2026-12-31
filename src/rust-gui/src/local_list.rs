use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

// Returning to a page can pick up changes made outside the app. Switching
// between the shelf and storage in quick succession shares the same result.
const MAX_AGE: Duration = Duration::from_secs(30);
const INTERRUPTED: &str = "后台读取中断，请重试。";

#[derive(Default)]
pub(crate) struct ReadRequest {
    cancelled: AtomicBool,
    guard: Mutex<()>,
}

impl ReadRequest {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    // Check cancellation inside the critical section. Once a cancellation
    // is followed by a successful try_lock, no file lock can be taken again.
    pub(crate) fn enter_guard(&self) -> Option<MutexGuard<'_, ()>> {
        let guard = self.guard.lock().ok()?;
        (!self.cancelled()).then_some(guard)
    }
}

struct Read<T> {
    result: Receiver<Result<Vec<T>, String>>,
    request: Arc<ReadRequest>,
    obsolete_source: bool,
}

pub(super) struct LocalList<T> {
    pub(super) rows: Vec<T>,
    pub(super) error: Option<String>,
    loaded_at: Option<Instant>,
    running: Option<Read<T>>,
    retired: Weak<ReadRequest>,
}

impl<T> LocalList<T> {
    pub(super) fn new() -> Self {
        Self {
            rows: Vec::new(),
            error: None,
            loaded_at: None,
            running: None,
            retired: Weak::new(),
        }
    }

    pub(super) fn loaded(rows: Vec<T>) -> Self {
        let mut list = Self::new();
        list.rows = rows;
        list.loaded_at = Some(Instant::now());
        list
    }

    pub(super) fn pending(&self) -> bool {
        self.loaded_at.is_none() && self.error.is_none()
    }

    pub(super) fn ready(&self) -> bool {
        self.loaded_at.is_some()
    }

    #[cfg(test)]
    pub(super) fn reading(&self) -> bool {
        self.running.is_some()
    }

    pub(super) fn refresh_if_stale(&mut self) {
        if self.loaded_at.is_some_and(|t| t.elapsed() >= MAX_AGE) {
            self.invalidate();
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.loaded_at = None;
        self.error = None;
        // Each read has its own cancellation flag. Keep the receiver until
        // it finishes, so repeated requests can only queue one replacement.
        if let Some(read) = &self.running {
            read.request.cancel();
        }
    }

    pub(super) fn clear(&mut self) {
        self.invalidate();
        self.rows.clear();
    }

    pub(super) fn change_source(&mut self) {
        self.clear();
        if let Some(read) = &mut self.running {
            read.obsolete_source = true;
        }
        self.try_retire();
    }

    // A download only needs to wait for the checkpoint guard, not for
    // unrelated directory I/O. The cancelled reader stays counted until done.
    pub(super) fn cancel_for_write(&self) -> bool {
        self.running.as_ref().is_none_or(|read| {
            read.request.cancel();
            read.request.guard.try_lock().is_ok()
        })
    }

    fn try_retire(&mut self) {
        // A slow drive can block inside a system call. Allow one cancelled
        // read to finish independently if it cannot compete for a file lock.
        if let Some(read) = &self.running {
            if read.obsolete_source
                && self.retired.strong_count() == 0
                && read.request.guard.try_lock().is_ok()
            {
                self.retired = Arc::downgrade(&read.request);
                self.running = None;
            }
        }
    }

    pub(super) fn poll(&mut self) {
        self.try_retire();
        let Some(read) = &self.running else { return };
        let result = match read.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(INTERRUPTED.into()),
        };
        let cancelled = read.request.cancelled();
        self.running = None;
        if cancelled {
            return;
        }
        match result {
            Ok(rows) => {
                self.rows = rows;
                self.loaded_at = Some(Instant::now());
            }
            Err(message) => self.error = Some(message),
        }
    }
}

impl<T: Send + 'static> LocalList<T> {
    pub(super) fn start(
        &mut self,
        ctx: &egui::Context,
        load: impl FnOnce(&ReadRequest) -> Result<Vec<T>, String> + Send + 'static,
    ) {
        if !self.pending() || self.running.is_some() {
            return;
        }
        let (tx, result) = mpsc::channel();
        let wake = ctx.clone();
        let request = Arc::new(ReadRequest::default());
        let stop = request.clone();
        let job = std::thread::Builder::new().spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load(&stop)))
                .unwrap_or_else(|_| Err(INTERRUPTED.into()));
            // A retired reader has no receiver. Release its slot before
            // waking the UI so a later directory can make progress.
            drop(stop);
            let _ = tx.send(result);
            wake.request_repaint();
        });
        match job {
            Ok(_) => {
                self.running = Some(Read {
                    result,
                    request,
                    obsolete_source: false,
                })
            }
            Err(e) => {
                self.error = Some(format!("无法启动后台读取：{e}"));
                ctx.request_repaint();
            }
        }
    }
}

impl<T> Drop for LocalList<T> {
    fn drop(&mut self) {
        if let Some(read) = &self.running {
            read.request.cancel();
        }
    }
}

#[cfg(test)]
impl<T> LocalList<T> {
    pub(super) fn wait_for_read(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.reading() {
            self.poll();
            assert!(Instant::now() < deadline, "background read did not finish");
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refresh_keeps_the_last_result_and_recovers_after_failure() {
        let ctx = egui::Context::default();
        let mut list = LocalList::loaded(vec![1]);
        list.refresh_if_stale();
        assert!(list.ready());
        list.loaded_at = Some(Instant::now() - MAX_AGE);
        list.refresh_if_stale();
        assert!(list.pending());
        list.start(&ctx, |_| Err("读取失败".into()));
        list.wait_for_read();
        assert_eq!(list.rows, [1]);
        assert_eq!(list.error.as_deref(), Some("读取失败"));
        list.start(&ctx, |_| Ok(vec![2]));
        assert!(!list.reading(), "a failure must not trigger a retry loop");
        list.invalidate();
        list.start(&ctx, |_| Ok(vec![3]));
        list.wait_for_read();
        assert!(list.ready() && list.error.is_none());
        assert_eq!(list.rows, [3]);
    }

    #[test]
    fn switching_source_can_pass_one_blocked_read_but_never_a_held_guard() {
        let ctx = egui::Context::default();
        let mut list = LocalList::new();
        let (release_old, wait_old) = mpsc::channel();
        let (report, guard_denied) = mpsc::channel();
        list.start(&ctx, move |request| {
            wait_old.recv_timeout(Duration::from_secs(5)).unwrap();
            report.send(request.enter_guard().is_none()).unwrap();
            Ok(vec![1])
        });
        list.change_source();
        list.start(&ctx, |_| Ok(vec![2]));
        list.wait_for_read();
        assert_eq!(list.rows, [2]);

        list.invalidate();
        let (release_next, wait_next) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        list.start(&ctx, move |request| {
            wait_next.recv_timeout(Duration::from_secs(5)).unwrap();
            finished.send(request.enter_guard().is_none()).unwrap();
            Ok(vec![3])
        });
        list.change_source();
        assert!(list.reading(), "cannot leave two blocked readers behind");
        release_old.send(()).unwrap();
        assert!(guard_denied.recv_timeout(Duration::from_secs(5)).unwrap());
        // A free slot must unblock the latest directory even when the
        // second reader is still stuck in an unrelated system call.
        list.wait_for_read();
        assert!(list.rows.is_empty());
        list.start(&ctx, |_| Ok(vec![4]));
        list.wait_for_read();
        assert_eq!(list.rows, [4]);
        release_next.send(()).unwrap();
        assert!(done.recv_timeout(Duration::from_secs(5)).unwrap());
        list.poll();
        assert_eq!(list.rows, [4]);

        let mut guarded = LocalList::new();
        let (locked, acquired) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        guarded.start(&ctx, move |request| {
            let _guard = request.enter_guard().unwrap();
            locked.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(vec![1])
        });
        acquired.recv_timeout(Duration::from_secs(5)).unwrap();
        guarded.change_source();
        assert!(
            guarded.reading(),
            "must wait for the guard even if the path changed"
        );
        release.send(()).unwrap();
        guarded.wait_for_read();
        assert!(guarded.pending() && guarded.rows.is_empty());
    }

    #[test]
    fn clearing_during_a_read_discards_the_old_result_and_coalesces_refreshes() {
        let ctx = egui::Context::default();
        let (release, ready) = mpsc::channel();
        let (report, cancelled) = mpsc::channel();
        let mut list = LocalList::loaded(vec![1]);
        list.invalidate();
        list.start(&ctx, move |stop| {
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            report.send(stop.cancelled()).unwrap();
            Ok(vec![2])
        });
        list.poll();
        assert!(list.reading() && list.pending());
        assert_eq!(list.rows, [1]);
        list.clear();
        for _ in 0..3 {
            list.invalidate();
            list.start(&ctx, |_| Ok(vec![3]));
        }
        release.send(()).unwrap();
        list.wait_for_read();
        assert!(cancelled.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(list.rows.is_empty() && list.pending());
        list.start(&ctx, |_| Ok(vec![4]));
        list.wait_for_read();
        assert_eq!(list.rows, [4]);
        list.start(&ctx, |_| Ok(vec![5]));
        assert!(!list.reading());
    }
}
