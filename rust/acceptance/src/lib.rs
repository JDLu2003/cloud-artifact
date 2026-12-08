//! 验收测试的工具：启动被测的服务程序，只通过 HTTP、命令行和数据目录观察它。
//!
//! 被测程序由 `ARTIFACTD_BIN` 指定，默认是仓库里的 `bin/artifactd`（Go 版，`make build` 生成）。

pub mod s3;

use serde_json::{Value, json};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const ADMIN: &str = "admin";
pub const ADMIN_PASSWORD: &str = "admin-password-1";

pub fn binary() -> PathBuf {
    match std::env::var("ARTIFACTD_BIN") {
        Ok(p) => PathBuf::from(p),
        Err(_) => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin/artifactd"),
    }
}

/// 一个运行中的服务。数据目录在测试结束时删除。
pub struct Server {
    pub url: String,
    /// 对外地址（ARTIFACT_PUBLIC_URL）。
    pub public_url: String,
    pub data: PathBuf,
    bin: PathBuf,
    env: Vec<(String, String)>,
    child: Option<Child>,
    _dir: Option<tempfile::TempDir>,
}

impl Server {
    pub fn start() -> Server {
        Server::start_with(&[])
    }

    /// 用全新的数据目录启动，`env` 覆盖默认的环境变量。
    pub fn start_with(env: &[(&str, &str)]) -> Server {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = Server::on(dir.path().to_path_buf(), binary(), env);
        s._dir = Some(dir);
        s.spawn();
        s
    }

    /// 在已有的数据目录上准备一个服务（不启动），用于换程序接管数据。
    pub fn on(data: PathBuf, bin: PathBuf, env: &[(&str, &str)]) -> Server {
        let port = free_port();
        let url = format!("http://127.0.0.1:{port}");
        let mut all: Vec<(String, String)> = vec![
            ("ARTIFACT_PORT".into(), port.to_string()),
            ("ARTIFACT_PUBLIC_URL".into(), url.clone()),
            ("ARTIFACT_DATA_DIR".into(), data.display().to_string()),
            ("ARTIFACT_ADMIN_USER".into(), ADMIN.into()),
            ("ARTIFACT_ADMIN_PASSWORD".into(), ADMIN_PASSWORD.into()),
            ("ARTIFACT_MIN_FREE_DISK_MB".into(), "0".into()),
        ];
        for (k, v) in env {
            all.retain(|(a, _)| a != k);
            all.push((k.to_string(), v.to_string()));
        }
        let public_url = all.iter().find(|(k, _)| k == "ARTIFACT_PUBLIC_URL").map(|(_, v)| v.clone()).unwrap();
        Server { url, public_url, data, bin, env: all, child: None, _dir: None }
    }

    pub fn spawn(&mut self) {
        let log = std::fs::File::create(self.data.join("server.log")).expect("log");
        let child = Command::new(&self.bin)
            .arg("serve")
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap_or_else(|e| panic!("启动 {} 失败：{e}", self.bin.display()));
        self.child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(r) = http().get(&format!("{}/healthz", self.url)).call() {
                if r.status() == 200 {
                    return;
                }
            }
            if Instant::now() > deadline {
                panic!("服务没有就绪，日志：\n{}", self.log());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn restart(&mut self) {
        self.stop();
        self.spawn();
    }

    /// 服务的标准输出和标准错误。
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.data.join("server.log")).unwrap_or_default()
    }

    pub fn env(&self, key: &str) -> Option<&str> {
        self.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// 用同样的环境变量运行一个命令行子命令。
    pub fn cli(&self, args: &[&str]) -> Output {
        Command::new(&self.bin)
            .args(args)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .output()
            .expect("run cli")
    }

    pub fn anon(&self) -> Client {
        self.client(Auth::None)
    }

    /// 以管理员身份登录后台。
    /// 以给定身份访问这台机器的调用方。
    pub fn client(&self, auth: Auth) -> Client {
        Client { base: self.url.clone(), origin: self.public_url.clone(), auth }
    }

    pub fn admin(&self) -> Client {
        self.login(ADMIN, ADMIN_PASSWORD)
    }

    pub fn login(&self, user: &str, password: &str) -> Client {
        let r = self.anon().post("/api/admin/login", json!({"username": user, "password": password}));
        assert_eq!(r.status, 200, "登录 {user} 失败：{}", r.text());
        let cookie = r.cookie("artifact_session").expect("会话 cookie");
        let csrf = r.json()["csrf"].as_str().unwrap().to_string();
        self.client(Auth::Session { cookie, csrf })
    }

    /// 管理员创建一个普通用户，返回该用户的登录会话。
    pub fn user(&self, name: &str) -> Client {
        let pw = format!("{name}-password-1");
        let r = self.admin().post("/api/admin/users", json!({"name": name, "password": pw, "role": "user"}));
        assert!(r.status < 300, "创建用户失败：{}", r.text());
        self.login(name, &pw)
    }

    /// 给某个已登录的用户签发 API Key。
    pub fn key_for(&self, session: &Client) -> Client {
        let r = session.post("/api/admin/keys", json!({"name": "test"}));
        assert!(r.status < 300, "签发 Key 失败：{}", r.text());
        let key = r.json()["key"].as_str().expect("key").to_string();
        self.client(Auth::Bearer(key))
    }

    /// 管理员名下的 agent。
    pub fn agent(&self) -> Client {
        self.key_for(&self.admin())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(70)))
        .build()
        .into()
}

#[derive(Clone)]
pub enum Auth {
    None,
    Bearer(String),
    Session { cookie: String, csrf: String },
    /// 受邀访客：cookie 名字、值和 CSRF 令牌。
    Guest { name: String, value: String, csrf: String },
}

