//! 多机与备份：由 Go 边车 `artifact-cluster`（包装 vps-cluster）负责复制、选主、转发和 R2 备份。
//!
//! 两边经两个 Unix socket 用 HTTP 对接：本模块的 [`Sidecar`] 调用边车，[`internal`] 处理边车的回调。
//! 文件在机器之间的同步规则在这里（多数确认），边车只提供带集群身份的通道。

use crate::error::{Error, Result};
use crate::http::{Body, Req, Resp};
use crate::App;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// 边车报告的状态。
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Status {
    pub cluster: bool,
    pub writer: bool,
    pub ready: bool,
    pub raft: bool,
    pub runtime_ready: bool,
    /// 其他成员的集群地址，写节点在前。
    pub peers: Vec<String>,
}

pub struct Sidecar {
    sock: PathBuf,
    rt: tokio::runtime::Handle,
    child: Mutex<Child>,
    /// 边车监视标准输入：本进程退出（含被强制结束）时管道关闭，边车随之退出。
    _stdin: ChildStdin,
    status: RwLock<Status>,
}

/// 集群模式由 CLUSTER_SEED 决定（与 Go 版相同的环境变量）。
pub fn enabled() -> bool {
    !crate::config::env("CLUSTER_SEED", "").is_empty()
}

fn binary() -> PathBuf {
    match crate::config::env("ARTIFACT_CLUSTER_BIN", "") {
        p if !p.is_empty() => p.into(),
        _ => std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("artifact-cluster"))).unwrap_or("artifact-cluster".into()),
    }
}

const HOP: &[&str] = &["connection", "keep-alive", "transfer-encoding", "te", "trailer", "upgrade", "content-length", "host"];

impl Sidecar {
    /// 启动边车，`app_sock` 是它回调本进程的地址。
    pub fn start(app: &App, app_sock: &Path, rt: tokio::runtime::Handle) -> std::result::Result<Arc<Sidecar>, String> {
        let run = app.cfg.data_dir.join("run");
        let sock = run.join("sidecar.sock");
        let secs = |d: Duration| format!("{}s", d.as_secs());
        let mut child = Command::new(binary())
            .arg(format!("-app={}", app_sock.display()))
            .arg(format!("-listen={}", sock.display()))
            .arg(format!("-data={}", app.cfg.data_dir.display()))
            .arg(format!("-backup-delay={}", secs(app.cfg.backup_delay)))
            .arg(format!("-backup-keep={}", app.cfg.backup_keep))
            .arg(format!("-runtime-backup-interval={}", secs(app.cfg.runtime_backup_interval)))
            .arg(format!("-runtime-backup-keep={}", app.cfg.runtime_backup_keep))
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("启动集群边车 {} 失败：{e}", binary().display()))?;
        let stdin = child.stdin.take().unwrap();
        let s = Arc::new(Sidecar { sock, rt, child: Mutex::new(child), _stdin: stdin, status: Default::default() });
        Ok(s)
    }

    pub fn status(&self) -> Status {
        self.status.read().unwrap().clone()
    }

    /// 刷新状态；边车已退出时返回错误。
    pub fn refresh(&self) -> std::result::Result<(), String> {
        if let Ok(Some(code)) = self.child.lock().unwrap().try_wait() {
            return Err(format!("集群边车已退出（{code}）"));
        }
        if let Ok((200, b)) = self.call("GET", "/status", Bytes::new()) {
            if let Ok(st) = serde_json::from_slice(&b) {
                *self.status.write().unwrap() = st;
            }
        }
        Ok(())
    }

    async fn send(sock: PathBuf, req: hyper::Request<Full<Bytes>>) -> Result<hyper::Response<hyper::body::Incoming>> {
        let io = tokio::net::UnixStream::connect(&sock).await?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(io)).await.map_err(Error::internal)?;
        tokio::spawn(conn);
        tx.send_request(req).await.map_err(Error::internal)
    }

    fn request(&self, method: &str, path: &str, headers: &[(String, String)], body: Bytes) -> hyper::Request<Full<Bytes>> {
        let mut b = hyper::Request::builder().method(method).uri(path).header("host", "sidecar");
        for (k, v) in headers.iter().filter(|(k, _)| !HOP.contains(&k.to_ascii_lowercase().as_str())) {
            b = b.header(k, v);
        }
        b.body(Full::new(body)).unwrap()
    }

    /// 一次完整读取响应的调用。
    pub fn call(&self, method: &str, path: &str, body: Bytes) -> Result<(u16, Bytes)> {
        let req = self.request(method, path, &[], body);
        let sock = self.sock.clone();
        self.rt.block_on(async move {
            let r = Self::send(sock, req).await?;
            let status = r.status().as_u16();
            Ok((status, r.into_body().collect().await.map_err(Error::internal)?.to_bytes()))
        })
    }

    /// 把请求经边车转发出去，响应流式返回（长轮询和事件推送也走这里）。
    pub fn proxy(&self, path: &str, req: &Req, client_ip: &str) -> Resp {
        let mut headers: Vec<(String, String)> =
            req.headers.iter().filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string()))).collect();
        headers.push(("X-Artifact-Client-IP".into(), client_ip.into()));
        let mut uri = crate::http::escape_path(path);
        if !req.raw_query.is_empty() {
            uri = format!("{uri}?{}", req.raw_query);
        }
        let hreq = self.request(&req.method, &uri, &headers, req.body.clone());
        let sock = self.sock.clone();
        let r = self.rt.block_on(Self::send(sock, hreq));
        let r = match r {
            Ok(r) => r,
            Err(e) => return Resp::from(Error::new(502, "no_writer", format!("暂时无法连接写节点：{}", e.msg))),
        };
        let status = r.status().as_u16();
        let headers = r
            .headers()
            .iter()
            .filter(|(k, _)| !HOP.contains(&k.as_str()))
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect();
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let mut body = r.into_body();
        self.rt.spawn(async move {
            while let Some(Ok(f)) = body.frame().await {
                if let Ok(d) = f.into_data() {
                    if tx.send(d).await.is_err() {
                        return;
                    }
                }
            }
        });
        Resp { status, headers, body: Body::Stream(rx) }
    }
}

