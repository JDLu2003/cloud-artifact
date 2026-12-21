//! agent 接口（API Key）和管理后台里与 artifact 有关的接口（登录会话）。两者共用同一套操作，只是身份来源不同。

use crate::access::{Op, Principal};
use crate::accounts::Actor;
use crate::artifacts::{EditOp, ListQuery, MetaPatch, artifact_json};
use crate::db::Read;
use crate::error::{Result, bad_request};
use crate::files::{Change, FileSet, format_bytes};
use crate::http::{Req, Resp, multipart};
use crate::model::Artifact;
use crate::{App, fail, p};
use base64::Engine;
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{Map, Value, json};

// ---------- 发布请求 ----------

#[derive(Deserialize, Default)]
#[serde(default)]
struct Meta {
    title: Option<String>,
    description: Option<String>,
    visibility: Option<String>,
    entry: Option<String>,
    message: String,
    base_version: Option<i64>,
    mode: String,
    files: Map<String, Value>,
}

/// JSON（files 的值为字符串、{content, encoding} 或 null）或 multipart（meta、file:<路径>、file、delete:<路径>）。
fn parse_publish(req: &Req) -> Result<(Meta, Vec<(String, Option<Bytes>)>)> {
    let mut files = vec![];
    let mut meta: Meta = Meta::default();
    if req.header("content-type").to_ascii_lowercase().starts_with("multipart/form-data") {
        for part in multipart(req)? {
            match part.name.as_str() {
                "meta" => meta = serde_json::from_slice(&part.data).map_err(|e| bad_request(format!("meta 不是合法的 JSON：{e}")))?,
                "file" if !part.filename.is_empty() => files.push((part.filename, Some(part.data))),
                n => {
                    if let Some(p) = n.strip_prefix("file:") {
                        files.push((p.to_string(), Some(part.data)));
                    } else if let Some(p) = n.strip_prefix("delete:") {
                        files.push((p.to_string(), None));
                    }
                }
            }
        }
    } else {
        meta = req.json()?;
    }
    for (p, v) in std::mem::take(&mut meta.files) {
        let content = match v {
            Value::Null => None,
            Value::String(s) => Some(Bytes::from(s)),
            Value::Object(o) => {
                let content = o.get("content").and_then(Value::as_str).unwrap_or("");
                match o.get("encoding").and_then(Value::as_str).unwrap_or("").to_lowercase().as_str() {
                    "" | "utf-8" | "utf8" | "text" => Some(Bytes::from(content.to_string())),
                    "base64" => Some(Bytes::from(
                        base64::engine::general_purpose::STANDARD.decode(content).map_err(|_| bad_request(format!("文件 {p} 的 base64 内容无效")))?,
                    )),
                    _ => return Err(bad_request(format!("文件 {p} 的 encoding 只能是 utf-8 或 base64"))),
                }
            }
            _ => return Err(bad_request(format!("文件 {p} 的值必须是字符串、对象或 null"))),
        };
        files.push((p, content));
    }
    Ok((meta, files))
}

fn change(m: Meta, files: Vec<(String, Option<Bytes>)>, replace: bool) -> Change {
    Change {
        files,
        replace,
        title: m.title,
        description: m.description,
        visibility: m.visibility,
        entry: m.entry,
        message: m.message,
        source: "publish",
        base_version: m.base_version,
        ..Default::default()
    }
}

fn allow_publish(app: &App, p: &Principal) -> Result<()> {
    let q = p.user.quota(&app.settings());
    app.limiter.allow(&format!("publish:{}", p.user.id), q.publish_per_min).map_err(|wait| {
        let mut e = fail!(429, "rate_limited", "发布过于频繁（每分钟上限 {} 次），请 {wait} 秒后再试", q.publish_per_min);
        e.retry_after = Some(wait);
        e
    })
}

fn version_arg(art: &Artifact, s: &str) -> Result<i64> {
    match s {
        "" | "latest" | "current" => Ok(art.current_version),
        _ => s.trim_start_matches('v').parse().ok().filter(|n| *n > 0).ok_or_else(|| bad_request(format!("版本号无效：{s}"))),
    }
}

