//! 发布前检查。规则（查什么、阈值、级别、提示）写在 YAML 里，这里只提供检查方式：
//! 规则文件的读取、合并和校验，几种通用的文字检查，以及写在代码里的页面结构检查。
//! 检查只给出提示，不阻止发布。

use crate::decl;
use crate::render::{self, short};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

static DEFAULT_RULES: include_dir::Dir = include_dir::include_dir!("$CARGO_MANIFEST_DIR/../../internal/lint/rules");

/// 检测逻辑写在代码里的规则；级别和提示仍在规则文件里。
const BUILTIN: &[&str] = &[
    "missing-title", "missing-viewport", "insecure-script", "blocked-script", "blocked-style", "img-alt", "template-sample",
    "placeholder", "viewport-height", "no-dark-mode", "storage-unguarded", "large-inline-data", "missing-file", "bad-root-path",
    "bad-declaration", "art-missing-lib", "missing-declaration", "unknown-connection",
];

/// 中文规则的门槛：至少这么多汉字才按中文检查。
const ZH_MIN_HAN: usize = 20;
const HEAD_LINES: usize = 12;

#[derive(Serialize, Clone, Debug)]
pub struct Warning {
    pub level: String,
    pub rule: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file: String,
    pub message: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Pattern {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub regex: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Examples {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hit: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pass: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Rule {
    pub id: String,
    pub level: String,
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scope: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lang: String,
    #[serde(skip_serializing)]
    pub enabled: Option<bool>,
    pub message: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message_mixed: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<Pattern>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub counter: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub split: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub each: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub max_runes: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub min_count: usize,
    #[serde(skip_serializing_if = "is_zero_f")]
    pub min_per_mille: f64,
    #[serde(skip_serializing_if = "is_zero_f")]
    pub min_ratio: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_examples: Option<usize>,
    #[serde(skip_serializing_if = "is_zero")]
    pub per_chars: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub base: usize,
    pub examples: Examples,
    #[serde(skip_serializing)]
    pub add_words: Vec<String>,
    #[serde(skip_serializing)]
    pub remove_words: Vec<String>,
    #[serde(skip_deserializing)]
    pub source: String,
    #[serde(skip_deserializing, rename(serialize = "enabled"))]
    pub on: bool,
    #[serde(skip)]
    compiled: Compiled,
}

fn is_zero_f(f: &f64) -> bool {
    *f == 0.0
}

#[derive(Clone, Debug, Default)]
struct Compiled {
    phrases: Vec<(Regex, String)>,
    any: Option<Regex>,
    exclude: Vec<Regex>,
    counter: Option<Regex>,
    split: Option<Regex>,
    each: Option<Regex>,
}

impl Rule {
    fn max_ex(&self) -> usize {
        self.max_examples.unwrap_or(5)
    }

    fn validate(&mut self) -> Result<(), String> {
        if !["error", "warn", "info"].contains(&self.level.as_str()) {
            return Err(format!("level 必须是 error、warn 或 info，现在是 {:?}", self.level));
        }
        if !["builtin", "phrases", "pattern", "consistency", "emphasis"].contains(&self.kind.as_str()) {
            return Err(format!("未知的 kind {:?}", self.kind));
        }
        if self.message.trim().is_empty() {
            return Err("缺少 message".into());
        }
        if !["", "zh", "en"].contains(&self.lang.as_str()) {
            return Err("lang 只能是 zh 或 en".into());
        }
        match self.kind.as_str() {
            "phrases" if !self.scope.is_empty() && self.scope != "text" => return Err("phrases 只能用于 text".into()),
            "phrases" if self.words.is_empty() && self.patterns.is_empty() => return Err("phrases 需要 words 或 patterns".into()),
            "pattern" if !["text", "line", "label", "head-label", "heading", "clause", "sentence"].contains(&self.scope.as_str()) => {
                return Err(format!("未知的 scope {:?}", self.scope));
            }
            "pattern" if self.patterns.is_empty() && self.split.is_empty() => return Err("pattern 需要 patterns 或 split".into()),
            "pattern" if self.split.is_empty() != self.each.is_empty() => return Err("split 和 each 要一起写".into()),
            "consistency" if self.patterns.is_empty() || self.counter.is_empty() => return Err("consistency 需要 patterns 和 counter".into()),
            "emphasis" if self.per_chars == 0 => return Err("emphasis 需要 per_chars".into()),
            _ => {}
        }
        if self.kind != "pattern" && (!self.split.is_empty() || !self.exclude.is_empty() || self.max_runes > 0) {
            return Err("split、each、exclude、max_runes 只用于 pattern".into());
        }
        self.on = self.enabled.unwrap_or(true);
        Ok(())
    }

    fn compile(&mut self) -> Result<(), String> {
        let re = |what: &str, s: &str| Regex::new(s).map_err(|e| format!("{what} {s:?}：{e}"));
        let opt = |what: &str, s: &str| if s.is_empty() { Ok(None) } else { re(what, s).map(Some) };
        let mut c = Compiled::default();
        for w in &self.words {
            c.phrases.push((Regex::new(&regex::escape(w)).unwrap(), w.clone()));
        }
        let mut alts = vec![];
        for p in &self.patterns {
            c.phrases.push((re("正则", &p.regex)?, if p.name.is_empty() { p.regex.clone() } else { p.name.clone() }));
            alts.push(format!("(?:{})", p.regex));
        }
        if !alts.is_empty() {
            c.any = Some(re("正则", &alts.join("|"))?);
        }
        c.exclude = self.exclude.iter().map(|e| re("exclude", e)).collect::<Result<_, _>>()?;
        c.counter = opt("counter", &self.counter)?;
        c.split = opt("split", &self.split)?;
        c.each = opt("each", &self.each)?;
        self.compiled = c;
        Ok(())
    }

    fn warning(&self, file: &str, count: usize, mut examples: Vec<String>, msg: &str, vars: &[(&str, String)]) -> Warning {
        examples.truncate(self.max_ex());
        let mut message = msg.to_string();
        for (k, v) in vars {
            message = message.replace(&format!("{{{k}}}"), v);
        }
        Warning { level: self.level.clone(), rule: self.id.clone(), file: file.into(), message, count, examples }
    }
}

/// 一组生效的规则。
#[derive(Clone, Debug, Default)]
pub struct Policy {
    rules: Vec<Rule>,
}

const KNOWN_FIELDS: &[&str] = &[
    "id", "level", "kind", "scope", "lang", "enabled", "message", "message_mixed", "words", "patterns", "exclude", "counter", "split",
    "each", "max_runes", "min_count", "min_per_mille", "min_ratio", "max_examples", "per_chars", "base", "examples", "add_words",
    "remove_words",
];

impl Policy {
    /// 内置规则，再按文件名顺序叠加 `dir` 下的 YAML（为空时只用内置规则）。
    pub fn load(dir: &str) -> Result<Policy, String> {
        let mut p = Policy::default();
        let mut files: Vec<_> = DEFAULT_RULES.files().filter(|f| f.path().extension().is_some_and(|e| e == "yaml")).collect();
        files.sort_by_key(|f| f.path().to_owned());
        for f in files {
            p.add(&format!("rules/{}", f.path().display()), f.contents_utf8().unwrap_or(""), false)?;
        }
        if let Some(id) = BUILTIN.iter().find(|id| p.get(id).is_none()) {
            return Err(format!("内置规则缺少 {id} 的定义"));
        }
        if !dir.is_empty() {
            let mut files: Vec<_> = std::fs::read_dir(dir)
                .map_err(|e| format!("{dir}：{e}"))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|e| e == "yaml" || e == "yml"))
                .collect();
            files.sort();
            if files.is_empty() {
                return Err(format!("规则目录 {dir} 里没有 .yaml 文件"));
            }
            for f in files {
                let src = std::fs::read_to_string(&f).map_err(|e| format!("{}：{e}", f.display()))?;
                p.add(&f.display().to_string(), &src, true)?;
            }
        }
        for r in &mut p.rules {
            r.compile().map_err(|e| format!("{}：规则 {}：{e}", r.source, r.id))?;
        }
        Ok(p)
    }

    fn get(&self, id: &str) -> Option<&Rule> {
        self.rules.iter().find(|r| r.id == id)
    }

    fn add(&mut self, file: &str, src: &str, overriding: bool) -> Result<(), String> {
        let doc: Value = serde_saphyr::from_str(src).map_err(|e| format!("{file}：{e}"))?;
        let Value::Object(mut top) = doc else { return Err(format!("{file}：顶层应当是 rules: [...]")) };
        if let Some(k) = top.keys().find(|k| *k != "rules") {
            return Err(format!("{file}：不认识的字段 {k}"));
        }
        let Some(Value::Array(rules)) = top.remove("rules") else { return Ok(()) };
        for (i, node) in rules.into_iter().enumerate() {
            let Value::Object(node) = node else { return Err(format!("{file} 第 {} 条：规则应当是对象", i + 1)) };
            let id = node.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if id.is_empty() {
                return Err(format!("{file} 第 {} 条：规则缺少 id", i + 1));
            }
            if let Some(k) = node.keys().find(|k| !KNOWN_FIELDS.contains(&k.as_str())) {
                return Err(format!("{file}：规则 {id}：不认识的字段 {k}"));
            }
            let old = self.rules.iter().position(|r| r.id == id);
            if old.is_some() && !overriding {
                return Err(format!("{file}：规则 {id} 重复定义"));
            }
            let mut merged: Map<String, Value> = match old {
                Some(i) => match serde_json::to_value(&self.rules[i]).unwrap() {
                    Value::Object(mut m) => {
                        for k in ["source", "enabled"] {
                            m.remove(k);
                        }
                        if let Some(e) = self.rules[i].enabled {
                            m.insert("enabled".into(), e.into());
                        }
                        m
                    }
                    _ => unreachable!(),
                },
                None => Map::new(),
            };
            merged.extend(node);
            let mut r: Rule = serde_json::from_value(Value::Object(merged)).map_err(|e| format!("{file}：规则 {id}：{e}"))?;
            if let Some(i) = old {
                if r.kind != self.rules[i].kind {
                    return Err(format!("{file}：规则 {id} 不能改 kind"));
                }
            } else if r.kind == "builtin" && !BUILTIN.contains(&id.as_str()) {
                return Err(format!("{file}：没有名为 {id} 的内置检查"));
            }
            let mut words = std::mem::take(&mut r.words);
            words.extend(std::mem::take(&mut r.add_words));
            let drop: HashSet<String> = std::mem::take(&mut r.remove_words).into_iter().collect();
            let mut seen = HashSet::new();
            r.words = words.into_iter().filter(|w| !drop.contains(w) && seen.insert(w.clone())).collect();
            r.source = file.to_string();
            r.validate().map_err(|e| format!("{file}：规则 {id}：{e}"))?;
            match old {
                Some(i) => self.rules[i] = r,
                None => self.rules.push(r),
            }
        }
        Ok(())
    }

    /// 全部规则（含已关闭的），按定义顺序。
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// 按规则生成一条提示；规则关闭时为空。
    fn warn(&self, id: &str, file: &str, count: usize, examples: Vec<String>, vars: &[(&str, String)]) -> Vec<Warning> {
        let r = self.get(id).expect("未定义的内置规则");
        if r.on { vec![r.warning(file, count, examples, &r.message, vars)] } else { vec![] }
    }
}

// ---------- 输入与汇总 ----------

pub struct Input<'a> {
    /// 需要检查的文本文件（html/md/css/js/svg 和 artifact.json），按路径排序。
    pub files: BTreeMap<String, Vec<u8>>,
    pub all_paths: HashSet<String>,
    pub entry: String,
    pub allowlist: &'a [String],
    pub lib_exists: &'a dyn Fn(&str) -> bool,
    pub decl_limits: (i64, i64),
}

