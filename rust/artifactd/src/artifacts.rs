//! artifact 的读取和唯一的写入流程。
//!
//! 发布、更新、局部编辑、回滚都先变成一个 [`Change`]，再走 [`App::commit`]：
//! 校验路径与类型、推断入口、解析声明、检查、配额、写文件、写数据库、更新内容分发指针。
//! 发布前检查调用同一流程的预演部分（[`App::plan`]）。

use crate::access::{Access, Creds, Op, Principal, relation, require};
use crate::accounts::Actor;
use crate::blobs::key;
use crate::db::Read;
use crate::error::{Error, Result, bad_request};
use crate::files::{self, Change, Entry, FileSet, format_bytes, truncate};
use crate::lint::{self, Warning};
use crate::model::*;
use crate::{App, decl, fail, p, render};
use bytes::Bytes;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

const TITLE_MAX: usize = 120;
const DESC_MAX: usize = 500;
const MESSAGE_MAX: usize = 500;

pub fn valid_visibility(v: &str) -> bool {
    ["private", "unlisted", "public"].contains(&v)
}

#[derive(Serialize, Default, Debug)]
pub struct Published {
    pub id: String,
    pub version: i64,
    pub url: String,
    pub raw_url: String,
    pub title: String,
    pub visibility: String,
    pub entry: String,
    pub kind: String,
    pub files: usize,
    pub size: i64,
    pub created: bool,
    pub unchanged: bool,
    pub warnings: Vec<Warning>,
}

/// 预演的结果：新版本的文件、入口、类型、检查用的文本和检查结果。
pub struct Plan {
    pub set: FileSet,
    pub entry: String,
    pub kind: &'static str,
    pub texts: BTreeMap<String, Vec<u8>>,
    pub warnings: Vec<Warning>,
}

#[derive(Default)]
pub struct ListQuery {
    pub owner: i64,
    pub q: String,
    pub visibility: String,
    pub kind: String,
    pub deleted: bool,
    pub sort: String,
    pub limit: i64,
    pub offset: i64,
}

impl App {
    // ---------- 读取 ----------

    pub fn artifact(&self, id: &str) -> Result<Option<Artifact>> {
        self.db.row(&format!("{ART_SELECT} WHERE a.id=?"), &p![id])
    }

    pub fn find(&self, id: &str) -> Result<Artifact> {
        self.artifact(id)?.ok_or_else(|| fail!(404, "not_found", "artifact {id} 不存在"))
    }

    /// 以全局主体的身份取 artifact，并要求能做某类操作。
    pub fn load(&self, p: &Principal, id: &str, op: Op) -> Result<(Artifact, Access)> {
        let art = self.find(id)?;
        let creds = Creds { principal: Some(p.clone()), ..Default::default() };
        let a = relation(self, &creds, &art)?;
        require(&a, &art, op)?;
        Ok((art, a))
    }

    pub fn versions(&self, id: &str) -> Result<Vec<Version>> {
        self.db.rows(&format!("{VERSION_SELECT} WHERE v.artifact_id=? ORDER BY v.number DESC"), &p![id])
    }

    pub fn version(&self, id: &str, n: i64) -> Result<Option<Version>> {
        self.db.row(&format!("{VERSION_SELECT} WHERE v.artifact_id=? AND v.number=?"), &p![id, n])
    }

    pub fn version_files(&self, id: &str, n: i64) -> Result<Vec<VersionFile>> {
        self.db.rows("SELECT path,sha256,size,mime FROM version_files WHERE artifact_id=? AND version=? ORDER BY path", &p![id, n])
    }

    pub fn version_file(&self, id: &str, n: i64, path: &str) -> Result<Option<VersionFile>> {
        self.db.row("SELECT path,sha256,size,mime FROM version_files WHERE artifact_id=? AND version=? AND path=?", &p![id, n, path])
    }

    /// 读一个版本里的文件内容。
    pub fn read_file(&self, id: &str, n: i64, path: &str) -> Result<Bytes> {
        self.read_key(&key(id, n, path))
    }

    fn read_key(&self, k: &str) -> Result<Bytes> {
        self.blobs.read(k)?.ok_or_else(|| fail!(500, "blob_missing", "文件 {k} 的内容在存储中缺失"))
    }

