//! 账号：用户、API Key、登录会话、单点登录、全局设置和审计日志，以及管理它们的后台接口。

use crate::access::{Channel, Principal, SESSION_COOKIE};
use crate::db::Read;
use crate::error::{Error, Result, bad_request, not_found};
use crate::http::{Req, Resp, cookie};
use crate::model::*;
use crate::tokens::*;
use crate::{App, fail, p};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

/// 审计记录里的“谁”。
#[derive(Clone, Default)]
pub struct Actor {
    pub user_id: Option<i64>,
    pub key_id: Option<i64>,
    pub ip: String,
}

impl From<&Principal> for Actor {
    fn from(p: &Principal) -> Actor {
        Actor { user_id: Some(p.user.id), key_id: p.key_id(), ip: p.ip.clone() }
    }
}

pub fn valid_user_name(n: &str) -> bool {
    (2..=32).contains(&n.len()) && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl App {
    // ---------- 读取 ----------

    fn with_flags(mut u: User) -> User {
        u.has_password = !u.password_hash.is_empty();
        u
    }

    pub fn user(&self, id: i64) -> Result<Option<User>> {
        Ok(self.db.row(&format!("SELECT {USER_COLS} FROM users WHERE id=?"), &p![id])?.map(Self::with_flags))
    }

    pub fn user_by_name(&self, name: &str) -> Result<Option<User>> {
        Ok(self.db.row(&format!("SELECT {USER_COLS} FROM users WHERE name=?"), &p![name.trim()])?.map(Self::with_flags))
    }

    /// 当前设置；数据库每执行一个批次后重新读取。
    pub fn settings(&self) -> Settings {
        let generation = self.db.generation.load(Ordering::SeqCst);
        let mut cache = self.settings_cache.lock().unwrap();
        if let Some((g, st)) = &*cache {
            if *g == generation {
                return st.clone();
            }
        }
        let st = self.db.kv("settings").ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        *cache = Some((generation, st));
        cache.as_ref().unwrap().1.clone()
    }

    pub fn audit(&self, who: &Actor, action: &str, target: &str, detail: &str) {
        let r = self.db.exec(
            "INSERT INTO audit_log(ts,user_id,key_id,ip,action,target,detail) VALUES(?,?,?,?,?,?,?)",
            p![crate::now(), who.user_id, who.key_id, &who.ip, action, target, detail],
        );
        if let Err(e) = r {
            eprintln!("写审计日志失败: {e}");
        }
    }

    pub fn user_storage(&self, uid: i64) -> Result<i64> {
        self.db.val(
            "SELECT COALESCE(SUM(size),0) FROM (SELECT DISTINCT vf.sha256, vf.size FROM version_files vf JOIN artifacts a ON a.id = vf.artifact_id WHERE a.owner_id=?)",
            &p![uid],
        )
    }

    pub fn count_artifacts(&self, uid: i64) -> Result<i64> {
        self.db.val("SELECT COUNT(*) FROM artifacts WHERE owner_id=? AND deleted_at IS NULL", &p![uid])
    }

    fn count_admins(&self) -> Result<i64> {
        self.db.val("SELECT COUNT(*) FROM users WHERE role='admin' AND disabled=0", &[])
    }

    // ---------- 写入 ----------

    pub fn create_user(&self, name: &str, display: &str, password: &str, role: &str, note: &str) -> Result<User> {
        if !valid_user_name(name) {
            return Err(bad_request("用户名需 2–32 位，只能包含字母、数字、- _ ."));
        }
        if role != "user" && role != "admin" {
            return Err(bad_request("角色必须是 user 或 admin"));
        }
        let hash = if password.is_empty() { String::new() } else { hash_password(password).map_err(bad_request)? };
        if self.user_by_name(name)?.is_some() {
            return Err(bad_request(format!("用户名 {name} 已存在")));
        }
        let r = self.db.exec(
            "INSERT INTO users(name,display_name,password_hash,role,note,created_at) VALUES(?,?,?,?,?,?)",
            p![name, display.trim(), hash, role, note, crate::now()],
        )?;
        self.user(r.last_id)?.ok_or_else(|| Error::internal("新用户不存在"))
    }

    pub fn set_password(&self, uid: i64, pw: &str) -> Result<()> {
        let h = hash_password(pw).map_err(bad_request)?;
        self.db.tx(|t| {
            t.exec("UPDATE users SET password_hash=? WHERE id=?", p![h, uid])?;
            t.exec("DELETE FROM sessions WHERE user_id=?", p![uid])
        })?;
        Ok(())
    }

    /// 签发 API Key，返回明文和记录。
    pub fn issue_key(&self, uid: i64, name: &str, expires_days: i64) -> Result<(String, Key)> {
        let (plain, prefix, hash) = new_api_key();
        let exp = (expires_days > 0).then(|| crate::now() + expires_days * 86400);
        let r = self.db.exec(
            "INSERT INTO api_keys(user_id,name,prefix,hash,created_at,expires_at) VALUES(?,?,?,?,?,?)",
            p![uid, name, prefix, hash, crate::now(), exp],
        )?;
        let k = self.db.row(&format!("{KEY_SELECT} WHERE k.id=?"), &p![r.last_id])?.ok_or_else(|| Error::internal("新 Key 不存在"))?;
        Ok((plain, k))
    }

    pub fn list_keys(&self, uid: i64) -> Result<Vec<Key>> {
        let (w, a) = if uid > 0 { (" WHERE k.user_id=?", p![uid]) } else { ("", vec![]) };
        self.db.rows(&format!("{KEY_SELECT}{w} ORDER BY k.revoked_at IS NOT NULL, k.id DESC"), &a)
    }

    pub fn revoke_key(&self, id: i64) -> Result<()> {
        self.db.exec("UPDATE api_keys SET revoked_at=? WHERE id=? AND revoked_at IS NULL", p![crate::now(), id])?;
        Ok(())
    }

    /// 新建登录会话：返回会话令牌和要写的 cookie。
    fn new_session(&self, req: &Req, uid: i64) -> Result<(String, String)> {
        let tok = new_session_token();
        let ttl = self.settings().session_days * 86400;
        self.db.exec(
            "INSERT INTO sessions(hash,user_id,created_at,expires_at,ip,ua) VALUES(?,?,?,?,?,?)",
            p![hash_token(&tok), uid, crate::now(), crate::now() + ttl, self.client_ip(req), req.header("user-agent")],
        )?;
        let c = cookie(SESSION_COOKIE, &tok, ttl, self.is_https(req));
        Ok((tok, c))
    }

    fn start_session(&self, req: &Req, u: &User, ip: &str, detail: &str) -> Result<Resp> {
        let (tok, c) = self.new_session(req, u.id)?;
        self.audit(&Actor { user_id: Some(u.id), key_id: None, ip: ip.into() }, "login", &u.name, detail);
        Ok(Resp::ok(json!({"user": u.public(), "csrf": self.signer().csrf(&tok)})).header("Set-Cookie", c))
    }

    /// 登录类请求的共同检查：失败次数和请求来源。
    fn login_gate(&self, req: &Req) -> Result<String> {
        let ip = self.client_ip(req);
        if self.limiter.blocked(&format!("login:{ip}"), self.settings().login_per_min) {
            let mut e = fail!(429, "rate_limited", "登录失败次数过多，请几分钟后再试");
            e.retry_after = Some(60);
            return Err(e);
        }
        if !self.same_origin(req) {
            return Err(fail!(403, "bad_origin", "请求来源不被允许"));
        }
        Ok(ip)
    }

    fn login_failed(&self, ip: &str, target: &str, detail: &str) {
        let _ = self.limiter.allow(&format!("login:{ip}"), self.settings().login_per_min);
        self.audit(&Actor { ip: ip.into(), ..Default::default() }, "login.fail", target, detail);
    }

    /// 后台的“我”：用量与配额。
    fn usage(&self, u: &User) -> Result<Value> {
        Ok(json!({"storage_bytes": self.user_storage(u.id)?, "artifacts": self.count_artifacts(u.id)?}))
    }
}

// ---------- 后台接口 ----------

#[derive(Deserialize, Default)]
#[serde(default)]
struct Login {
    username: String,
    password: String,
    ticket: String,
}

pub fn login(app: &App, req: &Req) -> Result<Resp> {
    let ip = app.login_gate(req)?;
    let b: Login = req.json()?;
    let u = app.user_by_name(&b.username)?;
    let ok = check_password(u.as_ref().map(|u| u.password_hash.as_str()).unwrap_or(""), &b.password);
    match u {
        Some(u) if ok && !u.disabled => app.start_session(req, &u, &ip, ""),
        _ => {
            app.login_failed(&ip, &b.username, "");
            Err(fail!(401, "bad_credentials", "用户名或密码不正确"))
        }
    }
}

/// 用 VPS 管理器签发的一次性凭据登录为管理员。
pub fn sso(app: &App, req: &Req) -> Result<Resp> {
    let Some(key) = app.cfg.panel_sso_key else {
        return Err(not_found("没有配置 VPS 管理器单点登录"));
    };
    let ip = app.login_gate(req)?;
    let b: Login = req.json()?;
    let fail = |detail: &str| {
        app.login_failed(&ip, &app.cfg.admin_user, &format!("VPS 管理器单点登录：{detail}"));
        Err(fail!(401, "bad_ticket", "单点登录凭据无效或已过期"))
    };
    let Some(t) = verify_panel_ticket(&key, &b.ticket, &app.cfg.public_url) else { return fail("凭据无效") };
    let fresh = app.db.exec("INSERT OR IGNORE INTO used_nonces(id,expires_at) VALUES(?,?)", p![format!("panel:{}", t.jti), t.expires() + 60])?;
    if fresh.rows == 0 {
        return fail("凭据已用过");
    }
    match app.user_by_name(&app.cfg.admin_user)? {
        Some(u) if !u.disabled && u.is_admin() => app.start_session(req, &u, &ip, "VPS 管理器单点登录"),
        _ => fail("管理员账号不存在或不可用"),
    }
}

pub fn logout(app: &App, req: &Req) -> Result<Resp> {
    if let Some(tok) = req.cookie(SESSION_COOKIE) {
        app.db.exec("DELETE FROM sessions WHERE hash=?", p![hash_token(tok)])?;
    }
    Ok(Resp::ok(json!({"ok": true})).header("Set-Cookie", cookie(SESSION_COOKIE, "", 0, false)))
}

pub fn me(app: &App, req: &Req) -> Result<Resp> {
    let panel_sso = app.cfg.panel_sso_key.is_some();
    let Ok(p) = app.session_principal(req) else {
        return Ok(Resp::ok(json!({"user": null, "panel_sso": panel_sso})));
    };
    let Channel::Session(tok) = &p.channel else { unreachable!() };
    let u = &p.user;
    Ok(Resp::ok(json!({
        "user": u.public(), "csrf": app.signer().csrf(tok), "server": app.cfg.public_url, "version": crate::VERSION,
        "allow_self_keys": app.settings().allow_self_keys || u.is_admin(), "has_password": u.has_password,
        "panel_sso": panel_sso, "skill_url": crate::skill::page_url(),
    })))
}

/// API Key 的“我”：身份、配额、用量和服务端信息。
pub fn api_me(app: &App, p: &Principal) -> Result<Resp> {
    let st = app.settings();
    let u = &p.user;
    Ok(Resp::ok(json!({
        "user": u.public(), "quota": u.quota(&st), "usage": app.usage(u)?, "server": app.cfg.public_url,
        "server_version": crate::VERSION, "skill_version": app.skill.version, "default_visibility": st.default_visibility,
        "cdn_allowlist": st.cdn_allowlist,
    })))
}

pub fn keys(app: &App, req: &Req, p: &Principal) -> Result<Resp> {
    let uid = if p.user.is_admin() { req.q("user").parse().unwrap_or(0) } else { p.user.id };
    Ok(Resp::ok(json!({"items": app.list_keys(uid)?})))
}

pub fn key_create(app: &App, req: &Req, p: &Principal) -> Result<Resp> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct B {
        user_id: i64,
        name: String,
        expires_days: i64,
    }
    let b: B = req.json()?;
    let uid = if b.user_id == 0 { p.user.id } else { b.user_id };
    if uid != p.user.id && !p.user.is_admin() {
        return Err(fail!(403, "forbidden", "只能为自己签发密钥"));
    }
    if !p.user.is_admin() && !app.settings().allow_self_keys {
        return Err(fail!(403, "forbidden", "管理员关闭了自助签发密钥，请联系管理员"));
    }
    let u = app.user(uid)?.ok_or_else(|| not_found("用户不存在"))?;
    let name = match b.name.trim() {
        "" => "agent".to_string(),
        n => truncate(n, 60),
    };
    let (plain, k) = app.issue_key(u.id, &name, b.expires_days)?;
    app.audit(&Actor::from(p).without_key(), "key.issue", &u.name, &format!("{}（{name}）", k.prefix));
    let prompt = crate::skill::prompt(&app.cfg.public_url, &plain, &u.name);
    Ok(Resp::json(201, &json!({"key": plain, "info": k, "prompt": prompt})))
}

