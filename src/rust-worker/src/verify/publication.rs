use percent_encoding::percent_decode_str;
use std::collections::{HashMap, HashSet};
use xml::reader::{ParserConfig2, XmlEvent};

const CONTAINER: &str = "META-INF/container.xml";
const XHTML: &str = "application/xhtml+xml";
const NCX: &str = "application/x-dtbncx+xml";

#[derive(Default)]
pub(super) struct Publication {
    pub files: HashSet<String>,
    pub images: HashMap<String, &'static str>,
    package: String,
    opf: String,
    worker_book: bool,
    manifest: HashMap<String, (String, String)>,
    spine: Vec<String>,
    toc: String,
    nav: String,
    documents: HashMap<String, Document>,
    index_bytes: usize,
}

#[derive(Default)]
struct Document {
    ids: HashSet<String>,
    links: Vec<(Kind, String)>,
    body: bool,
}

enum Kind {
    Link,
    Image,
    Navigation,
    Note(String),
    Back(String),
}

fn decode(s: &str) -> Result<String, String> {
    percent_decode_str(s)
        .decode_utf8()
        .map(|v| v.into_owned())
        .map_err(|_| format!("路径编码错误：{s}"))
}

// Resolve against the referring ZIP member. Never use host filesystem semantics.
fn resolve(base: &str, href: &str) -> Result<(String, String), String> {
    let (path, id) = href.split_once('#').unwrap_or((href, ""));
    let path = path.split('?').next().unwrap_or_default();
    let id = decode(id)?;
    if path.is_empty() {
        return Ok((base.to_owned(), id));
    }
    let mut parts: Vec<_> = base.split('/').map(str::to_owned).collect();
    parts.pop();
    for part in path.split('/') {
        let part = decode(part)?;
        match part.as_str() {
            "." => continue,
            ".." if parts.pop().is_some() => continue,
            "" | ".." => return Err(format!("路径异常：{href}")),
            _ if part.contains(['/', '\\', ':', '\0']) => return Err(format!("路径异常：{href}")),
            _ => parts.push(part),
        }
    }
    Ok((parts.join("/"), id))
}

