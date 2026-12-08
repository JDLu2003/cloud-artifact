//! HTTP 外壳：把 hyper 的请求收成 [`Req`]，在阻塞线程池里交给同步的路由函数，再把 [`Resp`] 写回。
//! 业务代码只看到这两个类型；流式响应（事件推送、转发）用通道作为响应体。

use crate::error::{Error, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::{Body as HttpBody, Frame, Incoming};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

pub struct Req {
    pub method: String,
    pub path: String,
    pub raw_query: String,
    pub query: HashMap<String, String>,
    pub headers: hyper::HeaderMap,
    pub body: Bytes,
    /// 直接连接的对端地址；转发来的请求为入口机器看到的客户端地址。
    pub peer: String,
    /// 其他机器转来的请求（只可能经边车的 Unix socket 进入）。
    pub forwarded: bool,
}

impl Req {
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").trim()
    }
    pub fn q(&self, key: &str) -> &str {
        self.query.get(key).map(|s| s.as_str()).unwrap_or("")
    }
    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.headers
            .get_all("cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|kv| kv.trim().split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v)
            .filter(|v| !v.is_empty())
    }
    pub fn is_read(&self) -> bool {
        self.method == "GET" || self.method == "HEAD"
    }
    /// 解析 JSON 请求体。
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        let body = if self.body.iter().all(u8::is_ascii_whitespace) { &b"{}"[..] } else { &self.body[..] };
        serde_json::from_slice(body).map_err(|e| crate::error::bad_request(format!("请求体不是合法的 JSON：{e}")))
    }
}

pub enum Body {
    Full(Bytes),
    Stream(mpsc::Receiver<Bytes>),
}

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl Resp {
    pub fn new(status: u16, ctype: &str, body: impl Into<Bytes>) -> Resp {
        Resp { status, headers: vec![("Content-Type".into(), ctype.into())], body: Body::Full(body.into()) }
    }
    pub fn json(status: u16, v: &Value) -> Resp {
        Resp::new(status, "application/json; charset=utf-8", format!("{v}\n")).header("Cache-Control", "no-store")
    }
    pub fn ok(v: Value) -> Resp {
        Resp::json(200, &v)
    }
    pub fn text(status: u16, s: impl Into<String>) -> Resp {
        Resp::new(status, "text/plain; charset=utf-8", s.into())
    }
    pub fn html(s: impl Into<String>) -> Resp {
        Resp::new(200, "text/html; charset=utf-8", s.into())
    }
    pub fn redirect(status: u16, to: &str) -> Resp {
        Resp::new(status, "text/html; charset=utf-8", "").header("Location", to)
    }
    pub fn stream(status: u16, ctype: &str) -> (Resp, mpsc::Sender<Bytes>) {
        let (tx, rx) = mpsc::channel(16);
        (Resp { status, headers: vec![("Content-Type".into(), ctype.into())], body: Body::Stream(rx) }, tx)
    }
    pub fn header(mut self, k: &str, v: impl Into<String>) -> Resp {
        let v = v.into();
        if k != "Set-Cookie" {
            self.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(k));
        }
        self.headers.push((k.into(), v));
        self
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
    }
}

impl From<Error> for Resp {
    fn from(e: Error) -> Resp {
        if e.status >= 500 {
            eprintln!("internal error: {}", e.msg);
        }
        let r = Resp::json(e.status, &e.body());
        match e.retry_after {
            Some(s) => r.header("Retry-After", s.to_string()),
            None => r,
        }
    }
}

/// 设置 cookie 的响应头值。`max_age` 为 0 时删除。
pub fn cookie(name: &str, value: &str, max_age: i64, secure: bool) -> String {
    let mut c = format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax");
    if max_age > 0 {
        let exp = time::OffsetDateTime::from_unix_timestamp(crate::now() + max_age).unwrap();
        let fmt = time::macros::format_description!("[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT");
        c += &format!("; Expires={}; Max-Age={max_age}", exp.format(&fmt).unwrap());
    } else {
        c += "; Max-Age=0";
    }
    if secure {
        c += "; Secure";
    }
    c
}

pub fn parse_query(q: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for kv in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        m.entry(unescape(k)).or_insert_with(|| unescape(v));
    }
    m
}

