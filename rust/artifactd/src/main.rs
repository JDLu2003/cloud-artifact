//! cloud-artifact 服务端：agent 发布的网页、文档和小工具的托管、版本管理与共享数据。

mod access;
mod accounts;
mod api;
mod artifacts;
mod blobs;
mod cluster;
mod config;
mod connections;
mod db;
mod decl;
mod diff;
mod error;
mod files;
mod http;
mod lint;
mod metrics;
mod model;
mod pages;
mod render;
mod rules;
mod schema;
mod skill;
mod tokens;

use access::Principal;
use db::Read;
use error::{Error, Result};
use http::{Req, Resp};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

pub fn now_nanos() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as i64
}

pub fn free_disk_mb(dir: &std::path::Path) -> i64 {
    metrics::disk(dir).1 >> 20
}

/// 进程里的全部状态。各子系统以 `impl App` 的方式在自己的模块里提供操作。
pub struct App {
    pub cfg: config::Config,
    pub db: db::Db,
    pub data: db::Local,
    pub blobs: blobs::Blobs,
    signer: OnceLock<tokens::Signer>,
    pub limiter: tokens::Limiter,
    /// 内置规则加覆盖目录；后台保存的规则在 `lint()` 里叠加。
    pub lint_base: lint::Policy,
    pub lint_cache: Mutex<Option<(u64, String, Arc<lint::Policy>)>>,
    pub skill: skill::Pack,
    pub hub: connections::Hub,
    pub metrics: metrics::Metrics,
    pub settings_cache: Mutex<Option<(u64, model::Settings)>>,
    pub owner_locks: Mutex<HashMap<i64, Arc<Mutex<()>>>>,
    /// 发布写文件到提交期间持读锁；清理无引用文件时持写锁，不会删掉正在提交的文件。
    pub gc_lock: RwLock<()>,
    pub decls: Mutex<HashMap<String, Arc<decl::Decl>>>,
    pub me: Weak<App>,
    /// 设置了 CLUSTER_SEED：多机部署。
    pub cluster: bool,
    sidecar: OnceLock<Arc<cluster::Sidecar>>,
    /// 无引用的文件至少存在这么久才清理（多机时其他机器推来的文件可能先于记录到达）。
    pub gc_min_age: Duration,
    stop: AtomicBool,
}

impl App {
    fn open(cfg: config::Config) -> std::result::Result<Arc<App>, String> {
        let db = db::Db::open(cfg.data_dir.join("artifact.db")).map_err(|e| e.to_string())?;
        let data = db::Local::open(cfg.data_dir.join("runtime.db")).map_err(|e| e.to_string())?;
        let backend = match &cfg.s3 {
            Some(s) => blobs::Backend::S3(blobs::S3::new(s.clone())?),
            None => blobs::Backend::Local(cfg.data_dir.join("blobs")),
        };
        let lint_base = lint::Policy::load(&cfg.lint_rules_dir).map_err(|e| format!("读取检查规则失败：{e}"))?;
        let cluster = cluster::enabled();
        Ok(Arc::new_cyclic(|me| App {
            signer: OnceLock::new(),
            cluster,
            sidecar: OnceLock::new(),
            gc_min_age: if cluster { Duration::from_secs(3600) } else { Duration::ZERO },
            blobs: blobs::Blobs::new(backend),
            limiter: Default::default(),
            skill: skill::Pack::new(),
            hub: Default::default(),
            metrics: metrics::Metrics::new(),
            settings_cache: Default::default(),
            owner_locks: Default::default(),
            gc_lock: Default::default(),
            decls: Default::default(),
            me: me.clone(),
            stop: AtomicBool::new(false),
            cfg,
            db,
            data,
            lint_base,
            lint_cache: Default::default(),
        }))
    }

    /// 取得主密钥之后才能签发和校验令牌。
    fn init_secret(&self) -> std::result::Result<(), String> {
        let s = cluster::secret(self)?;
        let _ = self.signer.set(tokens::Signer::new(&s));
        Ok(())
    }