/// 对比请求的起止版本：默认当前版本与上一版。
fn diff_range(art: &Artifact, req: &Req) -> Result<(i64, i64)> {
    let to = version_arg(art, req.q("to"))?;
    let from = if req.q("from").is_empty() { to - 1 } else { version_arg(art, req.q("from"))? };
    Ok((from, to))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RestoreBody {
    version: i64,
}

// ---------- agent 接口 ----------

pub fn libs() -> Resp {
    let files: Vec<String> =
        crate::pages::lib_files().into_iter().filter(|p| !p.contains("LICENSE") && !p.contains("fonts/")).map(|p| format!("/_lib/{p}")).collect();
    Resp::ok(json!({"files": files}))
}

/// 发布前检查：只检查请求里的文件，不保存。
pub fn check(app: &App, req: &Req) -> Result<Resp> {
    let (m, files) = parse_publish(req)?;
    let set = crate::files::apply(&FileSet::new(), &Change { files, replace: true, ..Default::default() })?;
    let entry = m.entry.filter(|e| !e.is_empty()).or_else(|| crate::files::guess_entry(set.keys())).unwrap_or_default();
    let (_, warnings) = app.inspect(&set, &entry, false)?;
    let (e, w, i) = crate::lint::summary(&warnings);
    Ok(Resp::ok(json!({"entry": entry, "warnings": warnings, "summary": {"error": e, "warn": w, "info": i}})))
}

pub fn rules(app: &App) -> Resp {
    Resp::ok(json!({"rules": app.lint().rules()}))
}

pub fn list(app: &App, req: &Req, p: &Principal) -> Result<Resp> {
    let q = ListQuery {
        owner: p.user.id,
        q: req.q("q").into(),
        limit: req.q("limit").parse().unwrap_or(0),
        offset: req.q("offset").parse().unwrap_or(0),
        deleted: req.q("deleted") == "1",
        ..Default::default()
    };
    let (items, total) = app.list_artifacts(&q)?;
    Ok(Resp::ok(json!({"items": items.iter().map(|a| artifact_json(app, a)).collect::<Vec<_>>(), "total": total})))
}

pub fn create(app: &App, req: &Req, p: &Principal) -> Result<Resp> {
    let (m, files) = parse_publish(req)?;
    allow_publish(app, p)?;
    let mut c = change(m, files, true);
    c.base_version = None;
    let r = app.commit(p, None, c)?;
    Ok(Resp::json(201, &serde_json::to_value(r)?))
}

pub fn update(app: &App, req: &Req, p: &Principal, id: &str) -> Result<Resp> {
    let (m, files) = parse_publish(req)?;
    allow_publish(app, p)?;
    let mode = m.mode.to_lowercase();
    if !["", "merge", "replace"].contains(&mode.as_str()) {
        return Err(bad_request("mode 只能是 merge 或 replace"));
    }
    let (art, _) = app.load(p, id, Op::Change)?;
    Ok(Resp::ok(serde_json::to_value(app.commit(p, Some(&art), change(m, files, mode == "replace"))?)?))
}

pub fn patch(app: &App, req: &Req, p: &Principal, id: &str) -> Result<Resp> {
    let mut m: MetaPatch = req.json()?;
    m.owner_id = None; // 转移所有者只能在后台操作
    let (art, _) = app.load(p, id, Op::Change)?;
    Ok(Resp::ok(artifact_json(app, &app.update_meta(p, &art, m)?)))
}

pub fn delete(app: &App, p: &Principal, id: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Change)?;
    app.trash(&Actor::from(p), &art)?;
    Ok(Resp::ok(json!({"ok": true, "message": "已移入回收站，可在管理后台恢复"})))
}

pub fn edits(app: &App, req: &Req, p: &Principal, id: &str) -> Result<Resp> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct B {
        base_version: Option<i64>,
        message: String,
        edits: Vec<EditOp>,
    }
    let b: B = req.json()?;
    allow_publish(app, p)?;
    let (art, _) = app.load(p, id, Op::Change)?;
    Ok(Resp::ok(serde_json::to_value(app.edit(p, &art, b.base_version, b.edits, b.message)?)?))
}

pub fn restore(app: &App, req: &Req, p: &Principal, id: &str) -> Result<Resp> {
    let b: RestoreBody = req.json()?;
    let (art, _) = app.load(p, id, Op::Change)?;
    Ok(Resp::ok(serde_json::to_value(app.restore(p, &art, b.version)?)?))
}

pub fn get(app: &App, p: &Principal, id: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Manage)?;
    let mut out = artifact_json(app, &art);
    out["files"] = serde_json::to_value(app.version_files(id, art.current_version)?)?;
    out["versions"] = serde_json::to_value(app.versions(id)?.into_iter().take(20).collect::<Vec<_>>())?;
    Ok(Resp::ok(out))
}