pub fn key_revoke(app: &App, id: &str, p: &Principal) -> Result<Resp> {
    let id: i64 = id.parse().unwrap_or(0);
    let k: Option<Key> = app.db.row(&format!("{KEY_SELECT} WHERE k.id=?"), &p![id])?;
    let k = k.filter(|k| k.user_id == p.user.id || p.user.is_admin()).ok_or_else(|| not_found("密钥不存在"))?;
    app.revoke_key(id)?;
    app.audit(&Actor::from(p), "key.revoke", &k.user_name, &k.prefix);
    Ok(Resp::ok(json!({"ok": true})))
}

pub fn prompt_template(app: &App, p: &Principal) -> Result<Resp> {
    Ok(Resp::ok(json!({"prompt": crate::skill::prompt(&app.cfg.public_url, "", &p.user.name)})))
}

pub fn change_password(app: &App, req: &Req, p: &Principal) -> Result<Resp> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct B {
        old: String,
        new: String,
    }
    let b: B = req.json()?;
    if p.user.has_password && !check_password(&p.user.password_hash, &b.old) {
        return Err(fail!(400, "bad_password", "原密码不正确"));
    }
    app.set_password(p.user.id, &b.new)?;
    app.audit(&Actor::from(p), "user.password", &p.user.name, "");
    let (tok, c) = app.new_session(req, p.user.id)?;
    Ok(Resp::ok(json!({"ok": true, "csrf": app.signer().csrf(&tok)})).header("Set-Cookie", c))
}