    pub fn signer(&self) -> &tokens::Signer {
        self.signer.get().expect("主密钥尚未初始化")
    }

    /// 本机是否负责写入（单机时总是）。
    pub fn is_writer(&self) -> bool {
        self.cluster_status().writer
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

// ---------- 路由 ----------

fn route(app: &App, req: &Req) -> Result<Resp> {
    let method = if req.method == "HEAD" { "GET" } else { req.method.as_str() };
    let segs: Vec<&str> = req.path.trim_start_matches('/').split('/').collect();
    let key = || app.key_principal(req);
    let session = |admin_only: bool| -> Result<Principal> {
        let p = app.session_principal(req)?;
        if admin_only && !p.user.is_admin() {
            return Err(Error::new(403, "forbidden", "需要管理员权限"));
        }
        Ok(p)
    };
    use connections as c;
    Ok(match (method, segs.as_slice()) {
        ("GET", ["healthz"]) => Resp::text(200, "ok"),

        // agent 接口
        (_, ["api", "v1", rest @ ..]) => match (method, rest) {
            ("GET", ["me"]) => accounts::api_me(app, &key()?)?,
            ("GET", ["libs"]) => key().map(|_| api::libs())?,
            ("POST", ["check"]) => key().and_then(|_| api::check(app, req))?,
            ("GET", ["check", "rules"]) => key().map(|_| api::rules(app))?,
            ("GET", ["inbox"]) => c::inbox(app, req, key()?.user.id)?,
            ("GET", ["events"]) => c::feed(app, req, key()?.user.id)?,
            ("GET", ["artifacts"]) => api::list(app, req, &key()?)?,
            ("POST", ["artifacts"]) => api::create(app, req, &key()?)?,
            ("POST", ["artifacts", id, "join"]) => c::join(app, req, id)?,
            ("GET", ["artifacts", id, "connections"]) => c::describe(app, &app.ctx(req, id)?)?,
            ("GET", ["artifacts", id, "connections", name]) => c::state(app, &app.ctx(req, id)?, name)?,
            ("POST", ["artifacts", id, "connections", name, action]) => c::act(app, req, &app.ctx(req, id)?, name, action)?,
            ("GET", ["artifacts", id, "events"]) => c::events(app, req, app.ctx(req, id)?)?,
            ("GET", ["artifacts", id, "stream"]) => c::stream(app, req, app.ctx(req, id)?)?,
            ("GET", ["artifacts", id, "participants"]) => c::participants(app, &app.ctx(req, id)?)?,
            ("POST", ["artifacts", id, "participants"]) => c::add_participant(app, req, &app.ctx(req, id)?)?,
            ("DELETE", ["artifacts", id, "participants", pid]) => c::remove_participant(app, &app.ctx(req, id)?, pid)?,
            ("DELETE", ["artifacts", id, "invites", inv]) => c::revoke_invite(app, &app.ctx(req, id)?, inv)?,
            (_, ["artifacts", id, sub @ ..]) => {
                let p = key()?;
                match (method, sub) {
                    ("GET", []) => api::get(app, &p, id)?,
                    ("PUT", []) => api::update(app, req, &p, id)?,
                    ("PATCH", []) => api::patch(app, req, &p, id)?,
                    ("DELETE", []) => api::delete(app, &p, id)?,
                    ("POST", ["edits"]) => api::edits(app, req, &p, id)?,
                    ("POST", ["restore"]) => api::restore(app, req, &p, id)?,
                    ("GET", ["versions"]) => api::versions(app, &p, id)?,
                    ("GET", ["versions", n]) => api::version(app, &p, id, n)?,
                    ("GET", ["versions", n, "files", path @ ..]) if !path.is_empty() => api::version_file(app, &p, id, n, &path.join("/"))?,
                    ("GET", ["diff"]) => api::diff(app, req, &p, id)?,
                    _ => return Err(no_api(req)),
                }
            }
            _ => return Err(no_api(req)),
        },

        // 管理后台
        ("POST", ["api", "admin", "login"]) => accounts::login(app, req)?,
        ("POST", ["api", "admin", "sso"]) => accounts::sso(app, req)?,
        ("POST", ["api", "admin", "logout"]) => accounts::logout(app, req)?,
        ("GET", ["api", "admin", "me"]) => accounts::me(app, req)?,
        (_, ["api", "admin", rest @ ..]) => match (method, rest) {
            ("GET", ["overview"]) => api::overview(app, &session(false)?)?,
            ("GET", ["artifacts"]) => api::admin_list(app, req, &session(false)?)?,
            ("GET", ["artifacts", id]) => api::admin_get(app, &session(false)?, id)?,
            ("PATCH", ["artifacts", id]) => api::admin_patch(app, req, &session(false)?, id)?,
            ("DELETE", ["artifacts", id]) => api::admin_trash(app, &session(false)?, id, "delete")?,
            ("POST", ["artifacts", id, "undelete"]) => api::admin_trash(app, &session(false)?, id, "undelete")?,
            ("DELETE", ["artifacts", id, "purge"]) => api::admin_trash(app, &session(false)?, id, "purge")?,
            ("POST", ["artifacts", id, "rollback"]) => api::restore(app, req, &session(false)?, id)?,
            ("GET", ["artifacts", id, "diff"]) => api::admin_diff(app, req, &session(false)?, id)?,
            ("GET", ["keys"]) => accounts::keys(app, req, &session(false)?)?,
            ("POST", ["keys"]) => accounts::key_create(app, req, &session(false)?)?,
            ("DELETE", ["keys", id]) => accounts::key_revoke(app, id, &session(false)?)?,
            ("POST", ["password"]) => accounts::change_password(app, req, &session(false)?)?,
            ("GET", ["prompt"]) => accounts::prompt_template(app, &session(false)?)?,
            ("GET", ["users"]) => session(true).and_then(|_| accounts::users(app))?,
            ("POST", ["users"]) => accounts::user_create(app, req, &session(true)?)?,
            ("PATCH", ["users", id]) => accounts::user_patch(app, req, id, &session(true)?)?,
            ("POST", ["users", id, "password"]) => accounts::user_password(app, req, id, &session(true)?)?,
            ("DELETE", ["users", id]) => accounts::user_delete(app, id, &session(true)?)?,
            ("GET", ["settings"]) => session(true).and_then(|_| accounts::settings(app))?,
            ("PUT", ["settings"]) => accounts::settings_save(app, req, &session(true)?)?,
            ("GET", ["lint"]) => session(true).and_then(|_| rules::list(app))?,
            ("POST", ["lint", "try"]) => session(true).and_then(|_| rules::try_out(app, req))?,
            ("POST", ["lint", "rules"]) => rules::save(app, req, None, &session(true)?)?,
            ("PUT" | "PATCH", ["lint", "rules", id]) => rules::save(app, req, Some(id), &session(true)?)?,
            ("DELETE", ["lint", "rules", id]) => rules::reset(app, id, &session(true)?)?,
            ("GET", ["audit"]) => session(true).and_then(|_| accounts::audit_list(app, req))?,
            ("POST", ["gc"]) => api::gc(app, &session(true)?)?,
            _ => return Err(Error::new(404, "not_found", "没有这个接口")),
        },

        // 页面与内容
        ("GET", [""]) => pages::home(app, req)?,
        ("GET", ["a", id]) => pages::view(app, req, id)?,
        ("GET", ["a", id, "raw"]) => pages::raw(app, req, id)?,
        ("GET", ["a", id, "history"]) => pages::history(app, req, id)?,
        ("GET", ["a", id, "diff"]) => pages::diff(app, req, id)?,
        ("GET", ["a", id, "source"]) => pages::source(app, req, id)?,
        ("GET", ["c", _, _, _, ..]) => pages::content(app, req, &req.path["/c/".len()..])?,
        ("GET", ["_lib", rest @ ..]) => pages::lib(&rest.join("/")),
        ("GET", ["_viewer", rest @ ..]) => pages::viewer(&rest.join("/")),
        ("GET", ["admin"]) => Resp::redirect(301, "/admin/"),
        ("GET", ["admin", rest @ ..]) => pages::admin(app, &rest.join("/")),
        ("GET", ["skill.tar.gz"]) => pages::skill_tarball(app)?,
        ("GET", ["skill", "version"]) => pages::skill_version(app),
        ("GET", ["skill", rest @ ..]) => pages::skill_file(app, &rest.join("/")),
        _ => Resp::text(404, "404 page not found"),
    })
}

fn no_api(req: &Req) -> Error {
    Error::new(404, "not_found", format!("没有这个接口：{} {}", req.method, req.path))
}

fn handler(app: Arc<App>) -> http::Handler {
    Arc::new(move |req: Req| {
        let start = Instant::now();
        let st = app.cluster_status();
        let resp = if cluster::writer_only(&req) && !st.writer && !req.forwarded {
            let ip = app.client_ip(&req);
            app.sidecar().unwrap().proxy(&format!("/forward{}", req.path), &req, &ip)
        } else if cluster::runtime_path(&req.path) && !st.runtime_ready {
            Resp::from(Error::new(503, "data_restoring", "正在恢复运行数据，请几秒后重试")).header("Retry-After", "3")
        } else {
            route(&app, &req).unwrap_or_else(Resp::from)
        };
        let p = &req.path;
        let resp = if p.starts_with("/api/v1/") { skill::announce(&app.skill, &app.cfg.public_url, req.header("user-agent"), resp) } else { resp };
        let long = p.ends_with("/stream") || p.ends_with("/events") || p == "/api/v1/inbox";
        if !p.starts_with("/_lib/") && p != "/healthz" {
            app.metrics.observe(resp.status, start.elapsed());
        }
        if resp.status >= 500 || (start.elapsed() > Duration::from_secs(2) && !long) {
            eprintln!("request {} {} status={} ms={}", req.method, p, resp.status, start.elapsed().as_millis());
        }
        resp
    })
}

// ---------- 启动 ----------

/// 第一次启动时创建管理员和初始 Key，把登录信息和接入提示词打印一次。
fn bootstrap(app: &App) -> Result<()> {
    if app.db.val::<i64>("SELECT COUNT(*) FROM users", &[])? > 0 {
        return Ok(());
    }
    let generated = app.cfg.admin_password.is_empty();
    let pw = if generated { tokens::random_string(16) } else { app.cfg.admin_password.clone() };
    tokens::validate_password(&pw).map_err(|e| Error::internal(format!("ARTIFACT_ADMIN_PASSWORD 不符合要求：{e}")))?;
    let u = app.create_user(&app.cfg.admin_user, "管理员", &pw, "admin", "")?;
    let (key, _) = app.issue_key(u.id, "初始 Key", 0)?;
    app.audit(&accounts::Actor { user_id: Some(u.id), ..Default::default() }, "bootstrap", &u.name, "首次启动创建管理员");
    let line = "=".repeat(72);
    println!("{line}\nArtifact 服务首次启动，已创建管理员。以下信息只显示这一次，请妥善保存。\n");
    println!("管理后台：{}/admin/", app.cfg.public_url);
    println!("用户名：  {}", u.name);
    if generated {
        println!("密码：    {pw}");
    } else {
        println!("密码：    （使用 ARTIFACT_ADMIN_PASSWORD 中设置的值）");
    }
    println!("\n把下面这段提示词粘贴给你的 agent（pi、Claude Code、Codex 等），它会自行安装技能并接入：\n{line}");
    print!("{}", skill::prompt(&app.cfg.public_url, &key, &u.name));
    println!("{line}\n为其他人或其他 agent 签发 Key：在管理后台「密钥」页操作，或运行 artifactd prompt <用户名>。\n{line}");
    Ok(())
}

/// 定期维护：合并累积的小写入、采样指标；每小时清理过期会话、审计日志、运行数据和无引用文件。
fn housekeeping(app: Arc<App>) {
    let mut tick = 0u64;
    while !app.stopping() {
        std::thread::sleep(Duration::from_secs(10));
        tick += 1;
        app.metrics.sample();
        if tick % 3 == 0 {
            app.db.flush_pending();
        }
        if tick % 360 != 6 {
            continue;
        }
        if app.is_writer() {
            let st = app.settings();
            let _ = app.db.exec("DELETE FROM sessions WHERE expires_at < ?", p![now()]);
            let _ = app.db.exec("DELETE FROM used_nonces WHERE expires_at < ?", p![now()]);
            let _ = app.db.exec("DELETE FROM audit_log WHERE id <= (SELECT MAX(id) FROM audit_log) - ?", p![st.audit_keep]);
            match app.sweep_runtime() {
                Ok(0) => {}
                r => eprintln!("清理已删除 artifact 的运行数据：{r:?}"),
            }
            if app.blobs.shared() {
                if let Err(e) = app.edge_resync(false) {
                    eprintln!("同步内容分发信息失败：{e}");
                }
            }
        }
        if let Ok((n, _)) = app.gc(app.is_writer()) {
            if n > 0 {
                println!("清理无引用文件 {n} 个");
            }
        }
    }
}

/// 启动顺序：打开数据库和边车回调的 socket → 启动边车并等数据同步到最新 → 主密钥、首次启动 → 开放对外端口。
fn serve() -> std::result::Result<(), String> {
    let cfg = config::Config::load()?;
    let app = App::open(cfg)?;
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().max_blocking_threads(1024).build().map_err(|e| e.to_string())?;
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let public = handler(app.clone());

    // 边车在任何模式下都启动：多机时负责复制和转发，配置了 R2 时负责备份
    {
        let run = app.cfg.data_dir.join("run");
        std::fs::create_dir_all(&run).map_err(|e| e.to_string())?;
        let sock = run.join("app.sock");
        let internal: http::Handler = {
            let (app, public) = (app.clone(), public.clone());
            Arc::new(move |req| cluster::internal(&app, req, &public))
        };
        let listen = sock.clone();
        let stop = stop_rx.clone();
        rt.spawn(async move { http::serve_unix(&listen, internal, usize::MAX, stop).await });
        let s = cluster::Sidecar::start(&app, &sock, rt.handle().clone())?;
        app.attach(s.clone());
        cluster::wait_ready(&s)?;
        std::thread::spawn({
            let app = app.clone();
            move || loop {
                std::thread::sleep(Duration::from_millis(500));
                if let Err(e) = s.refresh() {
                    if !app.stopping() {
                        eprintln!("{e}，服务退出");
                        std::process::exit(1);
                    }
                    return;
                }
            }
        });
    }
    app.init_secret()?;
    if app.is_writer() {
        bootstrap(&app).map_err(|e| e.to_string())?;
        app.edge_settings_changed();
    }
    std::thread::spawn({
        let app = app.clone();
        move || housekeeping(app)
    });

    let addr = app.cfg.listen_addr();
    let max_body = (app.cfg.max_body_mb << 20) as usize;
    rt.block_on(async {
        let listen = addr.clone();
        let server = tokio::spawn(async move { http::serve_tcp(&listen, public, max_body, stop_rx).await });
        println!("Artifact 服务已启动 addr={} public_url={} data={} version={VERSION}", app.cfg.addr, app.cfg.public_url, app.cfg.data_dir.display());
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|e| e.to_string())?;
        tokio::select! {
            r = server => return r.map_err(|e| e.to_string())?.map_err(|e| format!("监听 {addr} 失败：{e}")),
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        println!("正在停止服务…");
        app.stop.store(true, Ordering::SeqCst);
        app.hub.changed();
        let _ = stop_tx.send(true);
        Ok::<_, String>(())
    })?;
    // 停机：提交累积的小写入，做最后一次运行数据备份，然后边车随标准输入关闭而退出
    app.db.flush_pending();
    if let Some(s) = app.sidecar() {
        let _ = s.call("POST", "/backup/final", bytes::Bytes::new());
    }
    Ok(())
}

// ---------- 命令行 ----------

const USAGE: &str = "用法：artifactd <命令>
  serve                              启动服务（默认）
  user add <名称> [--admin] [--password 密码]
  user list
  user passwd <名称> [--password 密码]
  key issue <用户名> [--name 名称]
  key list [用户名]
  key revoke <ID>
  prompt <用户名>                    签发新 Key 并打印给 agent 的接入提示词
  check <文件或目录>                 本地运行发布前检查
  rules                              列出当前生效的检查规则（含 ARTIFACT_LINT_RULES 的覆盖）
  gc                                 清理无引用文件和过期回收站
  content-key                        输出内容令牌的签名密钥（配置 Cloudflare Worker 用，不能用来登录）
  backfill-render                    文件在 R2 上时，为已有版本补齐 Worker 需要的清单与渲染结果（可重复执行）
  backup <文件>                      在线备份数据库（blobs/ 目录另行复制）
  version

配置通过环境变量提供，见 .env.example。
";

/// `--name 值` 或 `--name=值` 形式的选项。
fn flag(args: &[String], name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name || a.starts_with(&format!("{name}=")))?;
    Some(match args[i].split_once('=') {
        Some((_, v)) => v.to_string(),
        None => args.get(i + 1).cloned().unwrap_or_default(),
    })
}

type CliResult = std::result::Result<(), String>;

fn cli_app() -> std::result::Result<Arc<App>, String> {
    let app = App::open(config::Config::load()?)?;
    app.init_secret()?;
    Ok(app)
}

/// 会修改控制库的命令：多机时写入不会同步到其他机器，只能在管理后台操作。
fn cli_writer() -> std::result::Result<Arc<App>, String> {
    if cluster::enabled() {
        return Err("集群模式下请在管理后台操作（命令行写入不会同步到其他机器）".into());
    }
    cli_app()
}

fn user_named(app: &App, name: &str) -> std::result::Result<model::User, String> {
    app.user_by_name(name).map_err(|e| e.to_string())?.ok_or(format!("用户 {name} 不存在"))
}

fn cli_actor() -> accounts::Actor {
    accounts::Actor { ip: "cli".into(), ..Default::default() }
}

/// 按显示宽度对齐的表格（中文字符占两格）。
fn table(rows: Vec<Vec<String>>) {
    let width = |c: &str| c.chars().map(|ch| if ch.is_ascii() { 1 } else { 2 }).sum::<usize>();
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let w: Vec<usize> = (0..cols).map(|i| rows.iter().filter_map(|r| r.get(i)).map(|c| width(c)).max().unwrap_or(0)).collect();
    for r in rows {
        let line: String = r.iter().enumerate().map(|(i, c)| format!("{c}{}", " ".repeat(w[i] - width(c) + 2))).collect();
        println!("{}", line.trim_end());
    }
}

fn cmd_rules() -> CliResult {
    let pol = lint::Policy::load(&config::Config::load()?.lint_rules_dir)?;
    for r in pol.rules() {
        println!("{:<20} {:<5} {}", r.id, if r.on { r.level.as_str() } else { "off" }, r.message);
        if !r.words.is_empty() {
            println!("    词表：{}", r.words.join("、"));
        }
        for p in &r.patterns {
            if p.name.is_empty() {
                println!("    {}", p.regex)
            } else {
                println!("    {}：{}", p.name, p.regex)
            }
        }
        if !r.source.starts_with("rules/") {
            println!("    来自 {}", r.source);
        }
    }
    Ok(())
}

/// 在本机检查一个文件或目录，按默认设置（CDN 白名单等）。
fn cmd_check(target: &str) -> CliResult {
    if target.is_empty() {
        return Err("用法：artifactd check <文件或目录>".into());
    }
    let pol = lint::Policy::load(&config::Config::load()?.lint_rules_dir)?;
    let root = std::path::Path::new(target);
    let mut texts = std::collections::BTreeMap::new();
    let mut all = vec![];
    let entry = if root.is_dir() {
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).map_err(|e| e.to_string())?.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if !e.file_name().to_string_lossy().starts_with('.') {
                        stack.push(p);
                    }
                    continue;
                }
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                if ["html", "md", "svg"].contains(&files::ext(&rel).as_str()) {
                    texts.insert(rel.clone(), std::fs::read(&p).map_err(|e| e.to_string())?);
                }
                all.push(rel);
            }
        }
        ["index.html", "index.md", "README.md"].into_iter().find(|c| all.iter().any(|p| p == c)).unwrap_or("").to_string()
    } else {
        let name = root.file_name().unwrap_or_default().to_string_lossy().into_owned();
        texts.insert(name.clone(), std::fs::read(root).map_err(|e| e.to_string())?);
        all.push(name.clone());
        name
    };
    let st = model::Settings::default();
    let input = lint::Input {
        files: texts,
        all_paths: all.into_iter().collect(),
        entry,
        allowlist: &st.cdn_allowlist,
        lib_exists: &pages::lib_exists,
        decl_limits: (st.connection_limit, st.connection_limit_max),
    };
    let ws = pol.check(&input);
    if ws.is_empty() {
        println!("没有发现问题。");
    }
    for w in ws {
        println!("[{}] {} {}：{}", w.level, w.file, w.rule, w.message);
        for x in &w.examples {
            println!("    · {x}");
        }
    }
    Ok(())
}