pub fn versions(app: &App, p: &Principal, id: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Manage)?;
    Ok(Resp::ok(json!({"current_version": art.current_version, "versions": app.versions(id)?})))
}

pub fn version(app: &App, p: &Principal, id: &str, n: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Manage)?;
    let n = version_arg(&art, n)?;
    let v = app.version(id, n)?.ok_or_else(|| fail!(404, "not_found", "版本 v{n} 不存在"))?;
    Ok(Resp::ok(json!({"version": v, "files": app.version_files(id, n)?})))
}

pub fn version_file(app: &App, p: &Principal, id: &str, n: &str, path: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Manage)?;
    let n = version_arg(&art, n)?;
    let f = app.version_file(id, n, path)?.ok_or_else(|| fail!(404, "not_found", "文件不存在"))?;
    Ok(Resp::new(200, &f.mime, app.read_file(id, n, path)?)
        .header("Cache-Control", "no-store")
        .header("Content-Disposition", "attachment")
        .header("X-Content-SHA256", f.sha256))
}

pub fn diff(app: &App, req: &Req, p: &Principal, id: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Manage)?;
    let (from, to) = diff_range(&art, req)?;
    if from < 1 {
        return Err(bad_request("没有更早的版本可以对比"));
    }
    let d = app.diff(id, from, to, false)?;
    if req.q("format") != "unified" {
        return Ok(Resp::ok(serde_json::to_value(d)?));
    }
    let mut b = format!("v{} → v{}：{} 个文件有变化，+{} −{} 行\n\n", d.from, d.to, d.changed, d.added, d.removed);
    for f in d.files.iter().filter(|f| f.status != "unchanged") {
        if f.binary {
            let st = match f.status {
                "added" => "新增",
                "removed" => "删除",
                _ => "修改",
            };
            b += &format!("二进制文件 {}：{st}（{} → {} 字节）\n\n", f.path, f.old_size, f.new_size);
        } else if f.too_big {
            b += &format!("文件 {} 过大，未逐行对比\n\n", f.path);
        } else {
            b += &f.unified;
            b += "\n";
        }
    }
    Ok(Resp::text(200, b))
}

// ---------- 管理后台 ----------

#[derive(serde::Serialize, Default)]
struct Recent {
    artifact_id: String,
    title: String,
    number: i64,
    source: String,
    message: String,
    author: String,
    warnings: i64,
    created_at: i64,
}
crate::row_struct!(Recent { artifact_id, title, number, source, message, author, warnings, created_at });

pub fn overview(app: &App, p: &Principal) -> Result<Resp> {
    let st = app.settings();
    let u = &p.user;
    let recent = |owner: i64| -> Result<Vec<Recent>> {
        app.db.rows(
            "SELECT v.artifact_id, a.title, v.number, v.source, v.message, COALESCE(u.name,''), v.warnings, v.created_at FROM versions v JOIN artifacts a ON a.id=v.artifact_id LEFT JOIN users u ON u.id=v.author_user_id WHERE a.deleted_at IS NULL AND (?=0 OR a.owner_id=?) ORDER BY v.created_at DESC, v.number DESC LIMIT 12",
            &p![owner, owner],
        )
    };
    let per_day = |owner: i64| -> Result<Vec<i64>> {
        let start = (crate::now() + 8 * 3600) / 86400 * 86400 - 8 * 3600 - 13 * 86400;
        let mut out = vec![0; 14];
        let rows: Vec<(i64, i64)> = app.db.rows(
            "SELECT (v.created_at - ?) / 86400, COUNT(*) FROM versions v JOIN artifacts a ON a.id=v.artifact_id WHERE (?=0 OR a.owner_id=?) AND v.created_at >= ? GROUP BY 1",
            &p![start, owner, owner, start],
        )?;
        for (d, n) in rows.into_iter().filter(|(d, _)| (0..14).contains(d)) {
            out[d as usize] = n;
        }
        Ok(out)
    };
    let mut out = json!({"me": {
        "quota": u.quota(&st), "storage_bytes": app.user_storage(u.id)?, "artifacts": app.count_artifacts(u.id)?, "publishes_14d": per_day(u.id)?,
    }});
    if !u.is_admin() {
        out["recent"] = serde_json::to_value(recent(u.id)?)?;
        return Ok(Resp::ok(out));
    }
    let n = |sql: &str| app.db.val::<i64>(sql, &[]);
    let users: Vec<(i64, String)> = app.db.rows("SELECT id, name FROM users ORDER BY id", &[])?;
    let mut tops = vec![];
    for (id, name) in users {
        let user = app.user(id)?.unwrap_or_default();
        tops.push(json!({"name": name, "storage_bytes": app.user_storage(id)?, "limit_bytes": user.quota(&st).storage_bytes, "artifacts": app.count_artifacts(id)?}));
    }
    tops.sort_by_key(|t| -t["storage_bytes"].as_i64().unwrap_or(0));
    tops.truncate(8);
    out["system"] = app.metrics.system(&app.cfg.data_dir);
    out["series"] = app.metrics.series().into();
    out["counts"] = json!({
        "users": n("SELECT COUNT(*) FROM users")?,
        "active_keys": app.db.val::<i64>("SELECT COUNT(*) FROM api_keys WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?)", &p![crate::now()])?,
        "artifacts": n("SELECT COUNT(*) FROM artifacts WHERE deleted_at IS NULL")?,
        "trashed": n("SELECT COUNT(*) FROM artifacts WHERE deleted_at IS NOT NULL")?,
        "versions": n("SELECT COUNT(*) FROM versions")?,
        "blobs": n("SELECT COUNT(*) FROM blobs")?,
        "blob_bytes": n("SELECT COALESCE(SUM(size),0) FROM blobs")?,
        "total_views": n("SELECT COALESCE(SUM(views),0) FROM artifacts WHERE deleted_at IS NULL")?,
        "publishes_today": app.db.val::<i64>("SELECT COUNT(*) FROM versions WHERE created_at >= ?", &p![crate::now() - 86400])?,
    });
    out["db_bytes"] = app.db.size().into();
    out["publishes_14d"] = per_day(0)?.into();
    out["recent"] = serde_json::to_value(recent(0)?)?;
    out["min_free_disk_mb"] = app.cfg.min_free_disk_mb.into();
    out["top_users"] = tops.into();
    Ok(Resp::ok(out))
}