pub fn summary(ws: &[Warning]) -> (usize, usize, usize) {
    let n = |l: &str| ws.iter().filter(|w| w.level == l).count();
    (n("error"), n("warn"), ws.len() - n("error") - n("warn"))
}

impl Policy {
    /// 检查一个版本的文件，结果按严重程度排序。
    pub fn check(&self, input: &Input) -> Vec<Warning> {
        let mut ws = vec![];
        for (name, src) in &input.files {
            match crate::files::ext(name).as_str() {
                "html" | "htm" => ws.extend(self.check_html(name, src, input)),
                "md" | "markdown" => ws.extend(self.check_markdown(name, src, input)),
                "svg" if *name == input.entry => ws.extend(self.check_prose(name, &render::visible_text(src), &[], 0)),
                _ => {}
            }
        }
        ws.extend(self.check_connections(input));
        let rank = |l: &str| ["error", "warn", "info"].iter().position(|x| *x == l).unwrap_or(2);
        ws.sort_by_key(|w| rank(&w.level));
        ws
    }
}

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}

re!(VH, r"(?i)(min-)?height\s*:\s*100s?vh");
re!(DARK, r"prefers-color-scheme|data-theme");
re!(LOREM, r"(?i)lorem ipsum");
re!(COLOR_SCHEME, r"color-scheme\s*:");
re!(LOCAL_STORAGE, r"\blocalStorage\b|\bsessionStorage\b");
re!(TRY, r"\btry\s*\{");

