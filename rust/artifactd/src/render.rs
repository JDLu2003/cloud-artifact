//! 读懂和呈现页面：扫描 HTML（标题、可见文字、引用）、Markdown 渲染、给片段补上 HTML 骨架。
//! 发布时推断标题和检索文字、发布前检查、查看页都用这里的同一份实现。

use html5gum::{Token, Tokenizer, emitters::default::DefaultEmitter};
use regex::Regex;
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}

/// 一次 HTML 扫描的结果。
#[derive(Default, Debug)]
pub struct Scan {
    pub title: String,
    pub has_viewport: bool,
    pub has_html_tag: bool,
    /// 外链脚本的 src。
    pub scripts: Vec<String>,
    /// 外链样式表的 href。
    pub styles: Vec<String>,
    /// 所有资源引用。
    pub refs: Vec<String>,
    pub img_no_alt: usize,
    pub img_no_alt_examples: Vec<String>,
    /// 读者看得到的文字（不含代码、脚本、样式）。
    pub text: String,
    pub strong: usize,
    pub headings: Vec<String>,
}

const INLINE: &[&str] = &[
    "a", "b", "strong", "em", "i", "span", "small", "sub", "sup", "mark", "abbr", "time", "u", "s", "q", "cite", "label", "del",
    "ins", "dfn", "var", "bdi", "bdo", "data", "wbr", "tspan", "font",
];
const SKIP_TEXT: &[&str] = &["script", "style", "noscript", "template", "textarea", "code", "pre", "kbd", "samp"];
const REF_ATTRS: &[(&str, &[&str])] = &[
    ("img", &["src"]),
    ("script", &["src"]),
    ("link", &["href"]),
    ("source", &["src"]),
    ("video", &["src", "poster"]),
    ("audio", &["src"]),
    ("iframe", &["src"]),
    ("a", &["href"]),
    ("image", &["href", "xlink:href"]),
    ("embed", &["src"]),
    ("object", &["data"]),
    ("track", &["src"]),
];

fn s(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

pub fn scan(src: &[u8]) -> Scan {
    let mut d = Scan::default();
    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    let mut text = String::new();
    let (mut skip, mut heading) = (0usize, 0usize);
    let (mut in_title, mut title_done) = (false, false);
    let mut head_buf = String::new();
    let mut prev_end = false;
    for tok in Tokenizer::new_with_emitter(src, emitter).flatten() {
        let was_end = prev_end;
        prev_end = matches!(tok, Token::EndTag(_));
        match tok {
            Token::StartTag(t) => {
                if was_end {
                    text.push('\n');
                }
                let name = s(&t.name).to_ascii_lowercase();
                let attr = |k: &str| t.attributes.iter().find(|(n, _)| s(n).eq_ignore_ascii_case(k)).map(|(_, v)| s(v));
                match name.as_str() {
                    "html" => d.has_html_tag = true,
                    "title" if !title_done => in_title = true,
                    "meta" if attr("name").is_some_and(|v| v.eq_ignore_ascii_case("viewport")) => d.has_viewport = true,
                    "script" => d.scripts.extend(attr("src").map(|v| v.trim().to_string())),
                    "link" if attr("rel").unwrap_or_default().to_lowercase().contains("stylesheet") => {
                        d.styles.extend(attr("href").map(|v| v.trim().to_string()))
                    }
                    "img" if attr("alt").is_none() => {
                        d.img_no_alt += 1;
                        if d.img_no_alt_examples.len() < 3 {
                            d.img_no_alt_examples.push(short(&attr("src").unwrap_or_default(), 60));
                        }
                    }
                    "strong" | "b" => d.strong += 1,
                    "h1" | "h2" | "h3" | "h4" => {
                        heading += 1;
                        head_buf.clear();
                    }
                    _ => {}
                }
                let rel = attr("rel").unwrap_or_default().to_lowercase();
                let not_resource = name == "link" && ["preconnect", "dns-prefetch", "canonical"].iter().any(|r| rel.contains(r));
                if let Some((_, attrs)) = REF_ATTRS.iter().find(|(n, _)| *n == name) {
                    for a in attrs.iter().filter(|_| !not_resource) {
                        d.refs.extend(attr(a).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()));
                    }
                }
                if let Some(set) = attr("srcset") {
                    d.refs.extend(set.split(',').filter_map(|p| p.split_whitespace().next().map(String::from)));
                }
                if !t.self_closing && SKIP_TEXT.contains(&name.as_str()) {
                    skip += 1;
                }
                if !INLINE.contains(&name.as_str()) {
                    text.push('\n');
                }
            }
            Token::EndTag(t) => {
                let name = s(&t.name).to_ascii_lowercase();
                if name == "title" {
                    if in_title {
                        title_done = true;
                    }
                    in_title = false;
                } else if SKIP_TEXT.contains(&name.as_str()) && skip > 0 {
                    skip -= 1;
                }
                if matches!(name.as_str(), "h1" | "h2" | "h3" | "h4") && heading > 0 {
                    heading -= 1;
                    d.headings.push(head_buf.trim().to_string());
                }
                if !INLINE.contains(&name.as_str()) {
                    text.push('\n');
                }
            }
            Token::String(v) => {
                let v = s(&v);
                if in_title {
                    d.title += &v;
                } else if skip == 0 {
                    text += &v;
                    if heading > 0 {
                        head_buf += &v;
                    }
                }
            }
            _ => {}
        }
    }
    d.title = collapse(&d.title).trim().to_string();
    d.text = text;
    d
}