fn cmd_backup(target: &str) -> CliResult {
    if target.is_empty() {
        return Err("用法：artifactd backup <目标文件>，例如 /data/backup.db".into());
    }
    let dest = std::path::PathBuf::from(target);
    if dest.exists() {
        return Err(format!("目标文件 {target} 已存在"));
    }
    let app = cli_app()?;
    app.db.backup_to(&dest).map_err(|e| e.to_string())?;
    let rt = format!("{}-runtime.db", target.trim_end_matches(".db"));
    app.data.backup_to(std::path::Path::new(&rt)).map_err(|e| e.to_string())?;
    let blobs = app.cfg.data_dir.join("blobs");
    println!("控制元数据已备份到 {target}，运行数据已备份到 {rt}。文件内容在 {}（或对象存储），请一并备份。", blobs.display());
    Ok(())
}

fn cmd_user(args: &[String]) -> CliResult {
    let app = cli_writer()?;
    let a = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let err = |e: Error| e.to_string();
    match a(0) {
        "list" => {
            let mut rows = vec![["ID", "用户名", "角色", "状态", "artifact", "存储", "Key"].map(String::from).to_vec()];
            for (id,) in app.db.rows::<(i64,)>("SELECT id FROM users ORDER BY id", &[]).map_err(err)? {
                let u = app.user(id).map_err(err)?.unwrap_or_default();
                rows.push(vec![
                    id.to_string(),
                    u.name,
                    u.role,
                    if u.disabled { "停用" } else { "正常" }.into(),
                    app.count_artifacts(id).map_err(err)?.to_string(),
                    files::format_bytes(app.user_storage(id).map_err(err)?),
                    app.list_keys(id).map_err(err)?.len().to_string(),
                ]);
            }
            table(rows);
            Ok(())
        }
        "add" if !a(1).is_empty() => {
            let pw = flag(args, "--password").unwrap_or_else(|| tokens::random_string(14));
            let role = if args.iter().any(|x| x == "--admin") { "admin" } else { "user" };
            let u = app.create_user(a(1), "", &pw, role, "").map_err(err)?;
            app.audit(&cli_actor(), "user.create", &u.name, role);
            println!("已创建用户 {}（{role}），密码：{pw}", u.name);
            Ok(())
        }
        "passwd" if !a(1).is_empty() => {
            let u = user_named(&app, a(1))?;
            let pw = flag(args, "--password").unwrap_or_else(|| tokens::random_string(14));
            app.set_password(u.id, &pw).map_err(err)?;
            app.audit(&cli_actor(), "user.password", &u.name, "命令行重置");
            println!("已重置 {} 的密码：{pw}", u.name);
            Ok(())
        }
        _ => Err("用法：artifactd user add|list|passwd ...".into()),
    }
}