pub fn unescape(s: &str) -> String {
    percent_encoding::percent_decode_str(&s.replace('+', " ")).decode_utf8_lossy().into_owned()
}

/// 路径的每一段按 URL 规则转义（保留 /）。
pub fn escape_path(p: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'/').remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    percent_encoding::utf8_percent_encode(p, SET).to_string()
}

pub fn escape_query(s: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    percent_encoding::utf8_percent_encode(s, SET).to_string()
}

// ---------- 与 hyper 对接 ----------

pub struct OutBody(Option<Body>);

impl HttpBody for OutBody {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.0.as_mut() {
            None => Poll::Ready(None),
            Some(Body::Full(_)) => {
                let Some(Body::Full(b)) = self.0.take() else { unreachable!() };
                Poll::Ready((!b.is_empty()).then(|| Ok(Frame::data(b))))
            }
            Some(Body::Stream(rx)) => rx.poll_recv(cx).map(|o| o.map(|b| Ok(Frame::data(b)))),
        }
    }
    fn is_end_stream(&self) -> bool {
        matches!(&self.0, None) || matches!(&self.0, Some(Body::Full(b)) if b.is_empty())
    }
    fn size_hint(&self) -> hyper::body::SizeHint {
        match &self.0 {
            Some(Body::Full(b)) => hyper::body::SizeHint::with_exact(b.len() as u64),
            Some(Body::Stream(_)) => hyper::body::SizeHint::default(),
            None => hyper::body::SizeHint::with_exact(0),
        }
    }
}

pub type Handler = Arc<dyn Fn(Req) -> Resp + Send + Sync>;

async fn handle(h: Handler, peer: String, max_body: usize, req: hyper::Request<Incoming>) -> Result<hyper::Response<OutBody>, Infallible> {
    let (parts, body) = req.into_parts();
    let body = match Limited::new(body, max_body).collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => {
            let e = crate::fail!(413, "body_too_large", "请求体超过 {max_body} 字节上限");
            return Ok(to_hyper(Resp::from(e)));
        }
    };
    let raw_query = parts.uri.query().unwrap_or("").to_string();
    let r = Req {
        method: parts.method.to_string(),
        path: percent_encoding::percent_decode_str(parts.uri.path()).decode_utf8_lossy().into_owned(),
        query: parse_query(&raw_query),
        raw_query,
        headers: parts.headers,
        body,
        peer,
        forwarded: false,
    };
    let head = r.method == "HEAD";
    let mut resp = tokio::task::spawn_blocking(move || h(r)).await.unwrap_or_else(|_| Resp::from(Error::internal("处理请求时崩溃")));
    if head {
        resp.body = Body::Full(Bytes::new());
    }
    Ok(to_hyper(resp))
}

fn to_hyper(r: Resp) -> hyper::Response<OutBody> {
    let mut b = hyper::Response::builder().status(r.status).header("X-Content-Type-Options", "nosniff");
    for (k, v) in &r.headers {
        b = b.header(k.as_str(), v.as_str());
    }
    b.body(OutBody(Some(r.body))).unwrap_or_else(|_| hyper::Response::new(OutBody(Some(Body::Full(Bytes::new())))))
}

/// 在 TCP 地址上提供服务，直到 `stop` 收到信号。
pub async fn serve_tcp(addr: &str, h: Handler, max_body: usize, stop: tokio::sync::watch::Receiver<bool>) -> std::io::Result<()> {
    let l = tokio::net::TcpListener::bind(addr).await?;
    serve(l, h, max_body, stop).await;
    Ok(())
}

/// 在 Unix socket 上提供服务（供集群边车调用）。
pub async fn serve_unix(path: &std::path::Path, h: Handler, max_body: usize, stop: tokio::sync::watch::Receiver<bool>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let l = tokio::net::UnixListener::bind(path)?;
    serve(l, h, max_body, stop).await;
    Ok(())
}

trait Listener {
    type Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static;
    async fn next(&self) -> std::io::Result<(Self::Io, String)>;
}

