//! The queue owns its current book and results even when a single download is
//! started while it is paused. Browsing another book never changes the queue.
use crate::core::BookRow;

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Running,
    Pausing,
    Paused,
}

#[derive(Default)]
pub(crate) struct DownloadQueue {
    pub pending: Vec<BookRow>,
    current: Option<BookRow>,
    phase: Phase,
    finished: Vec<(BookRow, Result<String, String>)>,
}

pub(crate) enum Next {
    Continue,
    Paused,
    Complete {
        succeeded: usize,
        failed: usize,
        details: String,
    },
}

impl DownloadQueue {
    pub fn current(&self) -> Option<&BookRow> {
        self.current.as_ref()
    }

    pub fn running(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Pausing)
    }

    pub fn paused(&self) -> bool {
        self.phase == Phase::Paused
    }

    pub fn failed(&self) -> usize {
        self.failed_books().count()
    }

    pub fn failed_books(&self) -> impl Iterator<Item = &BookRow> {
        self.finished
            .iter()
            .filter_map(|(book, result)| result.is_err().then_some(book))
    }

    pub fn remaining(&self) -> usize {
        self.pending.len() + usize::from(self.current.is_some()) + self.failed()
    }

    pub fn enqueue(&mut self, book: &BookRow) -> bool {
        if self
            .pending
            .iter()
            .chain(&self.current)
            .any(|b| b.book_id == book.book_id)
            || (self.phase != Phase::Idle
                && self.finished.iter().any(|(b, _)| b.book_id == book.book_id))
        {
            return false;
        }
        self.pending.push(book.clone());
        true
    }

    pub fn start(&mut self) -> bool {
        if self.running() || self.pending.is_empty() {
            return false;
        }
        if self.phase == Phase::Idle {
            self.finished.clear();
        }
        self.phase = Phase::Running;
        true
    }

    pub fn next_book(&mut self) -> Option<BookRow> {
        if self.phase != Phase::Running || self.current.is_some() || self.pending.is_empty() {
            return None;
        }
        self.current = Some(self.pending.remove(0));
        self.current.clone()
    }

    pub fn request_pause(&mut self) {
        if self.running() {
            self.phase = Phase::Pausing;
        }
    }

    pub fn suspend(&mut self) {
        if let Some(book) = self.current.take() {
            self.pending.insert(0, book);
        }
        self.phase = Phase::Paused;
    }

    pub fn remove(&mut self, index: usize) -> BookRow {
        let removed = self.pending.remove(index);
        if self.pending.is_empty() {
            self.return_failures();
        }
        removed
    }

    fn return_failures(&mut self) {
        self.phase = Phase::Idle;
        self.pending = self.failed_books().cloned().collect();
        self.finished.clear();
    }

    // An interrupted book goes back to the front. A completed artifact that
    // raced a pause stays completed; pause before the following book instead.
    pub fn finish(&mut self, result: Result<String, String>) -> Next {
        if self.phase == Phase::Pausing && result.is_err() {
            self.suspend();
            return Next::Paused;
        }
        let book = self
            .current
            .take()
            .expect("a running queue owns its current book");
        self.finished.push((book, result));
        if !self.pending.is_empty() {
            if self.phase == Phase::Pausing {
                self.suspend();
                return Next::Paused;
            }
            return Next::Continue;
        }
        let failed = self.failed();
        let succeeded = self.finished.len() - failed;
        let details = self
            .finished
            .iter()
            .filter_map(|(b, r)| {
                let text = match r {
                    Ok(note) if note.is_empty() => return None,
                    Ok(note) => format!("已完成，{note}"),
                    Err(reason) => reason.to_string(),
                };
                Some(format!("{}：{text}", b.title))
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.return_failures();
        Next::Complete {
            succeeded,
            failed,
            details,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(id: &str) -> BookRow {
        BookRow {
            title: id.into(),
            book_id: id.into(),
            ..Default::default()
        }
    }

    fn pair() -> DownloadQueue {
        let mut q = DownloadQueue::default();
        assert!(q.enqueue(&book("A")));
        assert!(q.enqueue(&book("B")));
        assert!(q.start());
        assert_eq!(q.next_book().unwrap().book_id, "A");
        assert!(!q.enqueue(&book("A")));
        q
    }

    #[test]
    fn failed_then_paused_then_resumed_keeps_failure_and_note() {
        let mut q = pair();
        assert!(matches!(q.finish(Err("网络失败".into())), Next::Continue));
        assert_eq!(q.next_book().unwrap().book_id, "B");
        q.request_pause();
        assert!(matches!(q.finish(Err("暂停".into())), Next::Paused));
        assert!(!q.enqueue(&book("A")));
        assert!(q.paused() && q.start());
        assert_eq!(q.next_book().unwrap().book_id, "B");
        let outcome = q.finish(Ok("一张插图缺失".into()));
        assert!(
            matches!(outcome, Next::Complete { succeeded:1, failed:1, details } if details.contains("A：网络失败") && details.contains("插图缺失"))
        );
        assert_eq!(q.pending.len(), 1);
        assert!(q.start());
        assert_eq!(q.next_book().unwrap().book_id, "A");
        assert!(matches!(
            q.finish(Ok(String::new())),
            Next::Complete {
                succeeded: 1,
                failed: 0,
                ..
            }
        ));
        assert!(q.pending.is_empty() && !q.running() && !q.paused());
    }

    #[test]
    fn pause_after_completion_does_not_repeat_and_start_errors_are_recoverable() {
        let mut q = pair();
        q.request_pause();
        assert!(matches!(q.finish(Ok(String::new())), Next::Paused));
        for _ in 0..2 {
            assert!(q.start());
            assert_eq!(q.next_book().unwrap().book_id, "B");
            q.suspend();
        }
        assert!(q.start());
        assert!(q.next_book().is_some());
        assert!(matches!(
            q.finish(Ok(String::new())),
            Next::Complete { succeeded: 2, .. }
        ));
    }

    #[test]
    fn removing_last_paused_item_returns_failures_to_pending() {
        let mut q = pair();
        q.finish(Err("测试".into()));
        q.next_book();
        q.suspend();
        assert_eq!(q.remove(0).book_id, "B");
        assert!(!q.paused());
        assert_eq!(q.pending[0].book_id, "A");
    }
}