pub fn admin_list(app: &App, req: &Req, p: &Principal) -> Result<Resp> {
    let q = ListQuery {
        owner: if p.user.is_admin() { req.q("owner").parse().unwrap_or(0) } else { p.user.id },
        q: req.q("q").into(),
        visibility: req.q("visibility").into(),
        kind: req.q("kind").into(),
        sort: req.q("sort").into(),
        deleted: req.q("deleted") == "1",
        limit: req.q("limit").parse().unwrap_or(0),
        offset: req.q("offset").parse().unwrap_or(0),
    };
    let (items, total) = app.list_artifacts(&q)?;
    Ok(Resp::ok(json!({"items": items, "total": total})))
}

pub fn admin_get(app: &App, p: &Principal, id: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Manage)?;
    let n = art.current_version;
    let preview = app.content_url(id, n, &app.signer().content_token(id, n, app.content_ttl()), "");
    Ok(Resp::ok(json!({
        "versions": app.versions(id)?, "files": app.version_files(id, n)?, "url": app.view_url(id), "preview": preview, "artifact": art,
    })))
}

pub fn admin_patch(app: &App, req: &Req, p: &Principal, id: &str) -> Result<Resp> {
    let m: MetaPatch = req.json()?;
    let (art, _) = app.load(p, id, Op::Change)?;
    Ok(Resp::ok(serde_json::to_value(app.update_meta(p, &art, m)?)?))
}

/// 回收站操作：移入、恢复、彻底删除。
pub fn admin_trash(app: &App, p: &Principal, id: &str, action: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Manage)?;
    let who = Actor::from(p);
    match action {
        "delete" => app.trash(&who, &art)?,
        "undelete" => app.untrash(&who, &art)?,
        _ => app.purge(&who, &art)?,
    }
    Ok(Resp::ok(json!({"ok": true})))
}

pub fn admin_diff(app: &App, req: &Req, p: &Principal, id: &str) -> Result<Resp> {
    let (art, _) = app.load(p, id, Op::Manage)?;
    let (from, to) = diff_range(&art, req)?;
    Ok(Resp::ok(serde_json::to_value(app.diff(id, from, to, true)?)?))
}

pub fn gc(app: &App, p: &Principal) -> Result<Resp> {
    let (n, freed) = app.gc(true)?;
    app.audit(&Actor::from(p), "gc", "", &format!("删除 {n} 个文件，释放 {}", format_bytes(freed)));
    Ok(Resp::ok(json!({"deleted": n, "freed_bytes": freed})))
}