// ---------- 用户（管理员） ----------

pub fn users(app: &App) -> Result<Resp> {
    let st = app.settings();
    let users: Vec<User> = app.db.rows(&format!("SELECT {USER_COLS} FROM users ORDER BY id"), &[])?;
    let mut items = vec![];
    for u in users.into_iter().map(App::with_flags) {
        let (keys, last): (i64, i64) = app
            .db
            .row("SELECT COUNT(*), COALESCE(MAX(last_used_at),0) FROM api_keys WHERE user_id=? AND revoked_at IS NULL", &p![u.id])?
            .unwrap_or_default();
        items.push(json!({
            "user": u, "artifacts": app.count_artifacts(u.id)?, "storage_bytes": app.user_storage(u.id)?,
            "keys": keys, "last_active_at": last, "quota": u.quota(&st),
        }));
    }
    Ok(Resp::ok(json!({"items": items, "defaults": st})))
}

pub fn user_create(app: &App, req: &Req, p: &Principal) -> Result<Resp> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct B {
        name: String,
        display_name: String,
        password: String,
        role: String,
        note: String,
        issue_key: bool,
    }
    let b: B = req.json()?;
    let role = if b.role.is_empty() { "user" } else { &b.role };
    let u = app.create_user(b.name.trim(), &b.display_name, &b.password, role, &b.note)?;
    let who = Actor::from(p);
    app.audit(&who, "user.create", &u.name, &u.role);
    let mut out = json!({"user": u});
    if b.issue_key {
        let (plain, k) = app.issue_key(u.id, "agent", 0)?;
        app.audit(&who, "key.issue", &u.name, &k.prefix);
        out["prompt"] = crate::skill::prompt(&app.cfg.public_url, &plain, &u.name).into();
        out["key"] = plain.into();
    }
    Ok(Resp::json(201, &out))
}

