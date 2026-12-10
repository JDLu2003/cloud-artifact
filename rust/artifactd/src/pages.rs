//! 浏览器看到的一切：首页、查看页（历史、对比、源码）、artifact 内容、内置库、管理后台和技能包的静态文件。
//!
//! 查看页本身不运行 artifact 的代码：它用 iframe 从内容地址 `/c/<id>/v<N>/<令牌>/<路径>` 加载，
//! 内容响应带 `sandbox` CSP，在不透明源里运行。

use crate::access::{Access, Op, Role, relation, require};
use crate::error::Result;
use crate::files::{self, is_text};
use crate::http::{Req, Resp, escape_path, escape_query};
use crate::model::{Artifact, VersionFile};
use crate::{App, connections};
use include_dir::{Dir, include_dir};
use minijinja::{Environment, Value as Tv, context};
use std::sync::LazyLock;

static LIB: Dir = include_dir!("$CARGO_MANIFEST_DIR/../../web/lib");
static ADMIN: Dir = include_dir!("$CARGO_MANIFEST_DIR/../../web/admin");
static VIEWER: Dir = include_dir!("$CARGO_MANIFEST_DIR/../../web/viewer");
static TEMPLATES: Dir = include_dir!("$CARGO_MANIFEST_DIR/templates");

const SANDBOX: &str = "sandbox allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads allow-pointer-lock";

pub fn lib_exists(p: &str) -> bool {
    let p = crate::http::unescape(p.trim_start_matches('/'));
    LIB.get_file(&p).is_some()
}

/// 内置库里可供页面使用的入口文件（不含许可证和字体）。
pub fn lib_files() -> Vec<String> {
    fn walk(d: &'static Dir<'static>, out: &mut Vec<String>) {
        for f in d.files() {
            let p = f.path().to_string_lossy().into_owned();
            let name = p.rsplit('/').next().unwrap_or("").to_uppercase();
            if !name.starts_with("LICENSE") && !["woff", "woff2", "ttf", "otf", "eot"].contains(&files::ext(&p).as_str()) {
                out.push(p);
            }
        }
        d.dirs().for_each(|s| walk(s, out));
    }
    let mut out = vec![];
    walk(&LIB, &mut out);
    out.sort();
    out
}

// ---------- 模板 ----------

fn cst(ts: i64) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp(ts).unwrap_or(time::OffsetDateTime::UNIX_EPOCH).to_offset(time::macros::offset!(+8))
}

fn ago(ts: i64) -> String {
    match crate::now() - ts {
        d if d < 60 => "刚刚".into(),
        d if d < 3600 => format!("{} 分钟前", d / 60),
        d if d < 86400 => format!("{} 小时前", d / 3600),
        d if d < 30 * 86400 => format!("{} 天前", d / 86400),
        _ => cst(ts).format(time::macros::format_description!("[year]-[month]-[day]")).unwrap(),
    }
}

static ENV: LazyLock<Environment<'static>> = LazyLock::new(|| {
    let mut env = Environment::new();
    env.set_loader(|name| Ok(TEMPLATES.get_file(name).and_then(|f| f.contents_utf8()).map(String::from)));
    env.add_filter("bytes", |n: i64| files::format_bytes(n));
    env.add_filter("ago", ago);
    env.add_filter("time", |ts: i64| cst(ts).format(time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]")).unwrap());
    env.add_filter("vis_label", |v: String| match v.as_str() {
        "private" => "私有",
        "public" => "公开",
        _ => "持链接可看",
    });
    env.add_filter("source_label", |s: String| match s.as_str() {
        "edit" => "局部编辑",
        "restore" => "恢复",
        _ => "发布",
    });
    env
});

fn render(name: &str, ctx: Tv) -> std::result::Result<String, String> {
    ENV.get_template(name).and_then(|t| t.render(ctx)).map_err(|e| format!("模板渲染失败：{e:#}"))
}

