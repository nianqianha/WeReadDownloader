//! Worker lifetime belongs to the GUI, even when a pipe reader is still blocked.
use std::io;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Workers {
    registry: Mutex<Registry>,
}

#[derive(Default)]
struct Registry {
    closing: bool,
    starting: usize,
    // Retain the handle until we have actually observed termination, even if
    // the reader thread drops its WorkerChild after a failed handshake.
    active: Vec<Arc<Mutex<Child>>>,
}

// A close must be deferred until an in-flight launch is registered or reaped.
struct Starting<'a>(&'a Workers);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.lock().starting -= 1;
    }
}

impl Workers {
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn closing(&self) -> bool {
        self.lock().closing
    }

    pub(super) fn spawn(
        &self,
        cancelled: Option<&AtomicBool>,
        start: impl FnOnce() -> io::Result<Child>,
    ) -> io::Result<WorkerChild> {
        let closing = || io::Error::new(io::ErrorKind::Interrupted, "程序正在退出");
        {
            let mut registry = self.lock();
            if registry.closing {
                return Err(closing());
            }
            if cancelled.is_some_and(|f| f.load(Ordering::SeqCst)) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "已暂停"));
            }
            registry.starting += 1;
        }
        // OS process creation may block. Never hold the registry lock across it.
        let _starting = Starting(self);
        let child = WorkerChild(Arc::new(Mutex::new(start()?)));
        let mut registry = self.lock();
        registry.active.retain(|entry| !finished(entry, false));
        registry.active.push(child.0.clone());
        if registry.closing {
            drop(registry);
            if cancelled.is_none() {
                return Err(closing());
            }
            // An export may already have finished. Let its readers drain DONE.
            reap(&child.0, Instant::now() + REAP_TIMEOUT);
        }
        // A pause during spawn belongs to wait_for_job, which knows the exit code.
        Ok(child)
    }

    pub(super) fn shutdown(&self) -> bool {
        let mut registry = self.lock();
        registry.closing = true;
        registry.active.retain(|entry| !finished(entry, true));
        registry.starting == 0 && registry.active.is_empty()
    }
}

// A request to kill is not confirmation of exit. A busy handle or a failed
// attempt remains registered for the next frame, without waiting on the UI.
fn finished(child: &Mutex<Child>, stop: bool) -> bool {
    let mut child = match child.try_lock() {
        Ok(child) => child,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
        Err(TryLockError::WouldBlock) => return false,
    };
    if matches!(child.try_wait(), Ok(Some(_))) {
        return true;
    }
    if !stop {
        return false;
    }
    let _ = child.kill();
    matches!(child.try_wait(), Ok(Some(_)))
}

pub(super) struct WorkerChild(Arc<Mutex<Child>>);

const REAP_TIMEOUT: Duration = Duration::from_millis(500);

// Preserve a natural exit that beat a pause, even between two polling cycles.
fn reap(child: &Mutex<Child>, deadline: Instant) -> i32 {
    // Never wait indefinitely on the GUI thread, even if termination fails.
    {
        let mut process = child.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(Some(status)) = process.try_wait() {
            return status.code().unwrap_or(-1);
        }
        if let Err(error) = process.kill() {
            if let Ok(Some(status)) = process.try_wait() {
                return status.code().unwrap_or(-1);
            }
            eprintln!("无法终止下载组件：{error}");
            return -1;
        }
    }
    match wait_until(child, deadline) {
        Ok(status) if status.success() => return 0,
        Err(error) => eprintln!("未能确认下载组件退出：{error}"),
        _ => {}
    }
    -1
}

fn wait_until(child: &Mutex<Child>, deadline: Instant) -> io::Result<ExitStatus> {
    loop {
        let status = child.lock().unwrap_or_else(|e| e.into_inner()).try_wait();
        if let Some(status) = status? {
            return Ok(status);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

impl Drop for WorkerChild {
    fn drop(&mut self) {
        // Also reap on early returns such as a broken pipe or a failed handshake.
        reap(&self.0, Instant::now() + REAP_TIMEOUT);
    }
}

impl WorkerChild {
    // Take the pipes out before doing any blocking I/O. Shutdown needs this lock.
    pub(super) fn process(&self) -> MutexGuard<'_, Child> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn wait_for_job(&self, kill: &AtomicBool, broken: &AtomicBool) -> i32 {
        while !broken.load(Ordering::Acquire) && !kill.load(Ordering::SeqCst) {
            let status = self.process().try_wait();
            match status {
                Ok(Some(status)) => return status.code().unwrap_or(-1),
                Ok(None) => thread::sleep(Duration::from_millis(30)),
                Err(_) => break,
            }
        }
        let code = reap(&self.0, Instant::now() + REAP_TIMEOUT);
        if broken.load(Ordering::Acquire) {
            -1
        } else {
            code
        }
    }

    pub(super) fn wait_for_exit(&self, timeout: Duration) -> bool {
        wait_until(&self.0, Instant::now() + timeout).is_ok_and(|status| status.success())
    }
}
