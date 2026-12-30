use crate::core::BookRow;
use serde_json::{Map, Value};

#[derive(Default)]
pub(crate) struct Selection {
    pub book: Option<BookRow>,
    pub details: Option<Map<String, Value>>,
    pub request: Option<u64>,
}

impl Selection {
    pub fn select(&mut self, book: &BookRow) {
        if !self.matches(&book.book_id) {
            self.details = None;
            self.request = None;
            self.book = Some(book.clone());
        }
    }

    pub fn matches(&self, id: &str) -> bool {
        self.book.as_ref().is_some_and(|b| b.book_id == id)
    }

    pub fn receive(&mut self, job: u64, id: &str, info: Map<String, Value>) -> bool {
        if self.request != Some(job)
            || !self.matches(id)
            || info.get("bookId").and_then(Value::as_str) != Some(id)
        {
            return false;
        }
        if let Some(book) = self.book.as_mut() {
            for (name, field) in [("title", &mut book.title), ("author", &mut book.author)] {
                if let Some(text) = info
                    .get(name)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    *field = text.chars().filter(|c| !c.is_control()).take(300).collect();
                }
            }
        }
        self.details = Some(info);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_rejects_other_books_and_late_responses_even_after_reselecting() {
        let mut s = Selection::default();
        let book = |id: &str| BookRow {
            book_id: id.into(),
            title: id.into(),
            ..Default::default()
        };
        let info = |id: &str| {
            serde_json::json!({"bookId":id,"title":"新标题"})
                .as_object()
                .unwrap()
                .clone()
        };
        s.select(&book("a"));
        s.request = Some(1);
        assert!(!s.receive(1, "a", info("b")));
        assert!(s.receive(1, "a", info("a")));
        s.select(&book("b"));
        s.request = Some(2);
        assert!(s.details.is_none());
        assert!(!s.receive(1, "a", info("a")));
        s.select(&book("a"));
        s.request = Some(3);
        assert!(!s.receive(1, "a", info("a")));
        assert!(s.receive(3, "a", info("a")));
        assert_eq!(s.book.unwrap().title, "新标题");
    }
}