fn allowed(origin: &str, list: &[String]) -> bool {
    list.iter().map(|a| a.trim().trim_end_matches('/').to_lowercase()).filter(|a| !a.is_empty()).any(|a| origin == a || format!("{origin}/").starts_with(&format!("{a}/")))
}

fn origin_of(raw: &str) -> String {
    let raw = if raw.starts_with("//") { format!("https:{raw}") } else { raw.to_string() };
    crate::config::origin_of(&raw).to_lowercase()
}

enum Ref {
    Skip,
    Local(String),
    Root(String),
    External,
}

/// 把页面里的引用解析成包内路径。
fn resolve(from: &str, r: &str) -> Ref {
    let r = r.trim();
    let lr = r.to_lowercase();
    if r.is_empty() || r.starts_with('#') || ["data:", "blob:", "mailto:", "tel:", "sms:", "javascript:", "about:"].iter().any(|p| lr.starts_with(p)) {
        return Ref::Skip;
    }
    if ["http://", "https://", "//"].iter().any(|p| lr.starts_with(p)) {
        return Ref::External;
    }
    if r.contains("{{") || r.contains("${") {
        return Ref::Skip;
    }
    let r = r.split(['?', '#']).next().unwrap_or("");
    let r = percent_encoding::percent_decode_str(r).decode_utf8().map(|c| c.into_owned()).unwrap_or(r.to_string());
    if r.starts_with('/') {
        return Ref::Root(clean(&r));
    }
    if r.is_empty() {
        return Ref::Skip;
    }
    let dir = from.rsplit_once('/').map(|x| x.0).unwrap_or("");
    let joined = if dir.is_empty() { r } else { format!("{dir}/{r}") };
    Ref::Local(clean(&joined).trim_start_matches("./").to_string())
}