fn target_user(app: &App, id: &str) -> Result<User> {
    app.user(id.parse().unwrap_or(0))?.ok_or_else(|| not_found("用户不存在"))
}

pub fn user_patch(app: &App, req: &Req, id: &str, p: &Principal) -> Result<Resp> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Patch {
        display_name: Option<String>,
        role: Option<String>,
        disabled: Option<bool>,
        note: Option<String>,
        quota_storage_mb: Option<i64>,
        quota_artifacts: Option<i64>,
        quota_file_mb: Option<i64>,
        quota_req_per_min: Option<i64>,
        clear_quotas: Vec<String>,
    }
    let u = target_user(app, id)?;
    let b: Patch = req.json()?;
    if u.is_admin() && (b.role.as_ref().is_some_and(|r| r != "admin") || b.disabled == Some(true)) && app.count_admins()? <= 1 {
        return Err(bad_request("这是最后一个可用的管理员，不能降级或停用"));
    }
    let mut sets: Vec<String> = vec![];
    let mut args = vec![];
    let mut set = |col: &str, v: crate::db::Val| {
        sets.push(format!("{col}=?"));
        args.push(v);
    };
    if let Some(v) = b.display_name {
        set("display_name", v.into());
    }
    if let Some(r) = b.role {
        if r != "admin" && r != "user" {
            return Err(bad_request("角色必须是 admin 或 user"));
        }
        set("role", r.into());
    }
    if let Some(d) = b.disabled {
        set("disabled", (d as i64).into());
    }
    if let Some(n) = b.note {
        set("note", n.into());
    }
    for (col, v) in [
        ("quota_storage_mb", b.quota_storage_mb),
        ("quota_artifacts", b.quota_artifacts),
        ("quota_file_mb", b.quota_file_mb),
        ("quota_req_per_min", b.quota_req_per_min),
    ] {
        match v {
            Some(n) if n <= 0 => return Err(bad_request("限额必须大于 0")),
            Some(n) => set(col, n.into()),
            None => {}
        }
    }
    for c in &b.clear_quotas {
        if ["quota_storage_mb", "quota_artifacts", "quota_file_mb", "quota_req_per_min"].contains(&c.as_str()) {
            sets.push(format!("{c}=NULL"));
        }
    }
    if !sets.is_empty() {
        args.push(u.id.into());
        app.db.exec(&format!("UPDATE users SET {} WHERE id=?", sets.join(",")), args)?;
    }
    if b.disabled == Some(true) {
        app.db.exec("DELETE FROM sessions WHERE user_id=?", p![u.id])?;
    }
    app.audit(&Actor::from(p), "user.update", &u.name, "");
    Ok(Resp::ok(serde_json::to_value(app.user(u.id)?)?))
}