impl App {
    fn page(&self, status: u16, name: &str, ctx: Tv) -> Resp {
        match render(name, ctx) {
            Err(e) => Resp::text(500, e),
            Ok(html) => {
                let mut r = Resp::html(html);
                r.status = status;
                r.header("Cache-Control", "no-store").header("Referrer-Policy", "same-origin").header("X-Frame-Options", "SAMEORIGIN").header(
                    "Content-Security-Policy",
                    format!("default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; frame-src 'self' {}; frame-ancestors 'self'; base-uri 'none'; form-action 'self'", self.cfg.content_base()),
                )
            }
        }
    }

    fn not_found_page(&self, req: &Req, msg: &str) -> Resp {
        let msg = if msg.is_empty() { "这个页面不存在，或者你没有查看权限。" } else { msg };
        let (link, text) = match self.page_creds(req, "").ok().and_then(|c| c.principal) {
            Some(_) => ("/".to_string(), "回到首页"),
            None => (login_url(req), "登录后再试"),
        };
        self.page(404, "message.html", context! { title => "找不到页面", heading => "找不到页面", body => msg, link, link_text => text })
    }

    pub fn content_url(&self, id: &str, ver: i64, tok: &str, path: &str) -> String {
        let tok = if tok.is_empty() { "-" } else { tok };
        format!("{}/c/{id}/v{ver}/{tok}/{}", self.cfg.content_base(), escape_path(path))
    }

    /// 签名内容地址的有效期（秒），由设置决定。
    pub fn content_ttl(&self) -> i64 {
        self.settings().content_token_hours * 3600
    }

    fn signed_url(&self, id: &str, ver: i64, path: &str) -> String {
        self.content_url(id, ver, &self.signer().content_token(id, ver, self.content_ttl()), path)
    }
}

/// 查看页的访问判断：看不到时直接给出 404 页面。
fn load(app: &App, req: &Req, id: &str) -> Result<std::result::Result<(Artifact, Access, crate::access::Creds), Resp>> {
    let Some(art) = app.artifact(id)? else { return Ok(Err(app.not_found_page(req, ""))) };
    let creds = app.page_creds(req, id)?;
    let who = relation(app, &creds, &art)?;
    if require(&who, &art, Op::View).is_err() {
        return Ok(Err(app.not_found_page(req, "")));
    }
    Ok(Ok((art, who, creds)))
}

macro_rules! load {
    ($app:expr, $req:expr, $id:expr) => {
        match load($app, $req, $id)? {
            Ok(x) => x,
            Err(r) => return Ok(r),
        }
    };
}

fn manage_only(app: &App, req: &Req, who: &Access, what: &str) -> Option<Resp> {
    (who.role != Role::Owner).then(|| app.not_found_page(req, &format!("只有所有者和管理员可以{what}。")))
}

/// 后台登录页的地址，登录后回到当前页面。
fn login_url(req: &Req) -> String {
    let uri = if req.raw_query.is_empty() { req.path.clone() } else { format!("{}?{}", req.path, req.raw_query) };
    format!("/admin/?next={}#/login", escape_query(&uri))
}

fn version_arg(s: &str, art: &Artifact) -> Option<i64> {
    let s = s.trim_start_matches('v');
    match s {
        "" | "current" | "latest" => Some(art.current_version),
        _ => s.parse().ok().filter(|n| *n > 0),
    }
}

// ---------- 页面 ----------

pub fn home(app: &App, req: &Req) -> Result<Resp> {
    let user = app.page_creds(req, "")?.principal.map(|p| p.user.public());
    let q = crate::artifacts::ListQuery { visibility: "public".into(), limit: 12, ..Default::default() };
    let (public, _) = app.list_artifacts(&q)?;
    Ok(app.page(200, "home.html", context! {
        user, server => app.cfg.public_url, public, skill_version => app.skill.version, skill_url => crate::skill::page_url(), version => crate::VERSION,
    }))
}

/// 公开的当前版本用不带令牌的地址（可缓存）；其余情况签一个限时令牌。
fn content_token(app: &App, art: &Artifact, ver: i64, manage: bool) -> String {
    if manage || art.visibility == "private" || ver != art.current_version || art.trashed() {
        app.signer().content_token(&art.id, ver, app.content_ttl())
    } else {
        "-".into()
    }
}