impl Listener for tokio::net::TcpListener {
    type Io = tokio::net::TcpStream;
    async fn next(&self) -> std::io::Result<(Self::Io, String)> {
        let (s, a) = self.accept().await?;
        Ok((s, a.ip().to_string()))
    }
}

impl Listener for tokio::net::UnixListener {
    type Io = tokio::net::UnixStream;
    async fn next(&self) -> std::io::Result<(Self::Io, String)> {
        Ok((self.accept().await?.0, "unix".into()))
    }
}

async fn serve<L: Listener>(l: L, h: Handler, max_body: usize, mut stop: tokio::sync::watch::Receiver<bool>) {
    let tracker = tokio_util_tracker::Tracker::default();
    loop {
        let (io, peer) = tokio::select! {
            r = l.next() => match r { Ok(x) => x, Err(_) => continue },
            _ = stop.changed() => break,
        };
        let h = h.clone();
        let mut stop = stop.clone();
        let guard = tracker.enter();
        tokio::spawn(async move {
            let _guard = guard;
            let svc = hyper::service::service_fn(move |req| handle(h.clone(), peer.clone(), max_body, req));
            let conn = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(io), svc);
            let mut conn = std::pin::pin!(conn);
            tokio::select! {
                _ = conn.as_mut() => {}
                _ = stop.changed() => { conn.as_mut().graceful_shutdown(); let _ = conn.await; }
            }
        });
    }
    tracker.wait(std::time::Duration::from_secs(10)).await;
}

/// 记录进行中的连接，关闭时等它们结束（有上限）。
mod tokio_util_tracker {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default, Clone)]
    pub struct Tracker(Arc<(AtomicUsize, tokio::sync::Notify)>);
    pub struct Guard(Tracker);

    impl Tracker {
        pub fn enter(&self) -> Guard {
            self.0.0.fetch_add(1, Ordering::SeqCst);
            Guard(self.clone())
        }
        pub async fn wait(&self, max: std::time::Duration) {
            let _ = tokio::time::timeout(max, async {
                while self.0.0.load(Ordering::SeqCst) > 0 {
                    self.0.1.notified().await;
                }
            })
            .await;
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.0.0.fetch_sub(1, Ordering::SeqCst);
            self.0.0.1.notify_waiters();
        }
    }
}

// ---------- multipart/form-data ----------

pub struct Part {
    pub name: String,
    pub filename: String,
    pub data: Bytes,
}

/// 解析 multipart 请求体。
pub fn multipart(req: &Req) -> Result<Vec<Part>> {
    let ct = req.header("content-type");
    let boundary = ct
        .split(';')
        .filter_map(|p| p.trim().strip_prefix("boundary="))
        .next()
        .map(|b| b.trim_matches('"').to_string())
        .ok_or_else(|| crate::error::bad_request("multipart 请求缺少 boundary"))?;
    let delim = format!("--{boundary}");
    let body = &req.body;
    let mut parts = vec![];
    let mut pos = find(body, delim.as_bytes(), 0).ok_or_else(|| crate::error::bad_request("multipart 格式错误"))?;
    loop {
        pos += delim.len();
        if body[pos..].starts_with(b"--") {
            break;
        }
        pos += 2; // CRLF
        let head_end = find(body, b"\r\n\r\n", pos).ok_or_else(|| crate::error::bad_request("multipart 格式错误"))?;
        let head = String::from_utf8_lossy(&body[pos..head_end]).to_string();
        let start = head_end + 4;
        let end = find(body, format!("\r\n{delim}").as_bytes(), start).ok_or_else(|| crate::error::bad_request("multipart 格式错误"))?;
        let attr = |key: &str| {
            head.lines()
                .filter(|l| l.to_ascii_lowercase().starts_with("content-disposition"))
                .flat_map(|l| l.split(';'))
                .find_map(|p| p.trim().strip_prefix(key)?.strip_prefix('=').map(|n| n.trim_matches('"').replace("%22", "\"")))
                .unwrap_or_default()
        };
        parts.push(Part { name: attr("name"), filename: attr("filename"), data: body.slice(start..end) });
        pos = end + 2;
    }
    Ok(parts)
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() {
        return None;
    }
    memfind(&hay[from..], needle).map(|i| i + from)
}

fn memfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}
