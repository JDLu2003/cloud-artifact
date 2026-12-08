//! 版本的文件集合。每个文件要么沿用旧版本（只有元数据和它所在的位置），要么是这次新写的（带内容）。
//! 发布、合并、整体替换、删除文件、局部编辑、回滚都是一种 [`Change`]，`apply` 把它作用到旧集合上。

use crate::error::{Error, Result};
use crate::fail;
use crate::model::VersionFile;
use bytes::Bytes;
use std::collections::BTreeMap;

pub fn ext(p: &str) -> String {
    let base = p.rsplit('/').next().unwrap_or(p);
    base.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// 校验并规范化包内路径。
pub fn clean_path(p: &str) -> Result<String, String> {
    let orig = p;
    let mut p = p.replace('\\', "/").trim().to_string();
    while let Some(rest) = p.strip_prefix("./") {
        p = rest.to_string();
    }
    if p.is_empty() {
        return Err("文件路径为空".into());
    }
    if p.starts_with('/') {
        return Err(format!("文件路径 {orig:?} 不能以 / 开头，请使用相对路径"));
    }
    if p.len() > 200 {
        return Err(format!("文件路径 {orig:?} 过长"));
    }
    let segs: Vec<&str> = p.split('/').collect();
    if segs.len() > 8 {
        return Err(format!("文件路径 {orig:?} 层级过深（最多 8 层）"));
    }
    for s in &segs {
        if s.is_empty() || *s == "." || *s == ".." {
            return Err(format!("文件路径 {orig:?} 不合法"));
        }
        if s.starts_with('.') {
            return Err(format!("文件路径 {orig:?} 含隐藏文件或目录"));
        }
        if let Some(c) = s.chars().find(|c| c.is_control() || ":*?\"<>|#%".contains(*c)) {
            return Err(format!("文件路径 {orig:?} 含不允许的字符 {c:?}"));
        }
    }
    Ok(p)
}

const MIME: &[(&str, &str)] = &[
    ("html", "text/html; charset=utf-8"),
    ("htm", "text/html; charset=utf-8"),
    ("css", "text/css; charset=utf-8"),
    ("js", "text/javascript; charset=utf-8"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("json", "application/json; charset=utf-8"),
    ("map", "application/json; charset=utf-8"),
    ("md", "text/markdown; charset=utf-8"),
    ("markdown", "text/markdown; charset=utf-8"),
    ("txt", "text/plain; charset=utf-8"),
    ("csv", "text/csv; charset=utf-8"),
    ("tsv", "text/tab-separated-values; charset=utf-8"),
    ("xml", "application/xml; charset=utf-8"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("ico", "image/x-icon"),
    ("bmp", "image/bmp"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("ttf", "font/ttf"),
    ("otf", "font/otf"),
    ("mp3", "audio/mpeg"),
    ("ogg", "audio/ogg"),
    ("wav", "audio/wav"),
    ("m4a", "audio/mp4"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
    ("pdf", "application/pdf"),
    ("wasm", "application/wasm"),
    ("glb", "model/gltf-binary"),
    ("gltf", "model/gltf+json"),
    ("geojson", "application/geo+json; charset=utf-8"),
    ("yaml", "text/yaml; charset=utf-8"),
    ("yml", "text/yaml; charset=utf-8"),
];

pub fn mime_by_ext(p: &str) -> Option<&'static str> {
    let e = ext(p);
    MIME.iter().find(|(x, _)| *x == e).map(|(_, m)| *m)
}

pub fn detect_mime(p: &str, data: &[u8]) -> Result<&'static str, String> {
    match mime_by_ext(p) {
        Some(m) => Ok(m),
        None if std::str::from_utf8(data).is_ok() => Ok("text/plain; charset=utf-8"),
        None => Err(format!("不支持的文件类型 {p:?}（只接受网页、样式、脚本、数据、图片、字体、音视频和 PDF）")),
    }
}

pub fn is_text(mime: &str) -> bool {
    mime.starts_with("text/") || ["json", "xml", "javascript"].iter().any(|k| mime.contains(k)) || mime.starts_with("image/svg")
}

/// 推断入口文件：约定的文件名优先，否则唯一的 html、唯一的 md、唯一的 svg。
pub fn guess_entry<'a>(paths: impl Iterator<Item = &'a String> + Clone) -> Option<String> {
    for c in ["index.html", "index.htm", "index.md", "README.md", "index.svg"] {
        if paths.clone().any(|p| p == c) {
            return Some(c.into());
        }
    }
    let of = |kind: &str| paths.clone().filter(|p| crate::render::kind_of(p) == Some(kind)).cloned().collect::<Vec<_>>();
    match (of("html").as_slice(), of("markdown").as_slice(), of("svg").as_slice()) {
        ([one], _, _) | ([], [one], _) | ([], [], [one]) => Some(one.clone()),
        _ => None,
    }
}

// ---------- 文件集合 ----------

#[derive(Clone, Debug)]
pub struct Entry {
    pub meta: VersionFile,
    /// 新写的文件带着内容。
    pub data: Option<Bytes>,
    /// 沿用的文件：它在存储里的位置。
    pub from: Option<String>,
}

pub type FileSet = BTreeMap<String, Entry>;

/// 把版本的文件列表变成沿用的集合。
pub fn inherited(id: &str, version: i64, files: Vec<VersionFile>) -> FileSet {
    files
        .into_iter()
        .map(|f| {
            let key = crate::blobs::key(id, version, &f.path);
            (f.path.clone(), Entry { meta: f, data: None, from: Some(key) })
        })
        .collect()
}

/// 文件的新内容；None 表示删除。
pub type Content = Option<Bytes>;

/// 一次变更。
#[derive(Default)]
pub struct Change {
    pub files: Vec<(String, Content)>,
    /// 沿用其他位置的文件（回滚）。
    pub keep: FileSet,
    /// 未提到的旧文件全部删除。
    pub replace: bool,
    pub title: Option<String>,
    pub description: Option<String>,
    pub visibility: Option<String>,
    pub entry: Option<String>,
    pub message: String,
    pub source: &'static str,
    pub base_version: Option<i64>,
}

/// 把变更作用到旧集合上。只检查路径和类型，大小限制由调用方按配额判断。
pub fn apply(old: &FileSet, c: &Change) -> Result<FileSet> {
    let mut set = if c.replace { FileSet::new() } else { old.clone() };
    set.extend(c.keep.clone());
    for (p, content) in &c.files {
        let p = clean_path(p).map_err(|e| Error::new(400, "bad_path", e))?;
        match content {
            None => {
                if set.remove(&p).is_none() && !c.replace {
                    return Err(fail!(400, "bad_path", "要删除的文件 {p:?} 不存在"));
                }
            }
            Some(data) => {
                let mime = detect_mime(&p, data).map_err(|e| Error::new(415, "bad_type", e))?;
                let meta = VersionFile { path: p.clone(), sha256: crate::tokens::sha256_hex(data), size: data.len() as i64, mime: mime.into() };
                set.insert(p, Entry { meta, data: Some(data.clone()), from: None });
            }
        }
    }
    Ok(set)
}

/// 两个集合的内容是否相同（只比路径和内容哈希）。
pub fn same(a: &FileSet, b: &FileSet) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|((pa, ea), (pb, eb))| pa == pb && ea.meta.sha256 == eb.meta.sha256)
}

pub fn format_bytes(n: i64) -> String {
    let f = n as f64;
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", f / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", f / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KB", f / 1024.0),
        n => format!("{n} B"),
    }
}

pub fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