pub fn user_password(app: &App, req: &Req, id: &str, p: &Principal) -> Result<Resp> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct B {
        password: String,
    }
    let u = target_user(app, id)?;
    let b: B = req.json()?;
    app.set_password(u.id, &b.password)?;
    app.audit(&Actor::from(p), "user.password", &u.name, "管理员重置");
    Ok(Resp::ok(json!({"ok": true})))
}

pub fn user_delete(app: &App, id: &str, p: &Principal) -> Result<Resp> {
    let u = target_user(app, id)?;
    if u.id == p.user.id {
        return Err(bad_request("不能删除自己"));
    }
    if u.is_admin() && app.count_admins()? <= 1 {
        return Err(bad_request("这是最后一个可用的管理员，不能删除"));
    }
    let ids: Vec<(String,)> = app.db.rows("SELECT id FROM artifacts WHERE owner_id=?", &p![u.id])?;
    for (aid,) in &ids {
        app.purge_rows(aid)?;
    }
    app.db.exec("DELETE FROM users WHERE id=?", p![u.id])?;
    app.audit(&Actor::from(p), "user.delete", &u.name, &format!("同时删除 {} 个 artifact", ids.len()));
    app.spawn_gc();
    Ok(Resp::ok(json!({"ok": true, "purged_artifacts": ids.len()})))
}