/// 与 Go 的 path.Clean 相同：去掉 . 和多余的 /，按 .. 回退（相对路径回退不掉的 .. 保留）。
fn clean(p: &str) -> String {
    let rooted = p.starts_with('/');
    let mut out: Vec<&str> = vec![];
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." if out.last().is_some_and(|l| *l != "..") => {
                out.pop();
            }
            ".." if rooted => {}
            s => out.push(s),
        }
    }
    let s = out.join("/");
    match (rooted, s.is_empty()) {
        (true, _) => format!("/{s}"),
        (false, true) => ".".into(),
        _ => s,
    }
}

fn first_n(v: &[String], n: usize) -> Vec<String> {
    v.iter().take(n).map(|s| short(s, 90)).collect()
}

impl Policy {
    fn check_html(&self, file: &str, src: &[u8], input: &Input) -> Vec<Warning> {
        let mut ws = vec![];
        let d = render::scan(src);
        let text = String::from_utf8_lossy(src);
        let is_entry = file == input.entry;
        if is_entry && d.title.is_empty() {
            ws.extend(self.warn("missing-title", file, 0, vec![], &[]));
        }
        if d.has_html_tag && !d.has_viewport {
            ws.extend(self.warn("missing-viewport", file, 0, vec![], &[]));
        }
        for s in &d.scripts {
            if matches!(resolve(file, s), Ref::External) {
                if s.to_lowercase().starts_with("http://") {
                    ws.extend(self.warn("insecure-script", file, 0, vec![short(s, 90)], &[]));
                } else if !allowed(&origin_of(s), input.allowlist) {
                    ws.extend(self.warn("blocked-script", file, 0, vec![short(s, 90)], &[]));
                }
            }
        }
        for s in &d.styles {
            if matches!(resolve(file, s), Ref::External) && !allowed(&origin_of(s), input.allowlist) {
                ws.extend(self.warn("blocked-style", file, 0, vec![short(s, 90)], &[]));
            }
        }
        ws.extend(self.check_refs(file, &d.refs, input));
        if d.img_no_alt > 0 {
            ws.extend(self.warn("img-alt", file, d.img_no_alt, d.img_no_alt_examples.clone(), &[]));
        }
        if text.contains("TEMPLATE-SAMPLE") {
            ws.extend(self.warn("template-sample", file, 0, vec![], &[]));
        }
        if is_entry {
            if LOREM.is_match(&text) {
                ws.extend(self.warn("placeholder", file, 0, vec![], &[]));
            }
            if VH.is_match(&text) {
                ws.extend(self.warn("viewport-height", file, 0, vec![], &[]));
            }
            let css_dark = input.files.iter().any(|(p, b)| {
                let b = String::from_utf8_lossy(b);
                p.to_lowercase().ends_with(".css") && (DARK.is_match(&b) || COLOR_SCHEME.is_match(&b))
            });
            if !DARK.is_match(&text) && !COLOR_SCHEME.is_match(&text) && !css_dark {
                ws.extend(self.warn("no-dark-mode", file, 0, vec![], &[]));
            }
            if LOCAL_STORAGE.is_match(&text) && !TRY.is_match(&text) {
                ws.extend(self.warn("storage-unguarded", file, 0, vec![], &[]));
            }
        }
        if big_data_uri(&text, 1_400_000) {
            ws.extend(self.warn("large-inline-data", file, 0, vec![], &[]));
        }
        ws.extend(self.check_prose(file, &d.text, &d.headings, d.strong));
        ws
    }

