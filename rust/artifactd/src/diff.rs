//! 同一 artifact 两个版本的对比：文件级的增删改，文本文件的统一格式和并排视图。

use crate::error::Result;
use crate::files::is_text;
use crate::{App, fail};
use regex::Regex;
use serde::Serialize;
use similar::{Algorithm, DiffOp, TextDiff, capture_diff_slices};
use std::collections::BTreeMap;
use std::sync::LazyLock;

const MAX_LINES: usize = 6000;
const MAX_UNIFIED: usize = 400_000;
const MAX_ROWS: usize = 8000;

#[derive(Serialize, Clone)]
pub struct Seg {
    pub text: String,
    pub changed: bool,
}

#[derive(Serialize, Default, Clone)]
pub struct Row {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "is_zero")]
    pub ln: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub rn: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub l: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub r: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub skip: usize,
    /// 行内对比（只用于页面）。
    #[serde(skip_serializing_if = "Option::is_none", rename = "inline")]
    pub segs: Option<(Vec<Seg>, Vec<Seg>)>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Serialize, Default)]
pub struct FileDiff {
    pub path: String,
    pub status: &'static str,
    pub old_size: i64,
    pub new_size: i64,
    pub binary: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub too_big: bool,
    pub added: usize,
    pub removed: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unified: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<Row>,
}

#[derive(Serialize, Default)]
pub struct Diff {
    pub from: i64,
    pub to: i64,
    pub files: Vec<FileDiff>,
    pub added: usize,
    pub removed: usize,
    #[serde(rename = "changed_files")]
    pub changed: usize,
}

impl App {
    /// 对比两个版本。`rows` 为真时附带并排视图需要的行。
    pub fn diff(&self, id: &str, from: i64, to: i64, rows: bool) -> Result<Diff> {
        for v in [from, to] {
            if self.version(id, v)?.is_none() {
                return Err(fail!(404, "not_found", "版本 v{v} 不存在"));
            }
        }
        let mut both: BTreeMap<String, (Option<_>, Option<_>)> = BTreeMap::new();
        for f in self.version_files(id, from)? {
            let e = both.entry(f.path.clone()).or_default();
            e.0 = Some(f);
        }
        for f in self.version_files(id, to)? {
            let e = both.entry(f.path.clone()).or_default();
            e.1 = Some(f);
        }
        let mut d = Diff { from, to, ..Default::default() };
        for (path, (a, b)) in both {
            let mut fd = FileDiff {
                status: match (&a, &b) {
                    (Some(_), None) => "removed",
                    (None, Some(_)) => "added",
                    (Some(x), Some(y)) if x.sha256 == y.sha256 => "unchanged",
                    _ => "modified",
                },
                old_size: a.as_ref().map_or(0, |f| f.size),
                new_size: b.as_ref().map_or(0, |f| f.size),
                path,
                ..Default::default()
            };
            if fd.status != "unchanged" {
                d.changed += 1;
                let mime = &b.as_ref().or(a.as_ref()).unwrap().mime;
                let read = |v: i64, f: &Option<crate::model::VersionFile>| -> Result<Option<String>> {
                    match f {
                        None => Ok(Some(String::new())),
                        Some(f) => Ok(String::from_utf8(self.read_file(id, v, &f.path)?.to_vec()).ok()),
                    }
                };
                match (is_text(mime), read(from, &a)?, read(to, &b)?) {
                    (true, Some(old), Some(new)) => text_diff(&mut fd, &old, &new, from, to, rows),
                    _ => fd.binary = true,
                }
                d.added += fd.added;
                d.removed += fd.removed;
            }
            d.files.push(fd);
        }
        Ok(d)
    }
}

