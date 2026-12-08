//! 访问控制。三个互不混杂的输入：
//!
//! - 凭据：请求带了什么（入口处提取，与具体 artifact 无关）；
//! - 关系：对这个 artifact，他是谁（[`relation`]）；
//! - 状态：artifact 正常还是在回收站里。
//!
//! 最后由 [`require`] 统一判断能否做某类操作。

use crate::error::{Error, Result};
use crate::http::Req;
use crate::model::{Artifact, User};
use crate::tokens::{hash_token, looks_like_key};
use crate::{App, db::Read, fail, p};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum Role {
    #[default]
    None,
    Reader,
    Guest,
    Member,
    Owner,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        Some(match s {
            "" => Role::None,
            "reader" => Role::Reader,
            "guest" => Role::Guest,
            "member" => Role::Member,
            "owner" => Role::Owner,
            _ => return None,
        })
    }
    pub fn as_str(&self) -> &'static str {
        ["", "reader", "guest", "member", "owner"][*self as usize]
    }
    pub fn zh(&self) -> &'static str {
        ["无", "读者", "访客", "成员", "所有者"][*self as usize]
    }
}

impl serde::Serialize for Role {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

// ---------- 凭据 ----------

/// 全局主体通过的通道。
#[derive(Clone, Debug)]
pub enum Channel {
    /// API Key（编号用于审计）。
    Key(i64),
    /// 登录会话（写请求已通过来源和 CSRF 检查）。值是会话令牌，用来派生 CSRF。
    Session(String),
}

#[derive(Clone, Debug)]
pub struct Principal {
    pub user: User,
    pub channel: Channel,
    pub ip: String,
}

impl Principal {
    pub fn key_id(&self) -> Option<i64> {
        match self.channel {
            Channel::Key(id) => Some(id),
            _ => None,
        }
    }
    pub fn via(&self) -> &'static str {
        if self.key_id().is_some() { "agent" } else { "page" }
    }
}

/// 一次请求带来的全部凭据：最多一个全局主体，以及若干只对某个 artifact 有效的局部令牌。
#[derive(Default)]
pub struct Creds {
    pub principal: Option<Principal>,
    /// artifact 编号 → 访客令牌（cookie `artg_<id>`）。
    pub guests: HashMap<String, String>,
    /// 邀请令牌（只在读取时使用）。
    pub invite: String,
}

pub const SESSION_COOKIE: &str = "artifact_session";

pub fn guest_cookie(id: &str) -> String {
    format!("artg_{id}")
}

fn bearer(req: &Req) -> &str {
    match req.header("authorization").strip_prefix("Bearer ") {
        Some(t) => t.trim(),
        None => req.header("x-api-key"),
    }
}

fn unauthorized(msg: &str) -> Error {
    Error::new(401, "unauthorized", msg)
}

fn rate_limited(msg: String, wait: u64) -> Error {
    let mut e = Error::new(429, "rate_limited", msg);
    e.retry_after = Some(wait);
    e
}

impl App {
    pub fn client_ip(&self, req: &Req) -> String {
        if req.forwarded {
            return req.peer.clone();
        }
        if self.cfg.trust_proxy {
            if let Some(ip) = req.header("x-forwarded-for").split(',').next().filter(|s| !s.is_empty()) {
                return ip.trim().into();
            }
            if !req.header("x-real-ip").is_empty() {
                return req.header("x-real-ip").into();
            }
        }
        req.peer.clone()
    }

    pub fn request_origin(&self, req: &Req) -> String {
        let https = self.cfg.trust_proxy && req.header("x-forwarded-proto") == "https";
        format!("{}://{}", if https { "https" } else { "http" }, req.header("host"))
    }

    pub fn is_https(&self, req: &Req) -> bool {
        (self.cfg.trust_proxy && req.header("x-forwarded-proto") == "https") || self.cfg.public_url.starts_with("https://")
    }

    /// 浏览器请求是否来自本站（Origin，或者 Referer）。没有这两个头的不是浏览器，放行。
    pub fn same_origin(&self, req: &Req) -> bool {
        let mut o = req.header("origin").to_string();
        if o.is_empty() {
            let r = req.header("referer");
            if r.is_empty() {
                return true;
            }
            o = crate::config::origin_of(r);
        }
        o != "null" && (o.eq_ignore_ascii_case(&self.request_origin(req)) || o.eq_ignore_ascii_case(&self.cfg.origin()))
    }