    fn check_refs(&self, file: &str, refs: &[String], input: &Input) -> Vec<Warning> {
        let (mut missing, mut root_missing) = (vec![], vec![]);
        let mut seen = HashSet::new();
        for r in refs.iter().filter(|r| seen.insert(r.as_str())) {
            match resolve(file, r) {
                Ref::Local(t) => {
                    let exists = !t.starts_with("..")
                        && (input.all_paths.contains(&t) || input.all_paths.contains(&format!("{}/index.html", t.trim_end_matches('/'))));
                    if !exists {
                        missing.push(r.clone());
                    }
                }
                Ref::Root(t) => {
                    let ok = match t.strip_prefix("/_lib/") {
                        Some(lib) => (input.lib_exists)(lib),
                        None => t.starts_with("/a/") || t.starts_with("/c/"),
                    };
                    if !ok {
                        root_missing.push(r.clone());
                    }
                }
                _ => {}
            }
        }
        let mut ws = vec![];
        if !missing.is_empty() {
            ws.extend(self.warn("missing-file", file, missing.len(), first_n(&missing, 5), &[]));
        }
        if !root_missing.is_empty() {
            ws.extend(self.warn("bad-root-path", file, root_missing.len(), first_n(&root_missing, 5), &[]));
        }
        ws
    }