pub fn view(app: &App, req: &Req, id: &str) -> Result<Resp> {
    let (art, who, creds) = load!(app, req, id);
    let manage = who.role == Role::Owner;
    let ver = if manage { version_arg(req.q("v"), &art).unwrap_or(art.current_version) } else { art.current_version };
    let Some(v) = app.version(id, ver)? else { return Ok(app.not_found_page(req, &format!("版本 v{ver} 不存在。"))) };
    if !manage {
        app.db.inc_views(id);
    }
    let versions = if manage { app.versions(id)? } else { vec![] };
    let page = files::clean_path(req.q("p")).unwrap_or_default();
    let mut rt = connections::page_info(app, &art, &who, &creds)?;
    if app.valid_invite(&art, &creds.invite)?.is_none() {
        rt["invite"] = "".into();
    }
    let user = creds.principal.as_ref().map(|p| p.user.public());
    let login = if user.is_none() { login_url(req) } else { String::new() };
    Ok(app.page(200, "view.html", context! {
        src => app.content_url(id, ver, &content_token(app, &art, ver, manage), &page),
        is_head => ver == art.current_version, bare => req.query.contains_key("bare"),
        a => art, v, user, login, manage, versions, rt,
    }))
}

pub fn raw(app: &App, req: &Req, id: &str) -> Result<Resp> {
    let (art, who, _) = load!(app, req, id);
    let manage = who.role == Role::Owner;
    let ver = if manage { version_arg(req.q("v"), &art).unwrap_or(art.current_version) } else { art.current_version };
    if !manage {
        app.db.inc_views(id);
    }
    Ok(Resp::redirect(302, &app.content_url(id, ver, &content_token(app, &art, ver, manage), "")))
}

pub fn history(app: &App, req: &Req, id: &str) -> Result<Resp> {
    let (art, who, creds) = load!(app, req, id);
    if let Some(r) = manage_only(app, req, &who, "查看历史版本") {
        return Ok(r);
    }
    let p = creds.principal.unwrap();
    let csrf = match &p.channel {
        crate::access::Channel::Session(t) => app.signer().csrf(t),
        _ => String::new(),
    };
    Ok(app.page(200, "history.html", context! { versions => app.versions(id)?, user => p.user.public(), a => art, csrf }))
}

pub fn diff(app: &App, req: &Req, id: &str) -> Result<Resp> {
    let (art, who, _) = load!(app, req, id);
    if let Some(r) = manage_only(app, req, &who, "对比版本") {
        return Ok(r);
    }
    let to = version_arg(req.q("to"), &art).unwrap_or(art.current_version);
    let from = if req.q("from").is_empty() { to - 1 } else { version_arg(req.q("from"), &art).unwrap_or(to - 1) };
    let mode = req.q("mode");
    let base = context! { versions => app.versions(id)?, from, to, mode, a => art.clone() };
    let empty = |msg: &str| app.page(200, "diff.html", context! { empty => msg, ..base.clone() });
    if from < 1 {
        return Ok(empty("这是第一个版本，没有更早的版本可以对比。"));
    }
    if from == to {
        return Ok(empty("请选择两个不同的版本。"));
    }
    match app.diff(id, from, to, true) {
        Err(e) if e.status < 500 => Ok(empty(&e.msg)),
        Err(e) => Err(e),
        Ok(d) => Ok(app.page(200, "diff.html", context! {
            d, from_src => app.signed_url(id, from, ""), to_src => app.signed_url(id, to, ""), ..base
        })),
    }
}

pub fn source(app: &App, req: &Req, id: &str) -> Result<Resp> {
    let (art, who, _) = load!(app, req, id);
    if let Some(r) = manage_only(app, req, &who, "查看源码") {
        return Ok(r);
    }
    let ver = version_arg(req.q("v"), &art).unwrap_or(art.current_version);
    let files = app.version_files(id, ver)?;
    if files.is_empty() {
        return Ok(app.not_found_page(req, &format!("版本 v{ver} 不存在。")));
    }
    let entry = app.version(id, ver)?.map(|v| v.entry).unwrap_or_default();
    let cur = if req.q("path").is_empty() { entry.as_str() } else { req.q("path") };
    let sel: VersionFile = files.iter().find(|f| f.path == cur).unwrap_or(&files[0]).clone();
    let mut lines: Vec<String> = vec![];
    if is_text(&sel.mime) && sel.size <= 2 << 20 {
        let b = app.read_file(id, ver, &sel.path)?;
        lines = String::from_utf8_lossy(&b).trim_end_matches('\n').split('\n').map(String::from).collect();
    }
    Ok(app.page(200, "source.html", context! {
        file_url => app.signed_url(id, ver, &sel.path) + "?raw=1", is_image => sel.mime.starts_with("image/"),
        a => art, ver, files, sel, lines,
    }))
}