    /// API Key 通道：校验 Key、停用状态，按用户限额限流。
    pub fn key_principal(&self, req: &Req) -> Result<Principal> {
        let tok = bearer(req);
        if tok.is_empty() {
            return Err(unauthorized("缺少 API Key。请在请求头加 Authorization: Bearer art_xxx"));
        }
        let ip = self.client_ip(req);
        let st = self.settings();
        let bad = format!("badkey:{ip}");
        if self.limiter.blocked(&bad, st.bad_key_per_min) {
            return Err(rate_limited("无效凭据尝试过多，请稍后再试".into(), 60));
        }
        let key = if looks_like_key(tok) {
            self.db.row::<crate::model::Key>(&format!("{} WHERE k.hash=?", crate::model::KEY_SELECT), &p![hash_token(tok)])?
        } else {
            None
        };
        let Some(key) = key.filter(|k| k.active(crate::now())) else {
            let _ = self.limiter.allow(&bad, st.bad_key_per_min);
            return Err(unauthorized("API Key 无效"));
        };
        let user = self.user(key.user_id)?.filter(|u| !u.disabled).ok_or_else(|| fail!(403, "user_disabled", "该用户已被停用"))?;
        let q = user.quota(&st);
        if let Err(wait) = self.limiter.allow(&format!("key:{}", key.id), q.req_per_min) {
            return Err(rate_limited(format!("请求过于频繁（每分钟上限 {} 次），请 {wait} 秒后再试", q.req_per_min), wait));
        }
        if key.last_used_at.is_none_or(|t| crate::now() - t > 60) || key.last_ip != ip {
            self.db.touch_key(key.id, &ip);
        }
        Ok(Principal { user, channel: Channel::Key(key.id), ip })
    }

    /// 从 cookie 读取登录会话；没有或失效时为 None。不做 CSRF 检查。
    fn session_user(&self, req: &Req) -> Result<Option<(User, String)>> {
        let Some(tok) = req.cookie(SESSION_COOKIE) else { return Ok(None) };
        let uid: Option<(i64,)> =
            self.db.row("SELECT user_id FROM sessions WHERE hash=? AND expires_at>=?", &p![hash_token(tok), crate::now()])?;
        let Some((uid,)) = uid else { return Ok(None) };
        Ok(self.user(uid)?.filter(|u| !u.disabled).map(|u| (u, tok.to_string())))
    }

    /// 写请求的来源和 CSRF 检查。`secret` 是派生 CSRF 的令牌（会话或访客）。
    fn check_write(&self, req: &Req, secret: Option<&str>) -> Result<()> {
        if req.is_read() {
            return Ok(());
        }
        if !self.same_origin(req) {
            return Err(fail!(403, "bad_origin", "请求来源不被允许"));
        }
        match secret {
            Some(s) if !self.signer().verify_csrf(s, req.header("x-csrf-token")) => Err(fail!(403, "bad_csrf", "页面已过期，请刷新后重试")),
            _ => Ok(()),
        }
    }

    /// 登录会话通道：后台接口只接受它。
    pub fn session_principal(&self, req: &Req) -> Result<Principal> {
        let (user, tok) = self.session_user(req)?.ok_or_else(|| unauthorized("请先登录"))?;
        self.check_write(req, Some(&tok))?;
        Ok(Principal { user, channel: Channel::Session(tok), ip: self.client_ip(req) })
    }

    /// 页面和 agent 共用的入口（共享数据）：API Key、登录会话、访客 cookie，或者什么都没有。
    pub fn creds(&self, req: &Req, artifact: &str) -> Result<Creds> {
        let mut c = Creds::default();
        if !bearer(req).is_empty() {
            c.principal = Some(self.key_principal(req)?);
            return Ok(c);
        }
        let session = self.session_user(req)?;
        let guest = req.cookie(&guest_cookie(artifact)).map(String::from);
        let secret = match (&session, &guest) {
            (Some((_, s)), _) => Some(s.clone()),
            (None, Some(g)) => Some(g.clone()),
            _ => None,
        };
        self.check_write(req, secret.as_deref())?;
        if !req.is_read() {
            let id = match (&session, &guest) {
                (Some((u, _)), _) => u.id.to_string(),
                (None, Some(g)) => g.clone(),
                _ => self.client_ip(req),
            };
            if let Err(wait) = self.limiter.allow(&format!("rt:{id}"), self.settings().runtime_req_per_min) {
                return Err(rate_limited("操作过于频繁，请稍后再试".into(), wait));
            }
        } else {
            c.invite = match req.header("x-art-invite") {
                "" => req.q("invite").to_string(),
                v => v.to_string(),
            };
        }
        if let Some((user, tok)) = session {
            c.principal = Some(Principal { user, channel: Channel::Session(tok), ip: self.client_ip(req) });
        }
        if let Some(g) = guest {
            c.guests.insert(artifact.to_string(), g);
        }
        Ok(c)
    }