    fn check_markdown(&self, file: &str, src: &[u8], input: &Input) -> Vec<Warning> {
        static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?s)```.*?```|~~~.*?~~~").unwrap());
        re!(INLINE_CODE, "`[^`\n]+`");
        re!(IMAGE, r#"!\[([^\]]*)\]\(([^)\s]+)(?:\s+"[^"]*")?\)"#);
        re!(LINK, r#"\[([^\]]+)\]\(([^)\s]+)(?:\s+"[^"]*")?\)"#);
        re!(BOLD, r"\*\*[^*\n]+\*\*|__[^_\n]+__");
        re!(HEADING, r"(?m)^#{1,4}\s+(.+)$");
        re!(TAG, r"<[^>]+>");
        re!(FRONT, r"(?s)\A---\n.*?\n---\n");
        let all = String::from_utf8_lossy(src);
        let s = FRONT.replace(&all, "");
        let body = FENCE.replace_all(&s, "\n");
        let body = INLINE_CODE.replace_all(&body, " ").into_owned();
        let mut refs = vec![];
        let mut no_alt = 0;
        for m in IMAGE.captures_iter(&body) {
            refs.push(m[2].to_string());
            no_alt += m[1].trim().is_empty() as usize;
        }
        refs.extend(LINK.captures_iter(&body).map(|m| m[2].to_string()));
        let mut ws = self.check_refs(file, &refs, input);
        if no_alt > 0 {
            ws.extend(self.warn("img-alt", file, no_alt, vec![], &[]));
        }
        if s.contains("TEMPLATE-SAMPLE") {
            ws.extend(self.warn("template-sample", file, 0, vec![], &[]));
        }
        if LOREM.is_match(&body) {
            ws.extend(self.warn("placeholder", file, 0, vec![], &[]));
        }
        let heads: Vec<String> = HEADING.captures_iter(&body).map(|m| m[1].to_string()).collect();
        let bold = BOLD.find_iter(&body).count();
        let text = IMAGE.replace_all(&body, "$1");
        let text = LINK.replace_all(&text, "$1");
        let text = TAG.replace_all(&text, "");
        let text = text.replace("**", "").replace("__", "").replace('#', "").replace("> ", "").replace('|', "\n");
        ws.extend(self.check_prose(file, &text, &heads, bold));
        ws
    }

    fn check_connections(&self, input: &Input) -> Vec<Warning> {
        re!(ART_TAG, r"<art-[a-z]");
        re!(ART_LIB, r"/_lib/art\.js");
        re!(CONN_ATTR, r#"<art-[a-z-]+\b[^>]*?\s(?:connection|deliver)\s*=\s*["']([^"']+)["']"#);
        re!(CONNECT, r#"art\.connect\(\s*["'`]([^"'`]+)["'`]"#);
        let mut ws = vec![];
        let src = input.files.get(decl::FILE);
        let parsed = src.map(|s| decl::parse(s, input.decl_limits.0, input.decl_limits.1));
        if let Some(Err(e)) = &parsed {
            ws.extend(self.warn("bad-declaration", decl::FILE, 0, vec![], &[("detail", e.clone())]));
        }
        let mut used: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (p, b) in &input.files {
            let ext = crate::files::ext(p);
            if ext == "md" || ext == "markdown" {
                let n = crate::render::front_comments(&String::from_utf8_lossy(b));
                if !n.is_empty() {
                    used.entry(n).or_default().push(p.clone());
                }
                continue;
            }
            if !["html", "htm", "js", "mjs"].contains(&ext.as_str()) {
                continue;
            }
            let b = String::from_utf8_lossy(b);
            let names: Vec<String> = CONN_ATTR.captures_iter(&b).chain(CONNECT.captures_iter(&b)).map(|m| m[1].to_string()).collect();
            let html = ext == "html" || ext == "htm";
            let loads_lib = || {
                ART_LIB.is_match(&b)
                    || input.files.iter().any(|(q, s)| {
                        q.ends_with(".js") && ART_LIB.is_match(&String::from_utf8_lossy(s)) && b.contains(q.rsplit('/').next().unwrap())
                    })
            };
            if html && (ART_TAG.is_match(&b) || !names.is_empty()) && !loads_lib() {
                ws.extend(self.warn("art-missing-lib", p, 0, vec![], &[]));
            }
            for n in names.into_iter().filter(|n| n != "me") {
                let files = used.entry(n).or_default();
                if !files.contains(p) {
                    files.push(p.clone());
                }
            }
        }
        if used.is_empty() {
            return ws;
        }
        let Some(parsed) = parsed else {
            let names: Vec<&String> = used.keys().collect();
            let detail = names.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("、");
            let example = format!(r#"{{"connections":{{"{}":"store"}}}}"#, names[0]);
            ws.extend(self.warn("missing-declaration", decl::FILE, 0, vec![], &[("detail", detail), ("example", example)]));
            return ws;
        };
        let Ok(d) = parsed else { return ws };
        let unknown: Vec<String> = used
            .iter()
            .filter(|(n, _)| d.conn(n).is_none())
            .map(|(n, files)| format!("{n}（{}）{}", files.join("、"), decl::suggest(n, &d.names())))
            .collect();
        if !unknown.is_empty() {
            ws.extend(self.warn("unknown-connection", decl::FILE, unknown.len(), first_n(&unknown, 5), &[]));
        }
        ws
    }

    /// 对一份文字运行全部文字规则。
    fn check_prose(&self, file: &str, text: &str, headings: &[String], strong: usize) -> Vec<Warning> {
        let d = Prose::new(text, headings, strong);
        self.rules.iter().filter(|r| r.on && r.kind != "builtin" && d.lang_ok(&r.lang)).flat_map(|r| d.eval(r, file)).collect()
    }
}

// ---------- 文字检查 ----------

struct Prose<'a> {
    text: &'a str,
    headings: &'a [String],
    strong: usize,
    han: usize,
    words: usize,
    units: std::cell::RefCell<HashMap<String, Vec<String>>>,
}

fn han_count(s: &str) -> usize {
    s.chars().filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c) || ('\u{3400}'..='\u{4DBF}').contains(c)).count()
}

impl<'a> Prose<'a> {
    fn new(text: &'a str, headings: &'a [String], strong: usize) -> Self {
        Prose { text, headings, strong, han: han_count(text), words: text.split_whitespace().count(), units: Default::default() }
    }