impl Publication {
    pub fn parse(&mut self, file: &str, ext: &str, text: &str) -> Result<(), String> {
        let root = match ext {
            "html" | "xhtml" => "html",
            "opf" => "package",
            "ncx" => "ncx",
            "svg" => "svg",
            _ if file == CONTAINER => "container",
            _ => "",
        };
        let mut doc = Document::default();
        let mut stack: Vec<String> = Vec::new();
        let mut aside = None;
        let mut toc_depth = None;
        let reader = ParserConfig2::new()
            .allow_multiple_root_elements(false)
            .max_attributes(256)
            .max_name_length(1024)
            .max_attribute_length(1024 * 1024)
            .max_entity_expansion_length(4096)
            .create_reader(text.as_bytes());
        for event in reader {
            let (tag, attrs) = match event.map_err(|e| format!("XML 错误：{e}"))? {
                XmlEvent::Characters(value)
                    if root == "package"
                        && stack == ["package", "metadata", "identifier"]
                        && value.trim().starts_with("weread-") =>
                {
                    self.worker_book = true;
                    continue;
                }
                XmlEvent::StartElement {
                    name, attributes, ..
                } => (name.local_name, attributes),
                XmlEvent::EndElement { .. } => {
                    if toc_depth == Some(stack.len()) {
                        toc_depth = None;
                    }
                    if stack.pop().as_deref() == Some("aside") {
                        aside = None
                    }
                    continue;
                }
                _ => continue,
            };
            if stack.len() >= 256 {
                return Err("XML 嵌套过深".into());
            }
            if stack.is_empty() && !root.is_empty() && tag != root {
                return Err(format!("根元素应为 {root}"));
            }
            let attr = |key: &str| {
                attrs
                    .iter()
                    .find(|a| a.name.local_name == key)
                    .map(|a| a.value.as_str())
                    .unwrap_or("")
            };
            let required = |key: &str| {
                if attr(key).trim().is_empty() {
                    Err(format!("{tag} 缺少 {key}"))
                } else {
                    Ok(attr(key).to_owned())
                }
            };
            let parent = stack.last().map(String::as_str).unwrap_or("");
            let id = attr("id");
            // Include the referring path and per-record overhead: repeated
            // short hrefs can otherwise expand into a much larger link index.
            if !id.is_empty()
                || matches!(
                    tag.as_str(),
                    "a" | "img" | "link" | "content" | "item" | "itemref"
                )
            {
                self.index_bytes +=
                    192 + file.len() + attrs.iter().map(|a| a.value.len()).sum::<usize>();
                if self.index_bytes > 128 * 1024 * 1024 {
                    return Err("文档索引超过大小限制".into());
                }
            }
            if !id.is_empty() && !doc.ids.insert(id.to_owned()) {
                return Err(format!("重复 id：{id}"));
            }
            match (root, parent, tag.as_str()) {
                ("container", "rootfiles", "rootfile")
                    if stack.len() == 2 && self.package.is_empty() =>
                {
                    self.package = required("full-path")?;
                }
                ("package", "", "package") => {
                    if !self.opf.is_empty() {
                        return Err("存在多个 OPF".into());
                    }
                    self.opf = file.to_owned();
                }
                ("package", "manifest", "item") if stack.len() == 2 => {
                    let key = required("id")?;
                    let path = resolve(file, &required("href")?)?.0;
                    let mime = required("media-type")?;
                    if attr("properties").split_whitespace().any(|s| s == "nav") {
                        if mime != XHTML || !self.nav.is_empty() {
                            return Err("NAV 声明异常".into());
                        }
                        self.nav = path.clone();
                    }
                    self.manifest.insert(key, (path, mime));
                }
                ("package", "package", "spine") => self.toc = attr("toc").to_owned(),
                ("package", "spine", "itemref") if stack.len() == 2 => {
                    self.spine.push(required("idref")?)
                }
                ("html", "html", "body") => doc.body = true,
                ("html", _, "nav") if attr("type").split_whitespace().any(|v| v == "toc") => {
                    toc_depth = Some(stack.len() + 1);
                }
                ("html", _, "aside") => aside = Some(id.to_owned()),
                ("html", _, "a") => {
                    let class = |s: &str| attr("class").split_whitespace().any(|v| v == s);
                    let kind = if class("wr-ap-back") {
                        let source = aside.as_ref().ok_or("返回链接缺少注释")?;
                        self.index_bytes += source.len();
                        Kind::Back(source.clone())
                    } else if class("wr-fn-mark")
                        || id.starts_with("wrbadge-")
                        || attr("href").starts_with("appendix-") && attr("type") == "noteref"
                    {
                        Kind::Note(required("id")?)
                    } else if toc_depth.is_some() {
                        Kind::Navigation
                    } else if attr("href").is_empty()
                        // The source underline stores a review range, not a generated footnote.
                        || (class("wr-thought-link") && attr("href").starts_with("#wrthought-"))
                    {
                        stack.push(tag);
                        continue;
                    } else {
                        Kind::Link
                    };
                    doc.links.push((kind, required("href")?));
                }
                ("html", _, "link") => doc.links.push((Kind::Link, required("href")?)),
                ("html", _, "img")
                    if !attr("class")
                        .split_whitespace()
                        .any(|c| c == "qqreader-footnote")
                        || !attr("src").is_empty() =>
                {
                    doc.links.push((Kind::Image, required("src")?));
                }
                ("ncx", "navPoint", "content") if stack.get(1).is_some_and(|s| s == "navMap") => {
                    doc.links.push((Kind::Navigation, required("src")?))
                }
                _ => {}
            }
            stack.push(tag);
        }
        if root == "html" && !doc.body {
            return Err("缺少 body".into());
        }
        if matches!(root, "html" | "ncx" | "svg") {
            self.documents.insert(file.to_owned(), doc);
        }
        Ok(())
    }

    fn check_worker_order(&self, nav: &[(String, String)]) -> Result<(), String> {
        // Worker chapter/appendix IDs are numbered independently. The cover
        // participates in the spine only, and subheadings share a chapter.
        let mut expected = Vec::new();
        if self.manifest.contains_key("cover-page") {
            expected.push("cover-page".to_owned());
        }
        for prefix in ["ch", "appendix"] {
            for number in 1.. {
                let key = format!("{prefix}{number}");
                if !self.manifest.contains_key(&key) {
                    break;
                }
                expected.push(key);
            }
        }
        let documents = self
            .manifest
            .values()
            .filter(|(path, mime)| mime == XHTML && path != &self.nav)
            .count();
        if !self.manifest.contains_key("ch1")
            || expected.len() != documents
            || expected != self.spine
        {
            return Err("spine 未按顺序覆盖封面、正文和附录".into());
        }
        let chapters = expected
            .iter()
            .filter(|id| id.as_str() != "cover-page")
            .map(|id| &self.manifest[id].0);
        let targets = nav
            .iter()
            .filter(|(_, id)| id.is_empty())
            .map(|(path, _)| path);
        if !chapters.eq(targets) {
            return Err("NAV 未按 spine 顺序覆盖正文和附录".into());
        }
        Ok(())
    }