    pub fn list_artifacts(&self, q: &ListQuery) -> Result<(Vec<Artifact>, i64)> {
        let mut w = vec![if q.deleted { "a.deleted_at IS NOT NULL" } else { "a.deleted_at IS NULL" }.to_string()];
        let mut a = vec![];
        if q.owner > 0 {
            w.push("a.owner_id=?".into());
            a.push(q.owner.into());
        }
        if !q.visibility.is_empty() {
            w.push("a.visibility=?".into());
            a.push((&q.visibility).into());
        }
        if !q.kind.is_empty() {
            w.push("a.kind=?".into());
            a.push((&q.kind).into());
        }
        let t = q.q.trim();
        if t.chars().count() >= 3 {
            w.push("a.id IN (SELECT id FROM artifacts_fts WHERE artifacts_fts MATCH ?)".into());
            a.push(format!("\"{}\"", t.replace('"', "\"\"")).into());
        } else if !t.is_empty() {
            let like = format!("%{}%", t.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            w.push(r"(a.title LIKE ? ESCAPE '\' OR a.description LIKE ? ESCAPE '\' OR a.id = ? OR a.id IN (SELECT id FROM artifacts_fts WHERE body LIKE ? ESCAPE '\'))".into());
            a.extend(p![&like, &like, t, &like]);
        }
        let w = format!(" WHERE {}", w.join(" AND "));
        let order = match q.sort.as_str() {
            "created" => "a.created_at DESC",
            "views" => "a.views DESC",
            "size" => "a.size_bytes DESC",
            "title" => "a.title COLLATE NOCASE",
            _ => "a.updated_at DESC",
        };
        let limit = if (1..=200).contains(&q.limit) { q.limit } else { 50 };
        let total = self.db.val(&format!("SELECT COUNT(*) FROM artifacts a{w}"), &a)?;
        let mut args = a;
        args.extend(p![limit, q.offset]);
        Ok((self.db.rows(&format!("{ART_SELECT}{w} ORDER BY {order} LIMIT ? OFFSET ?"), &args)?, total))
    }

    pub fn view_url(&self, id: &str) -> String {
        format!("{}/a/{id}", self.cfg.public_url)
    }

    // ---------- 预演：校验、入口、声明、检查 ----------

    /// 作用变更后的文件集合推断入口和类型，读出检查需要的文本并运行检查。
    pub fn plan(&self, set: FileSet, entry: Option<&str>, prev_entry: Option<&str>) -> Result<Plan> {
        let entry = match entry.map(str::trim).filter(|e| !e.is_empty()) {
            Some(e) => files::clean_path(e).map_err(|m| Error::new(400, "bad_entry", m))?,
            None => match prev_entry.filter(|e| set.contains_key(*e)) {
                Some(e) => e.to_string(),
                None => files::guess_entry(set.keys()).ok_or_else(|| {
                    fail!(400, "no_entry", "找不到入口文件。请提供 index.html（或唯一的 .html/.md 文件），或用 entry 指定。")
                })?,
            },
        };
        if !set.contains_key(&entry) {
            return Err(fail!(400, "no_entry", "入口文件 {entry} 不在本次文件列表中"));
        }
        let kind = render::kind_of(&entry).ok_or_else(|| fail!(400, "bad_entry", "入口文件 {entry:?} 必须是 .html、.md 或 .svg"))?;
        let (texts, warnings) = self.inspect(&set, &entry, true)?;
        Ok(Plan { texts, set, entry, kind, warnings })
    }

    /// 读出检查需要的文本并运行检查。`strict` 时声明写错直接拒绝（发布）；否则只作为检查结果（发布前检查）。
    pub fn inspect(&self, set: &FileSet, entry: &str, strict: bool) -> Result<(BTreeMap<String, Vec<u8>>, Vec<Warning>)> {
        let mut texts = BTreeMap::new();
        for (p, e) in set {
            let wanted = match files::ext(p).as_str() {
                "html" | "htm" | "md" | "markdown" | "js" | "mjs" | "css" => true,
                "svg" => p == entry,
                _ => p == decl::FILE,
            };
            if wanted {
                texts.insert(p.clone(), self.content(e)?.to_vec());
            }
        }
        let st = self.settings();
        let limits = (st.connection_limit, st.connection_limit_max);
        if strict {
            if let Some(src) = texts.get(decl::FILE) {
                decl::parse(src, limits.0, limits.1).map_err(|e| Error::new(400, "bad_declaration", e))?;
            }
        }
        let lib_exists = |p: &str| crate::pages::lib_exists(p);
        let input = lint::Input {
            files: texts,
            all_paths: set.keys().cloned().collect(),
            entry: entry.to_string(),
            allowlist: &st.cdn_allowlist,
            lib_exists: &lib_exists,
            decl_limits: limits,
        };
        let warnings = self.lint().check(&input);
        Ok((input.files, warnings))
    }

    fn content(&self, e: &Entry) -> Result<Bytes> {
        match (&e.data, &e.from) {
            (Some(d), _) => Ok(d.clone()),
            (None, Some(k)) => self.read_key(k),
            _ => Err(Error::internal("文件既没有内容也没有位置")),
        }
    }

    // ---------- 提交 ----------

    fn owner_lock(&self, owner: i64) -> Arc<Mutex<()>> {
        self.owner_locks.lock().unwrap().entry(owner).or_default().clone()
    }

    /// 新建 artifact（`art` 为空）或给已有 artifact 生成新版本。
    pub fn commit(&self, who: &Principal, art: Option<&Artifact>, c: Change) -> Result<Published> {
        let st = self.settings();
        let owner = match art {
            Some(a) if a.owner_id != who.user.id => self.user(a.owner_id)?.ok_or_else(|| Error::internal("所有者不存在"))?,
            _ => who.user.clone(),
        };
        let q = owner.quota(&st);
        let (cur, prev) = match art {
            Some(a) => {
                if let Some(b) = c.base_version.filter(|b| *b != a.current_version) {
                    return Err(fail!(409, "conflict", "版本冲突：你基于 v{b} 修改，但服务端当前是 v{}。先拉取最新版本合并后再发布。", a.current_version)
                        .with(json!({"current_version": a.current_version})));
                }
                (files::inherited(&a.id, a.current_version, self.version_files(&a.id, a.current_version)?), a.current_version)
            }
            None => {
                if self.count_artifacts(owner.id)? >= q.artifacts {
                    return Err(fail!(403, "quota_artifacts", "artifact 数量已达上限（{} 个）。删除不用的 artifact，或请管理员提高限额。", q.artifacts));
                }
                (FileSet::new(), 0)
            }
        };
        for (p, data) in &c.files {
            if let Some(d) = data.as_ref().filter(|d| d.len() as i64 > q.file_bytes) {
                return Err(fail!(413, "file_too_large", "文件 {p} 大小 {}，超过单文件上限 {}", format_bytes(d.len() as i64), format_bytes(q.file_bytes)));
            }
        }
        let set = files::apply(&cur, &c)?;
        if set.is_empty() {
            return Err(fail!(400, "empty", "没有任何文件可发布"));
        }
        if set.len() as i64 > q.files {
            return Err(fail!(413, "too_many_files", "单个版本最多 {} 个文件，本次有 {} 个", q.files, set.len()));
        }
        let total: i64 = set.values().map(|e| e.meta.size).sum();
        if total > q.version_bytes {
            return Err(fail!(413, "version_too_large", "本版本总大小 {}，超过上限 {}", format_bytes(total), format_bytes(q.version_bytes)));
        }
        let plan = self.plan(set, c.entry.as_deref(), art.map(|a| a.entry.as_str()))?;
        self.check_storage(&owner, &plan.set, &q)?;

        // 元数据
        let entry_src = plan.texts.get(&plan.entry).map(|v| v.as_slice()).unwrap_or(&[]);
        let mut title = c.title.as_deref().unwrap_or("").trim().to_string();
        if title.is_empty() {
            title = render::title_of(plan.kind, entry_src);
        }
        if title.is_empty() {
            title = art.map(|a| a.title.clone()).unwrap_or_default();
        }
        if title.is_empty() {
            let base = plan.entry.rsplit('/').next().unwrap();
            title = base.rsplit_once('.').map(|x| x.0).unwrap_or(base).to_string();
        }
        let title = truncate(&title, TITLE_MAX);
        let desc = match (&c.description, art) {
            (Some(d), _) => truncate(d.trim(), DESC_MAX),
            (None, Some(a)) => a.description.clone(),
            (None, None) => truncate(&render::description_of(plan.kind, entry_src), DESC_MAX),
        };
        let vis = match c.visibility.as_deref().filter(|v| !v.is_empty()) {
            Some(v) if !valid_visibility(v) => return Err(fail!(400, "bad_visibility", "可见性必须是 private、unlisted 或 public")),
            Some(v) => v.to_string(),
            None => art.map(|a| a.visibility.clone()).unwrap_or(st.default_visibility.clone()),
        };
        let mut res = Published {
            title: title.clone(),
            visibility: vis.clone(),
            entry: plan.entry.clone(),
            kind: plan.kind.into(),
            files: plan.set.len(),
            size: total,
            ..Default::default()
        };

        // 内容和入口都没变：只更新元数据
        if let Some(a) = art.filter(|a| files::same(&cur, &plan.set) && plan.entry == a.entry) {
            if title != a.title || desc != a.description || vis != a.visibility {
                self.set_meta(&a.id, Some(&title), Some(&desc), Some(&vis), None)?;
                self.audit(&Actor::from(who), "artifact.meta", &a.id, "");
                self.edge_changed(&a.id);
            }
            res.warnings = plan.warnings;
            return Ok(self.finish(res, &a.id, a.current_version, false, true));
        }

        let _gc = self.gc_lock.read().unwrap();
        let lock = self.owner_lock(owner.id);
        let _owner = lock.lock().unwrap();
        let id = match art {
            Some(a) => {
                let latest = self.find(&a.id)?;
                if latest.current_version != prev {
                    return Err(fail!(409, "conflict", "版本冲突：有另一个发布同时写入了这个 artifact，请重试。")
                        .with(json!({"current_version": latest.current_version})));
                }
                a.id.clone()
            }
            None => loop {
                let id = crate::tokens::random_string(10);
                if self.artifact(&id)?.is_none() {
                    break id;
                }
            },
        };
        let ver = prev + 1;

        // 写本版本的完整快照；失败时留下的文件由 GC 清理
        let mut written = vec![];
        for (p, e) in &plan.set {
            let k = key(&id, ver, p);
            self.blobs.put(&k, &self.content(e)?)?;
            written.push(k);
        }
        self.replicate(&written)?;
        let now = crate::now();
        let head = Artifact {
            id: id.clone(),
            owner_id: owner.id,
            owner_name: owner.name.clone(),
            title: title.clone(),
            description: desc.clone(),
            kind: plan.kind.into(),
            entry: plan.entry.clone(),
            visibility: vis,
            current_version: ver,
            size_bytes: total,
            created_at: art.map(|a| a.created_at).unwrap_or(now),
            updated_at: now,
            ..Default::default()
        };
        self.edge_write_version(&head, ver, &plan)?;

        let errors = lint::summary(&plan.warnings).0;
        let body = render::search_text(plan.kind, entry_src, usize::MAX);
        let source = if c.source.is_empty() { "publish" } else { c.source };
        self.db.tx(|t| {
            if art.is_none() {
                t.exec(
                    "INSERT INTO artifacts(id,owner_id,title,description,kind,entry,visibility,current_version,size_bytes,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                    p![&id, owner.id, &title, &desc, plan.kind, &plan.entry, &head.visibility, prev, 0, now, now],
                )?;
            }
            t.exec(
                "INSERT INTO versions(artifact_id,number,message,source,entry,author_user_id,author_key_id,total_size,file_count,warnings,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                p![&id, ver, truncate(&c.message, MESSAGE_MAX), source, &plan.entry, who.user.id, who.key_id(), total, plan.set.len(), errors, now],
            )?;
            for e in plan.set.values() {
                let f = &e.meta;
                t.exec("INSERT INTO version_files(artifact_id,version,path,sha256,size,mime) VALUES(?,?,?,?,?,?)", p![&id, ver, &f.path, &f.sha256, f.size, &f.mime])?;
                t.exec("INSERT OR IGNORE INTO blobs(sha256,size,created_at) VALUES(?,?,?)", p![&f.sha256, f.size, now])?;
            }
            let n = t.exec(
                "UPDATE artifacts SET title=?,description=?,kind=?,entry=?,visibility=?,current_version=?,size_bytes=?,updated_at=? WHERE id=? AND current_version=?",
                p![&title, &desc, plan.kind, &plan.entry, &head.visibility, ver, total, now, &id, prev],
            )?;
            if n != 1 {
                return Err(fail!(409, "conflict", "版本冲突：有另一个发布同时写入了这个 artifact，请重试。"));
            }
            t.exec("DELETE FROM artifacts_fts WHERE id=?", p![&id])?;
            t.exec("INSERT INTO artifacts_fts(id,title,description,body) VALUES(?,?,?,?)", p![&id, &title, &desc, &body])?;
            if st.max_versions > 0 {
                t.exec(
                    "DELETE FROM versions WHERE artifact_id=? AND number NOT IN (SELECT number FROM versions WHERE artifact_id=? ORDER BY number DESC LIMIT ?)",
                    p![&id, &id, st.max_versions],
                )?;
            }
            Ok(())
        })?;
        let action = match (art, source) {
            (None, _) => "artifact.create",
            (_, "edit") => "artifact.edit",
            (_, "restore") => "artifact.restore",
            _ => "artifact.publish",
        };
        self.audit(&Actor::from(who), action, &id, &format!("v{ver} {} 个文件 {}", plan.set.len(), format_bytes(total)));
        self.edge_changed(&id);
        res.warnings = plan.warnings;
        Ok(self.finish(res, &id, ver, art.is_none(), false))
    }

    fn finish(&self, mut r: Published, id: &str, ver: i64, created: bool, unchanged: bool) -> Published {
        r.id = id.into();
        r.version = ver;
        r.url = self.view_url(id);
        r.raw_url = format!("{}/raw", r.url);
        (r.created, r.unchanged) = (created, unchanged);
        r
    }

    /// 存储配额（同一用户内按内容去重）和磁盘余量。
    fn check_storage(&self, owner: &User, set: &FileSet, q: &Quota) -> Result<()> {
        let owned: HashSet<String> = self
            .db
            .rows::<(String,)>("SELECT DISTINCT vf.sha256 FROM version_files vf JOIN artifacts a ON a.id=vf.artifact_id WHERE a.owner_id=?", &p![owner.id])?
            .into_iter()
            .map(|r| r.0)
            .collect();
        let mut seen = HashSet::new();
        let added: i64 = set.values().filter(|e| !owned.contains(&e.meta.sha256) && seen.insert(&e.meta.sha256)).map(|e| e.meta.size).sum();
        if added == 0 {
            return Ok(());
        }
        let used = self.user_storage(owner.id)?;
        if used + added > q.storage_bytes {
            return Err(fail!(413, "quota_storage", "存储空间不足：已用 {}，本次新增 {}，上限 {}。清理回收站或旧 artifact 后重试。",
                format_bytes(used), format_bytes(added), format_bytes(q.storage_bytes)));
        }
        if crate::free_disk_mb(&self.cfg.data_dir) < self.cfg.min_free_disk_mb {
            return Err(fail!(507, "disk_full", "服务器磁盘剩余空间不足，暂停写入。请联系管理员。"));
        }
        Ok(())
    }

    // ---------- 局部编辑与回滚 ----------

    /// 按原文替换：每处原文必须在当时的内容里恰好出现一次，全部成功才生成新版本。
    pub fn edit(&self, who: &Principal, art: &Artifact, base: Option<i64>, edits: Vec<EditOp>, message: String) -> Result<Published> {
        if edits.is_empty() {
            return Err(fail!(400, "empty", "没有编辑内容"));
        }
        if base.is_some_and(|b| b != art.current_version) {
            return Err(fail!(409, "conflict", "版本冲突：你基于 v{} 修改，但服务端当前是 v{}。", base.unwrap(), art.current_version)
                .with(json!({"current_version": art.current_version})));
        }
        let mut contents: BTreeMap<String, String> = BTreeMap::new();
        for (i, e) in edits.iter().enumerate() {
            let p = files::clean_path(if e.path.is_empty() { &art.entry } else { &e.path }).map_err(|m| Error::new(400, "bad_path", m))?;
            if !contents.contains_key(&p) {
                let f = self.version_file(&art.id, art.current_version, &p)?.ok_or_else(|| fail!(404, "not_found", "当前版本里没有文件 {p}"))?;
                if !files::is_text(&f.mime) {
                    return Err(fail!(400, "not_text", "文件 {p} 不是文本，不能局部编辑"));
                }
                let b = self.read_file(&art.id, art.current_version, &p)?;
                contents.insert(p.clone(), String::from_utf8_lossy(&b).into_owned());
            }
            let text = contents.get_mut(&p).unwrap();
            let failed = |msg: String| Error::new(422, "edit_failed", format!("{p}：{msg}")).with(json!({"index": i}));
            if e.old_str.is_empty() {
                return Err(failed(format!("第 {} 处编辑的 old_str 为空", i + 1)));
            }
            match text.matches(&e.old_str).count() {
                0 => return Err(failed(format!("第 {} 处编辑没有找到 old_str（需逐字一致，包括空格和换行）", i + 1))),
                1 => *text = text.replacen(&e.old_str, &e.new_str, 1),
                n => return Err(failed(format!("第 {} 处编辑的 old_str 出现了 {n} 次，请多带一些上下文让它唯一", i + 1))),
            }
        }
        let change = Change {
            files: contents.into_iter().map(|(p, s)| (p, Some(Bytes::from(s)))).collect(),
            message,
            source: "edit",
            base_version: Some(base.unwrap_or(art.current_version)),
            ..Default::default()
        };
        self.commit(who, Some(art), change)
    }

    /// 用旧版本的内容生成一个新版本，历史保持不变。
    pub fn restore(&self, who: &Principal, art: &Artifact, version: i64) -> Result<Published> {
        let v = self.version(&art.id, version)?.ok_or_else(|| fail!(404, "not_found", "版本 v{version} 不存在（可能已按保留策略清理）"))?;
        let change = Change {
            keep: files::inherited(&art.id, v.number, self.version_files(&art.id, v.number)?),
            replace: true,
            entry: Some(v.entry),
            message: format!("恢复到 v{version}"),
            source: "restore",
            base_version: Some(art.current_version),
            ..Default::default()
        };
        self.commit(who, Some(art), change)
    }

    // ---------- 元数据与回收站 ----------

    fn set_meta(&self, id: &str, title: Option<&str>, desc: Option<&str>, vis: Option<&str>, owner: Option<i64>) -> Result<()> {
        let mut sets = vec![];
        let mut args = vec![];
        for (col, v) in [("title", title.map(Into::into)), ("description", desc.map(Into::into)), ("visibility", vis.map(Into::into)), ("owner_id", owner.map(Into::into))] {
            if let Some(v) = v {
                sets.push(format!("{col}=?"));
                args.push(v);
            }
        }
        if sets.is_empty() {
            return Ok(());
        }
        sets.push("updated_at=?".into());
        args.extend(p![crate::now(), id]);
        self.db.tx(|t| {
            t.exec(&format!("UPDATE artifacts SET {} WHERE id=?", sets.join(",")), args.clone())?;
            if title.is_some() || desc.is_some() {
                t.exec(
                    "UPDATE artifacts_fts SET title=(SELECT title FROM artifacts WHERE id=?), description=(SELECT description FROM artifacts WHERE id=?) WHERE id=?",
                    p![id, id, id],
                )?;
            }
            Ok(())
        })
    }

    pub fn update_meta(&self, who: &Principal, art: &Artifact, m: MetaPatch) -> Result<Artifact> {
        if m.visibility.as_deref().is_some_and(|v| !valid_visibility(v)) {
            return Err(fail!(400, "bad_visibility", "可见性必须是 private、unlisted 或 public"));
        }
        if let Some(o) = m.owner_id {
            if !who.user.is_admin() {
                return Err(fail!(403, "forbidden", "只有管理员可以转移所有者"));
            }
            if self.user(o)?.is_none() {
                return Err(fail!(400, "bad_owner", "目标用户不存在"));
            }
        }
        let title = m.title.map(|t| truncate(t.trim(), TITLE_MAX));
        let desc = m.description.map(|d| truncate(d.trim(), DESC_MAX));
        self.set_meta(&art.id, title.as_deref(), desc.as_deref(), m.visibility.as_deref(), m.owner_id)?;
        let mut detail = vec![];
        if let Some(v) = m.visibility.as_ref().filter(|v| **v != art.visibility) {
            detail.push(format!("可见性 {} → {v}", art.visibility));
        }
        if let Some(o) = m.owner_id.filter(|o| *o != art.owner_id) {
            detail.push(format!("所有者 {} → {o}", art.owner_id));
        }
        let retitled = title.as_ref().is_some_and(|t| *t != art.title);
        if retitled {
            detail.push("标题".into());
        }
        self.audit(&Actor::from(who), "artifact.meta", &art.id, &detail.join("；"));
        self.edge_changed(&art.id);
        let new = self.find(&art.id)?;
        if retitled {
            self.edge_rerender(&new);
        }
        Ok(new)
    }

    /// 移入回收站。
    pub fn trash(&self, who: &Actor, art: &Artifact) -> Result<()> {
        if art.trashed() {
            return Ok(());
        }
        self.db.exec("UPDATE artifacts SET deleted_at=? WHERE id=? AND deleted_at IS NULL", p![crate::now(), &art.id])?;
        self.audit(who, "artifact.delete", &art.id, &art.title);
        self.edge_changed(&art.id);
        Ok(())
    }

    pub fn untrash(&self, who: &Actor, art: &Artifact) -> Result<()> {
        if !art.trashed() {
            return Ok(());
        }
        let owner = self.user(art.owner_id)?.ok_or_else(|| Error::internal("所有者不存在"))?;
        if self.count_artifacts(art.owner_id)? >= owner.quota(&self.settings()).artifacts {
            return Err(fail!(403, "quota_artifacts", "所有者的 artifact 数量已达上限，无法恢复"));
        }
        self.db.exec("UPDATE artifacts SET deleted_at=NULL, updated_at=? WHERE id=?", p![crate::now(), &art.id])?;
        self.audit(who, "artifact.undelete", &art.id, &art.title);
        self.edge_changed(&art.id);
        Ok(())
    }

    /// 彻底删除回收站里的 artifact。
    pub fn purge(&self, who: &Actor, art: &Artifact) -> Result<()> {
        if !art.trashed() {
            return Err(fail!(400, "not_deleted", "只能彻底删除回收站里的 artifact，请先删除"));
        }
        self.purge_rows(&art.id)?;
        self.audit(who, "artifact.purge", &art.id, &art.title);
        Ok(())
    }

    /// 删除 artifact 的全部记录（文件留给 GC，运行数据定期清理）。
    pub fn purge_rows(&self, id: &str) -> Result<()> {
        self.db.tx(|t| {
            for table in ["artifacts_fts", "version_files", "versions", "participants", "invites"] {
                let col = if table == "artifacts_fts" { "id" } else { "artifact_id" };
                t.exec(&format!("DELETE FROM {table} WHERE {col}=?"), p![id])?;
            }
            t.exec("DELETE FROM artifacts WHERE id=?", p![id])
        })?;
        self.edge_changed(id);
        Ok(())
    }

    // ---------- 清理 ----------

    /// 清理过期回收站和没有任何版本引用的文件，返回删除的文件数和释放的字节数。
    pub fn gc(&self, writer: bool) -> Result<(usize, i64)> {
        if writer {
            let days = self.settings().trash_days;
            if days > 0 {
                let ids: Vec<(String,)> =
                    self.db.rows("SELECT id FROM artifacts WHERE deleted_at IS NOT NULL AND deleted_at < ?", &p![crate::now() - days * 86400])?;
                for (id,) in ids {
                    if self.purge_rows(&id).is_ok() {
                        self.audit(&Actor::default(), "artifact.purge", &id, "回收站到期自动清理");
                    }
                }
            }
        }
        if self.blobs.shared() && !writer {
            return Ok((0, 0));
        }
        let _gc = self.gc_lock.write().unwrap();
        let live: HashSet<String> = self
            .db
            .rows::<(String, i64, String)>("SELECT artifact_id,version,path FROM version_files", &[])?
            .into_iter()
            .map(|(a, v, p)| key(&a, v, &p))
            .collect();
        let (mut n, freed) = (0, 0);
        for k in self.blobs.list("")? {
            if !crate::blobs::is_file_key(&k) || live.contains(&k) || self.blobs.age(&k).is_some_and(|a| a < self.gc_min_age) {
                continue;
            }
            if self.blobs.delete(&k).is_ok() {
                n += 1;
            }
        }
        if writer {
            self.db.exec("DELETE FROM blobs WHERE NOT EXISTS (SELECT 1 FROM version_files vf WHERE vf.sha256=blobs.sha256)", vec![])?;
        }
        Ok((n, freed))
    }

    pub fn spawn_gc(&self) {
        if let Some(app) = self.me.upgrade() {
            std::thread::spawn(move || {
                let _ = app.gc(app.is_writer());
            });
        }
    }

    // ---------- 内容分发 ----------

    /// 写一个版本的清单和渲染结果。在元数据提交前调用：此时还没有指针指向这个版本。
    fn edge_write_version(&self, art: &Artifact, ver: i64, plan: &Plan) -> Result<()> {
        if !self.blobs.shared() {
            return Ok(());
        }
        let mut files = serde_json::Map::new();
        for (p, e) in &plan.set {
            let mut f = json!({"mime": e.meta.mime, "sha256": e.meta.sha256});
            if let Some(out) = self.rendered(art, p, || match plan.texts.get(p) {
                Some(t) => Ok(Bytes::from(t.clone())),
                None => self.content(e),
            })? {
                self.blobs.put_edge(&format!("_r/{}/v{ver}/{p}", art.id), &out, "text/html; charset=utf-8")?;
                f["rendered"] = true.into();
            }
            files.insert(p.clone(), f);
        }
        let m = json!({"entry": plan.entry, "files": files});
        self.blobs.put_edge(&format!("_m/{}/v{ver}.json", art.id), m.to_string().as_bytes(), "application/json")
    }

    /// 直接查看时需要渲染的文件（HTML 补骨架、Markdown 转页面）的渲染结果。
    pub fn rendered(&self, art: &Artifact, path: &str, src: impl FnOnce() -> Result<Bytes>) -> Result<Option<Vec<u8>>> {
        Ok(match files::ext(path).as_str() {
            "html" | "htm" => Some(render::wrap_html(&src()?)),
            "md" | "markdown" => Some(crate::pages::markdown_page(self, art, &String::from_utf8_lossy(&src()?)).map_err(Error::internal)?.into_bytes()),
            _ => None,
        })
    }

    /// 按数据库的最新状态写访问控制信息；artifact 已彻底删除时删除它的全部分发对象。
    pub fn edge_changed(&self, id: &str) {
        if !self.blobs.shared() {
            return;
        }
        let r = (|| -> Result<()> {
            match self.artifact(id)? {
                Some(a) => {
                    let m = json!({"visibility": a.visibility, "current": a.current_version, "deleted": a.trashed()});
                    self.blobs.put_edge(&format!("_m/{id}.json"), m.to_string().as_bytes(), "application/json")
                }
                None => {
                    self.blobs.delete(&format!("_m/{id}.json"))?;
                    self.blobs.delete_edge_prefix(&format!("_m/{id}/"))?;
                    self.blobs.delete_edge_prefix(&format!("_r/{id}/"))
                }
            }
        })();
        if let Err(e) = r {
            eprintln!("写入内容分发信息失败 {id}: {e}");
        }
    }

    pub fn edge_settings_changed(&self) {
        let st = self.settings();
        let b = json!({"cdn_allowlist": st.cdn_allowlist, "public_url": self.cfg.public_url});
        if let Err(e) = self.blobs.put_edge("_m/_settings.json", b.to_string().as_bytes(), "application/json") {
            eprintln!("写入内容分发设置失败: {e}");
        }
    }

    /// 标题变化后重新渲染当前版本（Markdown 页面里显示标题）。
    fn edge_rerender(&self, art: &Artifact) {
        if !self.blobs.shared() {
            return;
        }
        let r = (|| -> Result<()> {
            let set = files::inherited(&art.id, art.current_version, self.version_files(&art.id, art.current_version)?);
            let plan = Plan { set, entry: art.entry.clone(), kind: "html", texts: BTreeMap::new(), warnings: vec![] };
            self.edge_write_version(art, art.current_version, &plan)
        })();
        if let Err(e) = r {
            eprintln!("重新渲染失败 {}: {e}", art.id);
        }
    }

    /// 重写全部访问控制信息；`full` 时补齐每个版本的清单和渲染结果。
    pub fn edge_resync(&self, full: bool) -> Result<usize> {
        if !self.blobs.shared() {
            return Err(bad_request("没有配置 R2，不需要内容分发"));
        }
        self.edge_settings_changed();
        let ids: Vec<(String,)> = self.db.rows("SELECT id FROM artifacts ORDER BY id", &[])?;
        for (id,) in &ids {
            if full {
                let art = self.find(id)?;
                for v in self.versions(id)? {
                    let set = files::inherited(id, v.number, self.version_files(id, v.number)?);
                    let plan = Plan { set, entry: v.entry, kind: "html", texts: BTreeMap::new(), warnings: vec![] };
                    self.edge_write_version(&art, v.number, &plan)?;
                }
            }
            self.edge_changed(id);
        }
        Ok(ids.len())
    }
}

#[derive(serde::Deserialize, Default, Clone)]
#[serde(default)]
pub struct EditOp {
    pub path: String,
    pub old_str: String,
    pub new_str: String,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct MetaPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub visibility: Option<String>,
    pub owner_id: Option<i64>,
}

/// artifact 对 API 的形式。
pub fn artifact_json(app: &App, a: &Artifact) -> serde_json::Value {
    json!({
        "id": a.id, "title": a.title, "description": a.description, "kind": a.kind, "entry": a.entry,
        "visibility": a.visibility, "current_version": a.current_version, "views": a.views, "size": a.size_bytes,
        "owner": a.owner_name, "created_at": a.created_at, "updated_at": a.updated_at, "deleted": a.trashed(),
        "url": app.view_url(&a.id),
    })
}