// ---------- 设置与审计 ----------

pub fn settings(app: &App) -> Result<Resp> {
    Ok(Resp::ok(json!({"settings": app.settings(), "defaults": Settings::default()})))
}

/// 保存设置：请求里的字段合并到当前设置上，校验后保存。
pub fn settings_save(app: &App, req: &Req, p: &Principal) -> Result<Resp> {
    let mut cur = serde_json::to_value(app.settings())?;
    let patch: Value = req.json()?;
    let Value::Object(patch) = patch else { return Err(bad_request("请求体应为对象")) };
    for (k, v) in patch {
        cur[k] = v;
    }
    let mut st: Settings = serde_json::from_value(cur).map_err(|e| bad_request(format!("设置格式错误：{e}")))?;
    let mut clean = vec![];
    for o in &st.cdn_allowlist {
        let o = o.trim().trim_end_matches('/');
        if o.is_empty() {
            continue;
        }
        if !o.starts_with("https://") {
            return Err(bad_request(format!("CDN 白名单只接受 https:// 开头的源：{o}")));
        }
        clean.push(o.to_string());
    }
    st.cdn_allowlist = clean;
    st.validate().map_err(bad_request)?;
    app.db.set_kv("settings", &serde_json::to_string(&st)?)?;
    app.audit(&Actor::from(p), "settings.update", "", "");
    app.edge_settings_changed();
    Ok(Resp::ok(json!({"settings": st})))
}

pub fn audit_list(app: &App, req: &Req) -> Result<Resp> {
    let mut w = vec!["1=1"];
    let mut a = vec![];
    if let Ok(uid @ 1..) = req.q("user").parse::<i64>() {
        w.push("l.user_id=?");
        a.push(uid.into());
    }
    if !req.q("action").is_empty() {
        w.push("l.action LIKE ?");
        a.push(format!("{}%", req.q("action")).into());
    }
    if !req.q("target").is_empty() {
        w.push("l.target=?");
        a.push(req.q("target").into());
    }
    let w = format!(" WHERE {}", w.join(" AND "));
    let limit = match req.q("limit").parse::<i64>() {
        Ok(n @ 1..=500) => n,
        _ => 100,
    };
    let offset: i64 = req.q("offset").parse().unwrap_or(0);
    let total: i64 = app.db.val(&format!("SELECT COUNT(*) FROM audit_log l{w}"), &a)?;
    let mut args = a;
    args.extend(p![limit, offset]);
    let items: Vec<AuditEntry> = app.db.rows(
        &format!("SELECT l.id,l.ts,l.user_id,COALESCE(u.name,''),l.key_id,l.ip,l.action,l.target,l.detail FROM audit_log l LEFT JOIN users u ON u.id=l.user_id{w} ORDER BY l.id DESC LIMIT ? OFFSET ?"),
        &args,
    )?;
    Ok(Resp::ok(json!({"items": items, "total": total})))
}

impl Actor {
    /// 后台操作不记 Key。
    fn without_key(mut self) -> Actor {
        self.key_id = None;
        self
    }
}