    /// 查看页的凭据：登录会话（只读，不检查 CSRF）、访客 cookie 和链接里的邀请。
    pub fn page_creds(&self, req: &Req, artifact: &str) -> Result<Creds> {
        let mut c = Creds { invite: req.q("invite").to_string(), ..Default::default() };
        if let Some((user, tok)) = self.session_user(req)? {
            c.principal = Some(Principal { user, channel: Channel::Session(tok), ip: self.client_ip(req) });
        }
        if let Some(g) = req.cookie(&guest_cookie(artifact)) {
            c.guests.insert(artifact.to_string(), g.to_string());
        }
        Ok(c)
    }
}

// ---------- 关系 ----------

/// 访问上下文：对某个 artifact，这次请求是谁。
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Access {
    pub role: Role,
    /// 参与者编号：用户 `u:<id>`，访客 `g:<随机>`；没有加入时为空。
    #[serde(rename = "id")]
    pub pid: String,
    pub name: String,
    pub via: &'static str,
    #[serde(skip)]
    pub user_id: Option<i64>,
    /// 这次关系是凭访客令牌得到的。
    #[serde(skip)]
    pub guest_token: Option<String>,
}

impl Access {
    pub fn joined(&self) -> bool {
        !self.pid.is_empty()
    }
}

pub fn user_pid(id: i64) -> String {
    format!("u:{id}")
}

pub fn display_name(u: &User) -> String {
    if u.display_name.is_empty() { u.name.clone() } else { u.display_name.clone() }
}

/// 对这个 artifact，凭据的持有者是谁。只看身份，不看 artifact 的状态。
pub fn relation(app: &App, creds: &Creds, art: &Artifact) -> Result<Access> {
    let via = creds.principal.as_ref().map(|p| p.via()).unwrap_or("page");
    let mut a = Access { via, ..Default::default() };
    if let Some(p) = &creds.principal {
        let u = &p.user;
        a.user_id = Some(u.id);
        a.name = display_name(u);
        if u.is_admin() || u.id == art.owner_id {
            a.role = Role::Owner;
            a.pid = user_pid(u.id);
            return Ok(a);
        }
        if let Some((role, name)) = app.db.row::<(String, String)>(
            "SELECT role,name FROM participants WHERE artifact_id=? AND pid=?",
            &p![&art.id, user_pid(u.id)],
        )? {
            a.role = Role::parse(&role).unwrap_or_default();
            a.pid = user_pid(u.id);
            a.name = name;
            return Ok(a);
        }
    } else if let Some(tok) = creds.guests.get(&art.id) {
        if let Some((pid, role, name)) = app.db.row::<(String, String, String)>(
            "SELECT pid,role,name FROM participants WHERE artifact_id=? AND token_hash=?",
            &p![&art.id, hash_token(tok)],
        )? {
            return Ok(Access { role: Role::parse(&role).unwrap_or_default(), pid, name, via: "page", user_id: None, guest_token: Some(tok.clone()) });
        }
    }
    if art.visibility != "private" || app.valid_invite(art, &creds.invite)?.is_some() {
        a.role = Role::Reader;
    }
    Ok(a)
}

/// 操作的类别。
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op {
    /// 看页面和内容。
    View,
    /// 管理：看历史、源码、对比，从回收站恢复、彻底删除。只有所有者，不论状态。
    Manage,
    /// 改文件、元数据、参与者；移入回收站。
    Change,
    /// 读写共享数据（具体角色由声明决定）。
    Data,
}

/// 按关系和状态判断能否做某类操作。看不到的一律 404，不泄露是否存在。
pub fn require(a: &Access, art: &Artifact, op: Op) -> Result<()> {
    let owner = a.role == Role::Owner;
    let visible = if art.trashed() { owner } else { a.role >= Role::Reader };
    let allowed = match op {
        Op::View | Op::Data => visible,
        Op::Manage | Op::Change => owner,
    };
    if !allowed {
        return Err(fail!(404, "not_found", "artifact {} 不存在", art.id));
    }
    if art.trashed() && matches!(op, Op::Change | Op::Data) {
        return Err(fail!(410, "deleted", "artifact {} 在回收站里，恢复后才能修改", art.id));
    }
    Ok(())
}

impl App {
    /// 校验邀请令牌，返回仍有效的邀请。
    pub fn valid_invite(&self, art: &Artifact, tok: &str) -> Result<Option<crate::model::Invite>> {
        if tok.is_empty() {
            return Ok(None);
        }
        let Some(id) = self.signer().verify_invite(&art.id, tok) else { return Ok(None) };
        self.db.row("SELECT id,role,name,uses,created_at FROM invites WHERE artifact_id=? AND id=?", &p![&art.id, id])
    }
}