// ---------- 内容 ----------

impl App {
    fn content_csp(&self, req: &Req) -> String {
        let mut origins = vec![self.cfg.content_base()];
        for o in [self.cfg.origin(), self.request_origin(req)] {
            if !origins.iter().any(|x| x.eq_ignore_ascii_case(&o)) {
                origins.push(o);
            }
        }
        let own = format!("'self' {}", origins.join(" "));
        let cdn = self.settings().cdn_allowlist.join(" ");
        [
            SANDBOX.to_string(),
            format!("default-src {own} data: blob:"),
            format!("script-src {own} 'unsafe-inline' 'unsafe-eval' blob: {cdn}"),
            format!("style-src {own} 'unsafe-inline' {cdn}"),
            format!("font-src {own} data: {cdn}"),
            "img-src * data: blob:".into(),
            "media-src * data: blob:".into(),
            format!("connect-src {own} data: blob: {cdn}"),
            format!("worker-src {own} blob:"),
            format!("frame-src {own} data: blob:"),
            "form-action 'none'".into(),
            format!("base-uri {own}"),
            format!("frame-ancestors {}", origins.join(" ")),
        ]
        .join("; ")
    }

    fn content_headers(&self, r: Resp, req: &Req, signed: bool) -> Resp {
        r.header("Content-Security-Policy", self.content_csp(req))
            .header("Referrer-Policy", "no-referrer")
            .header("Cross-Origin-Resource-Policy", "cross-origin")
            .header("Access-Control-Allow-Origin", "*")
            .header("Cache-Control", if signed { "private, max-age=600" } else { "public, max-age=60" })
    }
}

/// `/c/<id>/v<N>/<令牌>/<路径>`：artifact 的文件。
pub fn content(app: &App, req: &Req, rest: &str) -> Result<Resp> {
    let mut it = rest.splitn(4, '/');
    let (id, ver, tok, path) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
    let not_found = || Ok(Resp::text(404, "404 page not found"));
    let Some(ver) = ver.strip_prefix('v').and_then(|v| v.parse::<i64>().ok()) else { return not_found() };
    let Some(art) = app.artifact(id)? else { return not_found() };
    let signed = tok != "-" && app.signer().verify_content_token(tok, id, ver);
    if !signed && (art.trashed() || art.visibility == "private" || ver != art.current_version) {
        if !art.trashed() && art.visibility != "private" && path.is_empty() {
            return Ok(Resp::redirect(302, &app.view_url(id)));
        }
        return Ok(Resp::text(403, "链接已失效或没有权限。请从 artifact 的查看页重新打开。"));
    }
    let Some(v) = app.version(id, ver)? else { return not_found() };
    let p = if path.is_empty() { v.entry.as_str() } else { path.trim_end_matches('/') };
    let f = match app.version_file(id, ver, p)? {
        Some(f) => f,
        None => match app.version_file(id, ver, &format!("{p}/index.html").trim_start_matches('/'))? {
            Some(f) => f,
            None => return Ok(app.content_headers(Resp::text(404, format!("包里没有文件：{p}")), req, signed)),
        },
    };
    let raw = req.query.contains_key("raw");
    let ext = files::ext(&f.path);
    if !raw && (ext == "md" || ext == "markdown") {
        let src = app.read_file(id, ver, &f.path)?;
        let page = markdown_page(app, &art, &String::from_utf8_lossy(&src)).map_err(crate::error::Error::internal)?;
        return Ok(app.content_headers(Resp::html(page), req, signed));
    }
    let etag = format!("\"{}\"", &f.sha256[..20]);
    if req.header("if-none-match") == etag {
        return Ok(app.content_headers(Resp::new(304, &f.mime, ""), req, signed).header("ETag", etag));
    }
    let data = app.read_file(id, ver, &f.path)?;
    let (ctype, body) = match () {
        _ if raw && is_text(&f.mime) => ("text/plain; charset=utf-8".to_string(), data.to_vec()),
        _ if ext == "html" || ext == "htm" => (f.mime.clone(), crate::render::wrap_html(&data)),
        _ => (f.mime.clone(), data.to_vec()),
    };
    Ok(app.content_headers(Resp::new(200, &ctype, body), req, signed).header("ETag", etag))
}