    pub fn validate(self) -> Result<(), String> {
        for file in ["mimetype", CONTAINER] {
            if !self.files.contains(file) {
                return Err(format!("缺少 {file}"));
            }
        }
        if self.package.is_empty() || self.package != self.opf {
            return Err(format!("container.xml 指向的 OPF 异常：{}", self.package));
        }
        if self.nav.is_empty() {
            return Err("manifest 缺少 NAV".into());
        }
        let mut declared = HashSet::new();
        for (path, mime) in self.manifest.values() {
            if !self.files.contains(path) {
                return Err(format!("manifest 引用的文件缺失：{path}"));
            }
            if mime.starts_with("image/")
                && mime != "image/svg+xml"
                && self.images.get(path).copied() != Some(mime.as_str())
            {
                return Err(format!("图片类型异常：{path}"));
            }
            if matches!(mime.as_str(), XHTML | NCX) && !self.documents.contains_key(path) {
                return Err(format!("文档类型异常：{path}"));
            }
            declared.insert(path);
        }
        let mut reading = HashSet::new();
        for id in &self.spine {
            match self.manifest.get(id) {
                Some((path, mime)) if mime == XHTML && reading.insert(path) => (),
                _ => return Err(format!("spine 引用异常：{id}")),
            }
        }
        if reading.is_empty() {
            return Err("spine 为空".into());
        }
        let ncx = match self.manifest.get(&self.toc) {
            Some((path, mime)) if mime == NCX => Some(path),
            None if self.toc.is_empty() => None,
            _ => return Err("spine 的 NCX 引用异常".into()),
        };
        let mut notes = HashSet::new();
        let mut backs = HashSet::new();
        let mut nav_targets = Vec::new();
        let mut ncx_targets = Vec::new();
        for (file, doc) in &self.documents {
            for (kind, href) in &doc.links {
                if matches!(kind, Kind::Image)
                    && (href.starts_with("//") || url::Url::parse(href).is_ok())
                {
                    return Err(format!("{file} 图片必须引用包内资源：{href}"));
                }
                if matches!(kind, Kind::Link)
                    && (href.starts_with("//")
                        || url::Url::parse(href).is_ok_and(|u| {
                            matches!(u.scheme(), "http" | "https" | "mailto" | "tel" | "data")
                        }))
                {
                    continue;
                }
                let (path, id) = resolve(file, href).map_err(|e| format!("{file}：{e}"))?;
                let error = |what: &str| format!("{file} {what}：{href}");
                if !declared.contains(&path) {
                    return Err(error("链接目标缺失或未声明"));
                }
                if !id.is_empty()
                    && !self
                        .documents
                        .get(&path)
                        .is_some_and(|d| d.ids.contains(&id))
                {
                    return Err(error("锚点缺失"));
                }
                match kind {
                    Kind::Image if !self.images.contains_key(&path) && !path.ends_with(".svg") => {
                        return Err(error("图片引用异常"))
                    }
                    Kind::Navigation => {
                        if !reading.contains(&path) {
                            return Err(error("目录目标不在 spine"));
                        }
                        if file == &self.nav {
                            nav_targets.push((path, id))
                        } else if Some(file) == ncx {
                            ncx_targets.push((path, id))
                        }
                    }
                    Kind::Note(source) => {
                        notes.insert(((file.clone(), source.clone()), (path, id)));
                    }
                    Kind::Back(source) => {
                        backs.insert(((path, id), (file.clone(), source.clone())));
                    }
                    _ => (),
                }
            }
        }
        if nav_targets.is_empty() {
            return Err("NAV 目录为空".into());
        }
        if ncx.is_some() && nav_targets != ncx_targets {
            return Err("NAV 与 NCX 目录链接不一致".into());
        }
        if self.worker_book {
            self.check_worker_order(&nav_targets)?;
        }
        if let Some((from, to)) = notes.symmetric_difference(&backs).next() {
            return Err(format!(
                "附录双向链接不匹配：{}#{} ↔ {}#{}",
                from.0, from.1, to.0, to.1
            ));
        }
        Ok(())
    }
}