// ---------- 本进程对集群的使用 ----------

impl App {
    pub fn sidecar(&self) -> Option<&Arc<Sidecar>> {
        self.sidecar.get()
    }

    /// 本机作为集群成员的状态；单机时总是写节点。
    pub fn cluster_status(&self) -> Status {
        match self.sidecar() {
            Some(s) if self.cluster => s.status(),
            _ => Status { writer: true, ready: true, runtime_ready: self.sidecar().is_none_or(|s| s.status().runtime_ready), ..Default::default() },
        }
    }

    /// 接入边车：批次经它提交，写入后通知备份，本机缺少的文件从其他机器取回。
    pub fn attach(&self, s: Arc<Sidecar>) {
        let _ = self.sidecar.set(s.clone());
        let backup = s.clone();
        self.db.on_apply(Arc::new(move || {
            let s = backup.clone();
            backup.rt.spawn_blocking(move || s.call("POST", "/backup/changed", Bytes::new()));
        }));
        if !self.cluster {
            return;
        }
        let submit = s.clone();
        self.db.set_submit(Arc::new(move |batch| match submit.call("POST", "/apply", batch.into()) {
            Ok((200, b)) => Ok(b.to_vec()),
            Ok((_, msg)) => Err(String::from_utf8_lossy(&msg).trim().to_string()),
            Err(e) => Err(e.msg),
        }));
        if !self.blobs.shared() {
            let fetch = s.clone();
            self.blobs.set_fetch(Box::new(move |key| {
                fetch.status().peers.iter().find_map(|addr| match fetch.call("GET", &format!("/peer/{addr}/blob/{key}"), Bytes::new()) {
                    Ok((200, b)) => Some(b.to_vec()),
                    _ => None,
                })
            }));
        }
    }