fn cmd_key(args: &[String]) -> CliResult {
    let app = cli_writer()?;
    let a = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let err = |e: Error| e.to_string();
    match a(0) {
        "issue" if !a(1).is_empty() => {
            let u = user_named(&app, a(1))?;
            let (key, k) = app.issue_key(u.id, &flag(args, "--name").unwrap_or("agent".into()), 0).map_err(err)?;
            app.audit(&cli_actor(), "key.issue", &u.name, &k.prefix);
            println!("{key}");
            Ok(())
        }
        "list" => {
            let uid = if a(1).is_empty() { 0 } else { user_named(&app, a(1))?.id };
            let mut rows = vec![["ID", "用户", "名称", "前缀", "状态", "最后使用"].map(String::from).to_vec()];
            for k in app.list_keys(uid).map_err(err)? {
                let state = if k.active(now()) { "有效" } else { "失效" };
                let last = k.last_used_at.map(|t| t.to_string()).unwrap_or("-".into());
                rows.push(vec![k.id.to_string(), k.user_name.clone(), k.name.clone(), format!("{}…", k.prefix), state.into(), last]);
            }
            table(rows);
            Ok(())
        }
        "revoke" if !a(1).is_empty() => {
            app.revoke_key(a(1).parse().map_err(|_| "Key ID 应为数字")?).map_err(err)?;
            app.audit(&cli_actor(), "key.revoke", a(1), "");
            println!("已吊销");
            Ok(())
        }
        _ => Err("用法：artifactd key issue|list|revoke ...".into()),
    }
}

