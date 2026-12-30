//! Per-request state. A successful process exit alone does not prove that the
//! Worker completed a probe, produced a book, or finished verification.
use crate::{core::BookRow, exports::completed_epub};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JobAction {
    Auth,
    Search,
    BookInfo,
    Shelf,
    Probe,
    Export,
    Verify,
}

pub(crate) struct JobMeta {
    pub action: JobAction,
    pub book_id: String,
    pub title: String,
    pub failure: Option<String>,
    pub probe_passed: bool,
    pub after_probe: Option<BookRow>,
    pub shelf: Option<Vec<BookRow>>,
    pub export: ExportResult,
    pub verification: Verification,
}

impl JobMeta {
    pub fn new(action: JobAction, book_id: &str, title: &str) -> Self {
        Self {
            action,
            book_id: book_id.into(),
            title: title.into(),
            failure: None,
            probe_passed: false,
            after_probe: None,
            shelf: None,
            export: ExportResult::default(),
            verification: Verification::default(),
        }
    }

    pub fn artifact(&self, code: i32, root: &Path) -> Result<PathBuf, String> {
        if let Some(reason) = &self.failure {
            return Err(reason.clone());
        }
        if self.export.unresolved {
            return Err("仍有章节不完整，请查看技术日志后继续下载。".into());
        }
        if code != 0 {
            return Err(format!("下载组件退出，退出码 {code}。可稍后重试。"));
        }
        let path = self
            .export
            .artifact
            .as_deref()
            .ok_or("下载组件未返回完成标记，无法确认成品。")?;
        completed_epub(path, root, &self.book_id)
            .ok_or_else(|| "未找到与本书匹配的完整 EPUB 和导出清单，请检查下载目录。".into())
    }
}

#[derive(Default)]
pub(crate) struct ExportResult {
    pub artifact: Option<PathBuf>,
    pub unresolved: bool,
    pub stopped: bool,
    pub omissions: Option<Value>,
}

#[derive(Default)]
pub(crate) struct Verification {
    summary: Option<(usize, usize)>,
    invalid: bool,
    failed: usize,
    details: Vec<String>,
}

impl Verification {
    pub fn push(&mut self, line: &str) {
        if let Some(reason) = line.strip_prefix("VERIFY_FAIL ") {
            self.failed += 1;
            if self.details.len() < 20 {
                self.details.push(reason.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("VERIFY_SUMMARY ") {
            let totals = rest
                .strip_prefix("ok=")
                .and_then(|v| v.split_once(" fail="))
                .and_then(|(ok, failed)| Some((ok.parse().ok()?, failed.parse().ok()?)));
            self.invalid |= totals.is_none() || self.summary.is_some();
            self.summary = totals;
        }
    }

    pub fn report(self, code: i32, failure: Option<&str>) -> (String, String, String) {
        let mut details = self.details.join("\n");
        if self.failed > self.details.len() {
            details.push_str(&format!(
                "\n另有 {} 项，请查看技术日志。",
                self.failed - self.details.len()
            ));
        }
        if let Some((ok, failed)) = self.summary {
            if !self.invalid && failed == self.failed {
                let count = format!("通过 {ok} 本，失败 {failed} 项。");
                if failed > 0 {
                    return ("EPUB 校验发现问题".into(), count, details);
                }
                if code == 0 && failure.is_none() {
                    if ok == 0 {
                        return (
                            "未找到 EPUB".into(),
                            "没有发现可校验的成品 EPUB。".into(),
                            String::new(),
                        );
                    }
                    return ("EPUB 校验通过".into(), count, String::new());
                }
            }
        }
        (
            "EPUB 校验未完成".into(),
            failure
                .unwrap_or("校验结果不完整，请查看技术日志。")
                .to_owned(),
            details,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn summary_drives_both_the_status_and_dialog() {
        let mut report = Verification::default();
        report.push("VERIFY_SUMMARY ok=3 fail=0");
        let (title, count, _) = report.report(0, None);
        assert_eq!(title, "EPUB 校验通过");
        assert_eq!(count, "通过 3 本，失败 0 项。");
        let mut report = Verification::default();
        report.push("VERIFY_FAIL 示例: 图片不存在");
        report.push("VERIFY_SUMMARY ok=2 fail=1");
        let (_, count, details) = report.report(1, Some("校验失败"));
        assert_eq!(count, "通过 2 本，失败 1 项。");
        assert!(details.contains("图片不存在"));
    }
    #[test]
    fn missing_conflicting_and_empty_summaries_never_report_success() {
        for (text, code) in [
            ("", 0),
            ("ok=0 fail=0", 0),
            ("ok=3 fail=0", 1),
            ("ok=3 fail=2", 0),
            ("ok=x fail=0", 0),
        ] {
            let mut report = Verification::default();
            report.push(&format!("VERIFY_SUMMARY {text}"));
            assert_ne!(report.report(code, None).0, "EPUB 校验通过");
        }
        let mut report = Verification::default();
        report.push("VERIFY_SUMMARY ok=3 fail=0");
        report.push("VERIFY_SUMMARY ok=3 fail=0");
        assert_ne!(report.report(0, None).0, "EPUB 校验通过");
    }
    #[test]
    fn unconfirmed_and_interrupted_exports_do_not_succeed() {
        let mut job = JobMeta::new(JobAction::Export, "42", "书");
        let root = std::env::temp_dir();
        assert!(job.artifact(0, &root).unwrap_err().contains("完成标记"));
        assert!(job.artifact(23, &root).unwrap_err().contains("23"));
        job.export.artifact = Some(root.join("missing"));
        assert!(job.artifact(0, &root).unwrap_err().contains("EPUB"));
        job.export.unresolved = true;
        assert!(job.artifact(0, &root).unwrap_err().contains("章节"));
    }
}