    fn lang_ok(&self, lang: &str) -> bool {
        match lang {
            "zh" => self.han >= ZH_MIN_HAN,
            "en" => self.han < self.words,
            _ => true,
        }
    }

    /// 按范围切出文本单元。
    fn units(&self, scope: &str) -> Vec<String> {
        if let Some(u) = self.units.borrow().get(scope) {
            return u.clone();
        }
        let trimmed = |it: &mut dyn Iterator<Item = &str>| it.map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>();
        let out = match scope {
            "heading" => trimmed(&mut self.headings.iter().map(|s| s.as_str())),
            "clause" => trimmed(&mut self.text.split(['，', '。', '；', '：', '！', '？', '、', '\n', ',', ';', ':', '!', '?'])),
            "sentence" => trimmed(&mut self.text.split(['。', '！', '？', '\n'])),
            _ => {
                let lines = trimmed(&mut self.text.split('\n'));
                lines
                    .into_iter()
                    .enumerate()
                    .filter(|(i, l)| {
                        let (rl, han) = (l.chars().count(), han_count(l));
                        match scope {
                            "line" => (4..=60).contains(&rl) && han > 0 && l.matches('。').count() <= 1,
                            _ => rl <= 40 && han > 0 && !l.contains(['。', '；', '，', '：']) && (scope == "label" || *i < HEAD_LINES),
                        }
                    })
                    .map(|(_, l)| l)
                    .collect()
            }
        };
        self.units.borrow_mut().insert(scope.into(), out.clone());
        out
    }