fn cmd_prompt(name: &str) -> CliResult {
    if name.is_empty() {
        return Err("用法：artifactd prompt <用户名>".into());
    }
    let app = cli_writer()?;
    let u = user_named(&app, name)?;
    let (key, k) = app.issue_key(u.id, "agent", 0).map_err(|e| e.to_string())?;
    app.audit(&cli_actor(), "key.issue", &u.name, &k.prefix);
    print!("{}", skill::prompt(&app.cfg.public_url, &key, &u.name));
    Ok(())
}

fn run(args: &[String]) -> CliResult {
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let rest = args.get(1..).unwrap_or_default();
    match arg(0) {
        "" | "serve" => serve(),
        "user" => cmd_user(rest),
        "key" => cmd_key(rest),
        "prompt" => cmd_prompt(arg(1)),
        "check" => cmd_check(arg(1)),
        "rules" => cmd_rules(),
        "backup" => cmd_backup(arg(1)),
        "content-key" => Ok(println!("{}", cli_app()?.signer().content_key())),
        "gc" => {
            let (n, freed) = cli_writer()?.gc(true).map_err(|e| e.to_string())?;
            Ok(println!("删除 {n} 个无引用文件，释放 {}", files::format_bytes(freed)))
        }
        "backfill-render" => {
            let n = cli_app()?.edge_resync(true).map_err(|e| e.to_string())?;
            Ok(println!("已处理 {n} 个 artifact"))
        }
        "version" | "-v" | "--version" => Ok(println!("artifactd {VERSION}")),
        "help" | "-h" | "--help" => Ok(print!("{USAGE}")),
        _ => {
            eprint!("{USAGE}");
            std::process::exit(2)
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("错误： {e}");
        std::process::exit(1);
    }
}