/// 一个调用方：匿名读者、带 Key 的 agent，或登录后台的浏览器。
#[derive(Clone)]
pub struct Client {
    /// 请求发往的地址（某一台机器）。
    pub base: String,
    /// 浏览器所在的对外地址，作为 Origin 发送。单机时和 base 相同；多机时所有机器共用一个。
    pub origin: String,
    pub auth: Auth,
}

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("不是 JSON（{e}）：{}", self.text()))
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .filter_map(|(_, v)| v.split(';').next())
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.to_string())
    }
    /// 错误响应里的 code。
    pub fn code(&self) -> String {
        self.json()["error"]["code"].as_str().unwrap_or_default().to_string()
    }
}

impl Client {
    pub fn get(&self, path: &str) -> Resp {
        self.send("GET", path, None, &[])
    }
    pub fn post(&self, path: &str, body: Value) -> Resp {
        self.send("POST", path, Some(body), &[])
    }
    pub fn put(&self, path: &str, body: Value) -> Resp {
        self.send("PUT", path, Some(body), &[])
    }
    pub fn patch(&self, path: &str, body: Value) -> Resp {
        self.send("PATCH", path, Some(body), &[])
    }
    pub fn delete(&self, path: &str) -> Resp {
        self.send("DELETE", path, None, &[])
    }

    pub fn send(&self, method: &str, path: &str, body: Option<Value>, extra: &[(&str, &str)]) -> Resp {
        let url = if path.starts_with("http") { path.to_string() } else { format!("{}{}", self.base, path) };
        let mut headers: Vec<(String, String)> = Vec::new();
        match &self.auth {
            Auth::None => {}
            Auth::Bearer(k) => headers.push(("Authorization".into(), format!("Bearer {k}"))),
            Auth::Session { cookie, csrf } => {
                headers.push(("Cookie".into(), format!("artifact_session={cookie}")));
                headers.push(("X-CSRF-Token".into(), csrf.clone()));
                headers.push(("Origin".into(), self.origin.clone()));
            }
            Auth::Guest { name, value, csrf } => {
                headers.push(("Cookie".into(), format!("{name}={value}")));
                headers.push(("X-CSRF-Token".into(), csrf.clone()));
                headers.push(("Origin".into(), self.origin.clone()));
            }
        }
        for (k, v) in extra {
            headers.retain(|(h, _)| !h.eq_ignore_ascii_case(k));
            headers.push((k.to_string(), v.to_string()));
        }
        let mut req = ureq::http::Request::builder().method(method).uri(&url);
        for (k, v) in &headers {
            req = req.header(k, v);
        }
        let agent = http();
        let res = match body {
            Some(b) => {
                let req = req.header("Content-Type", "application/json").body(b.to_string()).unwrap();
                agent.run(req)
            }
            None => agent.run(req.body(()).unwrap()),
        }
        .unwrap_or_else(|e| panic!("{method} {url} 失败：{e}"));
        let status = res.status().as_u16();
        let headers = res
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_string()))
            .collect();
        let body = res.into_body().with_config().limit(256 << 20).read_to_vec().unwrap_or_default();
        Resp { status, headers, body }
    }

    /// 凭邀请链接加入。已登录的人以账号加入，匿名的人成为访客，返回访客身份的调用方。
    pub fn join(&self, id: &str, invite_url: &str, name: &str) -> (Client, serde_json::Value) {
        let token = invite_url.split("invite=").nth(1).expect("邀请链接").to_string();
        let token = token.replace("%3D", "=").replace("%2B", "+").replace("%2F", "/");
        let origin = [("Origin", self.origin.as_str())];
        let r = self.send("POST", &format!("/api/v1/artifacts/{id}/join"), Some(json!({"invite": token, "name": name})), &origin);
        assert_eq!(r.status, 200, "加入失败：{}", r.text());
        let v = r.json();
        let csrf = v["csrf"].as_str().unwrap_or_default().to_string();
        let me = match r.cookie(&format!("artg_{id}")) {
            Some(value) => Client { base: self.base.clone(), origin: self.origin.clone(), auth: Auth::Guest { name: format!("artg_{id}"), value, csrf } },
            None => self.clone(),
        };
        (me, v)
    }

    pub fn key(&self) -> &str {
        match &self.auth {
            Auth::Bearer(k) => k,
            _ => panic!("不是 Key"),
        }
    }

    /// 发布一个新 artifact，返回响应 JSON。
    pub fn publish(&self, body: Value) -> Value {
        let r = self.post("/api/v1/artifacts", body);
        assert_eq!(r.status, 201, "发布失败：{}", r.text());
        r.json()
    }

    /// 发布一个只有 index.html 的 artifact，返回 ID。
    pub fn publish_html(&self, html: &str) -> String {
        self.publish(json!({"files": {"index.html": html}}))["id"].as_str().unwrap().to_string()
    }
}

pub fn b64(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

impl Client {
    /// 这个调用方打开 `/a/{id}/raw` 时被带去的内容地址；没有权限时返回 None。
    pub fn content_url(&self, id: &str, query: &str) -> Option<String> {
        let r = self.get(&format!("/a/{id}/raw{query}"));
        if r.status != 302 {
            return None;
        }
        r.header("location").map(str::to_string)
    }

    /// 读取当前版本里某个文件的内容（以这个调用方的身份）。
    pub fn read_file(&self, id: &str, path: &str) -> Resp {
        // 内容地址按对外地址生成；仍从这台机器读取
        let base = self.content_url(id, "").expect("没有查看权限").replacen(&self.origin, &self.base, 1);
        self.get(&format!("{base}{path}"))
    }
}