re!(SPACE, r"[ \t\r\n\x0c]+");

fn collapse(s: &str) -> String {
    SPACE.replace_all(s, " ").into_owned()
}

/// 读者看到的文字，按行整理。
pub fn visible_text(src: &[u8]) -> String {
    scan(src).text.lines().map(|l| collapse(l).trim().to_string()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

pub fn has_skeleton(src: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&src[..src.len().min(4096)]).to_lowercase();
    head.contains("<html") || head.contains("<!doctype")
}

pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.into() } else { s.chars().take(n).collect::<String>() + "…" }
}

// ---------- 标题、描述、检索文字 ----------

re!(FRONT_BLOCK, r"(?s)\A---\r?\n(.*?)\r?\n---\r?\n");
re!(FRONT_TITLE, r#"(?m)^title:\s*["']?(.+?)["']?\s*$"#);
re!(FRONT_DESC, r#"(?m)^description:\s*["']?(.+?)["']?\s*$"#);
re!(FRONT_COMMENTS, r#"(?m)^comments:\s*["']?([A-Za-z0-9_]+)["']?\s*$"#);
re!(MD_TITLE, r"(?m)^#\s+(.+?)\s*#*\s*$");
re!(META_DESC, r#"(?is)<meta\s+[^>]*name=["']description["'][^>]*content=["']([^"']+)["']"#);
re!(META_DESC2, r#"(?is)<meta\s+[^>]*content=["']([^"']+)["'][^>]*name=["']description["']"#);

/// Markdown 的前置元数据：标题、描述和去掉元数据后的正文。
pub fn front_matter(src: &str) -> (String, String, &str) {
    let Some(m) = FRONT_BLOCK.captures(src) else { return (String::new(), String::new(), src) };
    let block = m.get(1).unwrap().as_str();
    let get = |re: &Regex| re.captures(block).map(|c| c[1].to_string()).unwrap_or_default();
    (get(&FRONT_TITLE), get(&FRONT_DESC), &src[m.get(0).unwrap().end()..])
}

/// 前置元数据里的 `comments:`：评论存放的连接名，没写时为空。
pub fn front_comments(src: &str) -> String {
    FRONT_BLOCK
        .captures(src)
        .and_then(|m| FRONT_COMMENTS.captures(m.get(1).unwrap().as_str()).map(|c| c[1].to_string()))
        .unwrap_or_default()
}

/// 入口文件的类型：html、markdown 或 svg。
pub fn kind_of(entry: &str) -> Option<&'static str> {
    match crate::files::ext(entry).as_str() {
        "html" | "htm" => Some("html"),
        "md" | "markdown" => Some("markdown"),
        "svg" => Some("svg"),
        _ => None,
    }
}

pub fn title_of(kind: &str, src: &[u8]) -> String {
    match kind {
        "html" | "svg" => scan(&src[..src.len().min(64 << 10)]).title,
        "markdown" => {
            let src = String::from_utf8_lossy(src);
            let (t, _, body) = front_matter(&src);
            if !t.is_empty() {
                return t;
            }
            MD_TITLE.captures(body).map(|c| c[1].trim().to_string()).unwrap_or_default()
        }
        _ => String::new(),
    }
}

pub fn description_of(kind: &str, src: &[u8]) -> String {
    let src = String::from_utf8_lossy(src);
    match kind {
        "html" => {
            let mut end = src.len().min(16384);
            while !src.is_char_boundary(end) {
                end -= 1;
            }
            let head = &src[..end];
            META_DESC.captures(head).or_else(|| META_DESC2.captures(head)).map(|c| c[1].to_string()).unwrap_or_default()
        }
        "markdown" => front_matter(&src).1,
        _ => String::new(),
    }
}

pub fn search_text(kind: &str, src: &[u8], max: usize) -> String {
    let t = match kind {
        "html" | "svg" => visible_text(src),
        _ => String::from_utf8_lossy(src).into_owned(),
    };
    let mut end = t.len().min(max);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t[..end].to_string()
}

// ---------- 补骨架 ----------

const SKELETON_HEAD: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<style>
:root{color-scheme:light;padding-top:env(safe-area-inset-top,0px);padding-bottom:env(safe-area-inset-bottom,0px)}
body{margin:0;font:16px/1.6 system-ui,-apple-system,"PingFang SC","Hiragino Sans GB","Microsoft YaHei","Noto Sans CJK SC","Source Han Sans SC",sans-serif}
img{max-width:100%}
[hidden]{display:none!important}
</style>
"#;

const MERMAID_LOADER: &str = r#"<script src="/_lib/mermaid/mermaid.min.js"></script>
<script>(function(){try{var d=matchMedia('(prefers-color-scheme: dark)').matches;var t=document.documentElement.getAttribute('data-theme');if(t)d=t==='dark';mermaid.initialize({startOnLoad:true,theme:d?'dark':'neutral',securityLevel:'strict',fontFamily:'inherit'});}catch(e){}})();</script>
"#;

re!(MERMAID_USE, r#"class=["'][^"']*\bmermaid\b"#);
re!(MERMAID_SCRIPT, r"(?i)<script[^>]+mermaid");
re!(BODY_CLOSE, r"(?i)</body\s*>");

/// 直接查看 HTML 时的形式：片段补上骨架；用了 mermaid 却没加载时补上加载脚本。
pub fn wrap_html(src: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(src);
    let loader = if MERMAID_USE.is_match(&text) && !MERMAID_SCRIPT.is_match(&text) { MERMAID_LOADER } else { "" };
    if !has_skeleton(src) {
        return format!("{SKELETON_HEAD}</head>\n<body>\n{text}{loader}\n</body>\n</html>\n").into_bytes();
    }
    if loader.is_empty() {
        return src.to_vec();
    }
    match BODY_CLOSE.find(&text) {
        Some(m) => format!("{}{loader}{}", &text[..m.start()], &text[m.start()..]).into_bytes(),
        None => format!("{text}{loader}").into_bytes(),
    }
}

// ---------- Markdown ----------

#[derive(serde::Serialize, Default)]
pub struct TocItem {
    pub level: u8,
    pub id: String,
    pub text: String,
}

#[derive(Default)]
pub struct Markdown {
    pub title: String,
    pub body: String,
    pub toc: Vec<TocItem>,
    pub has_mermaid: bool,
    pub has_math: bool,
    pub has_code: bool,
    /// 开启评论时存放评论的连接名。
    pub comments: String,
}

re!(MERMAID_BLOCK, r#"(?s)<pre><code class="language-mermaid">(.*?)</code></pre>"#);
re!(MATH_BLOCK, r#"(?s)<pre><code class="language-(?:math|latex|katex)">(.*?)</code></pre>"#);
re!(DISPLAY_MATH, r"\$\$[^$]+\$\$");

/// 标题锚点：字母和数字保留，空白和连字符合并为一个 -。
pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if (c.is_whitespace() || c == '-' || c == '_') && !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

pub fn markdown(src: &str) -> Markdown {
    use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
    let (title, _, body) = front_matter(src);
    let mut doc = Markdown { title, comments: front_comments(src), ..Default::default() };
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_DEFINITION_LIST
        | Options::ENABLE_GFM;
    let mut events: Vec<Event> = Parser::new_ext(body, opts).collect();
    let mut used = std::collections::HashMap::<String, usize>::new();
    let mut first_h1 = true;
    let mut i = 0;
    while i < events.len() {
        match &events[i] {
            Event::Start(Tag::Heading { level, .. }) => {
                let level = *level as u8;
                let end = (i..events.len()).find(|j| matches!(events[*j], Event::End(TagEnd::Heading(_)))).unwrap_or(i);
                let text: String = events[i + 1..end]
                    .iter()
                    .filter_map(|e| match e {
                        Event::Text(t) | Event::Code(t) => Some(t.to_string()),
                        Event::SoftBreak => Some(" ".into()),
                        _ => None,
                    })
                    .collect::<String>()
                    .trim()
                    .to_string();
                let base = match slugify(&text) {
                    b if b.is_empty() => "section".to_string(),
                    b => b,
                };
                let n = used.entry(base.clone()).or_default();
                let id = if *n > 0 { format!("{base}-{n}") } else { base.clone() };
                *n += 1;
                if level == 1 && first_h1 {
                    first_h1 = false;
                    if doc.title.is_empty() {
                        doc.title = text.clone();
                    }
                }
                if level == 2 || level == 3 {
                    doc.toc.push(TocItem { level, id: id.clone(), text });
                }
                if let Event::Start(Tag::Heading { id: hid, .. }) = &mut events[i] {
                    *hid = Some(id.into());
                }
                let _ = HeadingLevel::H1;
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) => doc.has_code = true,
            _ => {}
        }
        i += 1;
    }
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events.into_iter());
    if MERMAID_BLOCK.is_match(&html) {
        doc.has_mermaid = true;
        html = MERMAID_BLOCK.replace_all(&html, r#"<pre class="mermaid">$1</pre>"#).into_owned();
    }
    if MATH_BLOCK.is_match(&html) {
        doc.has_math = true;
        html = MATH_BLOCK.replace_all(&html, r#"<div class="math-display">$1</div>"#).into_owned();
    }
    doc.has_math |= DISPLAY_MATH.is_match(body);
    doc.body = html;
    doc
}