fn text_diff(fd: &mut FileDiff, old: &str, new: &str, from: i64, to: i64, with_rows: bool) {
    let diff = TextDiff::configure().algorithm(Algorithm::Myers).diff_lines(old, new);
    let (al, bl) = (diff.old_slices(), diff.new_slices());
    if al.len() > MAX_LINES || bl.len() > MAX_LINES {
        fd.too_big = true;
        return;
    }
    for op in diff.ops() {
        fd.removed += op.old_range().len();
        fd.added += op.new_range().len();
        if let DiffOp::Equal { len, .. } = op {
            fd.removed -= len;
            fd.added -= len;
        }
    }
    let mut u = diff
        .unified_diff()
        .context_radius(3)
        .header(&format!("v{from}/{}", fd.path), &format!("v{to}/{}", fd.path))
        .to_string();
    if u.len() > MAX_UNIFIED {
        let mut cut = MAX_UNIFIED;
        while !u.is_char_boundary(cut) {
            cut -= 1;
        }
        u.truncate(cut);
        u += "\n…（对比结果过长，已截断）\n";
    }
    fd.unified = u;
    if !with_rows {
        return;
    }
    let line = |s: &str| s.trim_end_matches(['\r', '\n']).to_string();
    let groups = diff.grouped_ops(3);
    let mut last = 0;
    for g in &groups {
        let start = g[0].old_range().start;
        if start > last {
            fd.rows.push(Row { kind: "skip", skip: start - last, ..Default::default() });
        }
        for op in g {
            let (o, n) = (op.old_range(), op.new_range());
            match op {
                DiffOp::Equal { .. } => fd.rows.extend(o.clone().zip(n.clone()).map(|(i, j)| Row { kind: "eq", ln: i + 1, rn: j + 1, l: line(al[i]), r: line(bl[j]), ..Default::default() })),
                DiffOp::Delete { .. } => fd.rows.extend(o.clone().map(|i| Row { kind: "del", ln: i + 1, l: line(al[i]), ..Default::default() })),
                DiffOp::Insert { .. } => fd.rows.extend(n.clone().map(|j| Row { kind: "ins", rn: j + 1, r: line(bl[j]), ..Default::default() })),
                DiffOp::Replace { .. } => {
                    for k in 0..o.len().max(n.len()) {
                        let mut row = Row { kind: "chg", ..Default::default() };
                        if k < o.len() {
                            (row.ln, row.l) = (o.start + k + 1, line(al[o.start + k]));
                        }
                        if k < n.len() {
                            (row.rn, row.r) = (n.start + k + 1, line(bl[n.start + k]));
                        }
                        if row.ln > 0 && row.rn > 0 {
                            row.segs = inline(&row.l, &row.r);
                        }
                        fd.rows.push(row);
                    }
                }
            }
        }
        last = g.last().unwrap().old_range().end;
    }
    if last < al.len() && !groups.is_empty() {
        fd.rows.push(Row { kind: "skip", skip: al.len() - last, ..Default::default() });
    }
    fd.rows.truncate(MAX_ROWS);
}

/// 两行的词级对比。相同部分不到一半时整行标色更清楚，返回 None。
fn inline(a: &str, b: &str) -> Option<(Vec<Seg>, Vec<Seg>)> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}_]+|\s+|.").unwrap());
    if a.len() > 20000 || b.len() > 20000 {
        return None;
    }
    let ta: Vec<&str> = TOKEN.find_iter(a).map(|m| m.as_str()).collect();
    let tb: Vec<&str> = TOKEN.find_iter(b).map(|m| m.as_str()).collect();
    let (mut la, mut lb, mut same) = (vec![], vec![], 0);
    fn push(segs: &mut Vec<Seg>, text: String, changed: bool) {
        match segs.last_mut() {
            _ if text.is_empty() => {}
            Some(s) if s.changed == changed => s.text += &text,
            _ => segs.push(Seg { text, changed }),
        }
    }
    for op in capture_diff_slices(Algorithm::Myers, &ta, &tb) {
        let x = ta[op.old_range()].concat();
        let y = tb[op.new_range()].concat();
        let changed = !matches!(op, DiffOp::Equal { .. });
        if !changed {
            same += x.len();
        }
        push(&mut la, x, changed);
        push(&mut lb, y, changed);
    }
    (same * 2 >= a.len().max(b.len())).then_some((la, lb))
}