    fn eval(&self, r: &Rule, file: &str) -> Vec<Warning> {
        let c = &r.compiled;
        let count;
        let (mut total, mut ex) = (0usize, vec![]);
        let mut vars: Vec<(&str, String)> = vec![];
        match r.kind.as_str() {
            "phrases" => {
                let mut hits: Vec<(String, usize)> =
                    c.phrases.iter().map(|(re, n)| (n.clone(), re.find_iter(self.text).count())).filter(|h| h.1 > 0).collect();
                hits.sort_by(|a, b| b.1.cmp(&a.1));
                count = hits.iter().map(|h| h.1).sum();
                ex = hits.iter().take(r.max_ex()).map(|(n, k)| if *k > 1 { format!("{n} ×{k}") } else { n.clone() }).collect();
            }
            "consistency" => {
                let any = c.any.as_ref().unwrap();
                count = any.find_iter(self.text).count();
                ex = contexts(self.text, any, r.max_ex());
                let present = c.counter.as_ref().unwrap().find_iter(self.text).count();
                if count > 0 && present > 0 && !r.message_mixed.is_empty() {
                    return vec![r.warning(file, count, ex, &r.message_mixed, &[("present", present.to_string()), ("count", count.to_string())])];
                }
            }
            "emphasis" => {
                let size = self.han + self.words;
                if self.strong == 0 || size == 0 {
                    return vec![];
                }
                let limit = size / r.per_chars + r.base;
                if self.strong <= limit {
                    return vec![];
                }
                count = self.strong;
                vars.push(("limit", limit.to_string()));
            }
            _ if r.scope == "text" => {
                let any = c.any.as_ref().unwrap();
                count = any.find_iter(self.text).count();
                ex = contexts(self.text, any, r.max_ex());
            }
            _ => {
                let units = self.units(&r.scope);
                total = units.len();
                ex = units.into_iter().filter(|u| match_unit(r, u)).collect();
                count = ex.len();
                ex = first_n(&ex, r.max_ex());
            }
        }
        if count == 0 || count < r.min_count {
            return vec![];
        }
        if r.min_per_mille > 0.0 && (self.han == 0 || count as f64 * 1000.0 / (self.han as f64) < r.min_per_mille) {
            return vec![];
        }
        if r.min_ratio > 0.0 && (total == 0 || (count as f64) / (total as f64) < r.min_ratio) {
            return vec![];
        }
        let per_mille = if self.han == 0 { "0".into() } else { format!("{:.1}", count as f64 * 1000.0 / self.han as f64) };
        vars.extend([("count", count.to_string()), ("total", total.to_string()), ("per_mille", per_mille)]);
        vec![r.warning(file, count, ex, &r.message, &vars)]
    }
}

fn match_unit(r: &Rule, u: &str) -> bool {
    let c = &r.compiled;
    if r.max_runes > 0 && u.chars().count() > r.max_runes {
        return false;
    }
    if c.exclude.iter().any(|e| e.is_match(u)) || c.any.as_ref().is_some_and(|a| !a.is_match(u)) {
        return false;
    }
    if let (Some(split), Some(each)) = (&c.split, &c.each) {
        let parts: Vec<&str> = split.split(u).collect();
        return parts.len() >= 2 && parts.iter().all(|p| each.is_match(p));
    }
    true
}

/// 命中处前后各约 8 个字。
fn contexts(text: &str, re: &Regex, n: usize) -> Vec<String> {
    re.find_iter(text)
        .take(n)
        .map(|m| {
            let before: String = text[..m.start()].chars().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect();
            let after: String = text[m.end()..].chars().take(8).collect();
            format!("{before}{}{after}", m.as_str()).trim().replace('\n', " ")
        })
        .collect()
}

/// 是否有超过 `limit` 字节的 base64 data URI。
fn big_data_uri(text: &str, limit: usize) -> bool {
    text.split(";base64,").skip(1).any(|rest| {
        rest.bytes().take_while(|c| c.is_ascii_alphanumeric() || b"+/=".contains(c)).count() >= limit
    })
}