    /// 把新写入的文件推给其他机器。Raft 模式要求多数机器（含本机）收到；
    /// 主备模式尽力推送，备机失联时仍允许发布（它恢复后按需取回）。
    pub fn replicate(&self, keys: &[String]) -> Result<()> {
        let Some(s) = self.sidecar().filter(|_| self.cluster && !self.blobs.shared()) else { return Ok(()) };
        let st = s.status();
        if st.peers.is_empty() || keys.is_empty() {
            return Ok(());
        }
        let results: Vec<std::result::Result<(), String>> = std::thread::scope(|sc| {
            let jobs: Vec<_> = st
                .peers
                .iter()
                .map(|addr| {
                    sc.spawn(move || {
                        for k in keys {
                            let data = self.blobs.read_local(k).map_err(|e| e.msg)?.ok_or(format!("本机缺少 {k}"))?;
                            match s.call("PUT", &format!("/peer/{addr}/blob/{k}"), data) {
                                Ok((c, _)) if c / 100 == 2 => {}
                                Ok((c, b)) => return Err(format!("{addr}: HTTP {c} {}", String::from_utf8_lossy(&b).trim())),
                                Err(e) => return Err(format!("{addr}: {}", e.msg)),
                            }
                        }
                        Ok(())
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap_or(Err("推送线程崩溃".into()))).collect()
        });
        let errs: Vec<String> = results.into_iter().filter_map(|r| r.err()).collect();
        let total = st.peers.len() + 1;
        let ok = total - errs.len();
        if st.raft && ok < total / 2 + 1 {
            return Err(Error::internal(format!("只有 {ok}/{total} 台机器收到文件：{}", errs.join("; "))));
        }
        if !errs.is_empty() {
            eprintln!("部分机器未收到文件，稍后会按需取回：{}", errs.join("; "));
        }
        Ok(())
    }
}

/// 请求是否要由写节点处理：修改类请求，以及读写运行数据的请求（运行数据只在写节点上）。
pub fn writer_only(req: &Req) -> bool {
    !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS") || runtime_path(&req.path)
}

pub fn runtime_path(p: &str) -> bool {
    if p == "/api/v1/inbox" {
        return true;
    }
    let Some(rest) = p.strip_prefix("/api/v1/artifacts/") else { return false };
    let sub = rest.split_once('/').map(|x| x.1).unwrap_or("");
    sub == "connections" || sub.starts_with("connections/") || sub == "events" || sub == "stream"
}

// ---------- 边车的回调 ----------

/// 只在边车的 Unix socket 上提供：状态机、运行库的快照与恢复、其他机器的文件读写和转发来的请求。
pub fn internal(app: &App, req: Req, public: &crate::http::Handler) -> Resp {
    let r = (|| -> Result<Resp> {
        let seg: Vec<&str> = req.path.trim_start_matches('/').splitn(2, '/').collect();
        Ok(match (req.method.as_str(), seg.as_slice()) {
            ("POST", ["fsm", "apply"]) => match app.db.apply(req.q("pos").parse().unwrap_or(0), &req.body) {
                Ok(b) => Resp::new(200, "application/json", b),
                Err(msg) => Resp::text(422, msg),
            },
            ("GET", ["fsm", "applied"]) => Resp::text(200, app.db.applied().to_string()),
            ("GET", ["fsm", "snapshot"]) => Resp::new(200, "application/octet-stream", app.db.snapshot()?),
            ("POST", ["fsm", "restore"]) => {
                app.db.restore(&req.body)?;
                Resp::text(200, "ok")
            }
            ("GET", ["runtime", "snapshot"]) => Resp::new(200, "application/octet-stream", app.data.snapshot()?),
            ("GET", ["runtime", "written"]) => Resp::text(200, app.data.written_at().to_string()),
            ("POST", ["runtime", "restore"]) => {
                let restored = app.data.restore_if_newer(&req.body)?;
                if restored {
                    app.hub.changed();
                }
                Resp::text(200, if restored { "1" } else { "0" })
            }
            ("GET", ["blob", key]) => match app.blobs.read_local(key) {
                Ok(Some(b)) => Resp::new(200, "application/octet-stream", b),
                _ => Resp::text(404, "not found"),
            },
            ("PUT", ["blob", key]) => {
                app.blobs.put(key, &req.body)?;
                Resp::new(204, "text/plain", "")
            }
            (_, ["fwd", ..]) => {
                let mut fwd = req;
                fwd.path = fwd.path["/fwd".len()..].to_string();
                fwd.peer = fwd.header("x-artifact-client-ip").to_string();
                fwd.forwarded = true;
                return Ok(public(fwd));
            }
            _ => Resp::text(404, "not found"),
        })
    })();
    r.unwrap_or_else(Resp::from)
}

/// 等边车报告本机可以安全读取复制状态（写节点，或已同步到数据）。
pub fn wait_ready(s: &Sidecar) -> std::result::Result<(), String> {
    for i in 0.. {
        s.refresh()?;
        if s.status().ready {
            return Ok(());
        }
        if i % 60 == 0 {
            println!("等待从集群同步数据…");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    unreachable!()
}

/// 写节点上取得主密钥（没有则生成）；其他机器等它从集群同步过来。
pub fn secret(app: &App) -> std::result::Result<String, String> {
    if !app.cfg.secret.is_empty() {
        return Ok(app.cfg.secret.clone());
    }
    loop {
        if let Some(s) = app.db.kv("secret").map_err(|e| e.to_string())? {
            return Ok(s);
        }
        if app.cluster_status().writer {
            let s = crate::tokens::random_string(48);
            app.db.set_kv("secret", &s).map_err(|e| e.to_string())?;
            return Ok(s);
        }
        std::thread::sleep(Duration::from_millis(200));
        if let Some(s) = app.sidecar() {
            s.refresh()?;
        }
    }
}