/// 把 Markdown 渲染成完整的阅读页面。
pub fn markdown_page(_app: &App, art: &Artifact, src: &str) -> std::result::Result<String, String> {
    let doc = crate::render::markdown(src);
    let title = if doc.title.is_empty() { art.title.clone() } else { doc.title };
    let toc = if doc.toc.len() < 3 { vec![] } else { doc.toc };
    let updated = cst(art.updated_at).format(time::macros::format_description!("[year] 年 [month padding:none] 月 [day padding:none] 日")).unwrap();
    render("markdown.html", context! {
        title, body => doc.body, toc, has_mermaid => doc.has_mermaid, has_math => doc.has_math, has_code => doc.has_code,
        comments => doc.comments, updated, owner => art.owner_name,
    })
}

// ---------- 静态文件 ----------

fn file_resp(d: &'static Dir<'static>, path: &str, cache: &str) -> Option<Resp> {
    if path.is_empty() || path.ends_with('/') {
        return None;
    }
    let f = d.get_file(path)?;
    let ctype = files::mime_by_ext(path).unwrap_or("application/octet-stream");
    Some(Resp::new(200, ctype, f.contents()).header("Cache-Control", cache))
}

/// `/_lib/`：页面可用的内置库。本项目的运行库随服务更新，缓存时间短。
pub fn lib(path: &str) -> Resp {
    let cache = if path == "art.js" { "public, max-age=300" } else { "public, max-age=604800, immutable" };
    match file_resp(&LIB, path, cache) {
        Some(r) => r.header("Access-Control-Allow-Origin", "*").header("Cross-Origin-Resource-Policy", "cross-origin"),
        None => Resp::text(404, "404 page not found"),
    }
}

pub fn viewer(path: &str) -> Resp {
    match file_resp(&VIEWER, path, "public, max-age=3600") {
        Some(r) => r.header("Access-Control-Allow-Origin", "*").header("Cross-Origin-Resource-Policy", "cross-origin"),
        None => Resp::text(404, "404 page not found"),
    }
}

pub fn admin(app: &App, path: &str) -> Resp {
    let r = if path.is_empty() || path == "index.html" {
        ADMIN.get_file("index.html").map(|f| {
            Resp::html(String::from_utf8_lossy(f.contents()).replace("{{VERSION}}", crate::VERSION)).header("Cache-Control", "no-cache")
        })
    } else {
        file_resp(&ADMIN, path, "no-cache")
    };
    r.unwrap_or_else(|| Resp::text(404, "404 page not found"))
        .header("X-Frame-Options", "DENY")
        .header("Referrer-Policy", "same-origin")
        .header("Content-Security-Policy", format!("default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; frame-src 'self' {}; frame-ancestors 'none'; base-uri 'none'; form-action 'self'", app.cfg.content_base()))
}

// ---------- 技能包 ----------

pub fn skill_tarball(app: &App) -> Result<Resp> {
    let b = app.skill.tarball(&app.cfg.public_url)?;
    Ok(Resp::new(200, "application/gzip", b)
        .header("Content-Disposition", "attachment; filename=\"artifact-skill.tar.gz\"")
        .header("X-Skill-Version", app.skill.version.clone())
        .header("Cache-Control", "no-cache"))
}

pub fn skill_version(app: &App) -> Resp {
    Resp::ok(serde_json::json!({"version": app.skill.version, "files": app.skill.names()}))
}

pub fn skill_file(app: &App, path: &str) -> Resp {
    match app.skill.file(path, &app.cfg.public_url) {
        Some(b) => Resp::new(200, "text/plain; charset=utf-8", b).header("Cache-Control", "no-cache"),
        None => Resp::text(404, "404 page not found"),
    }
}
