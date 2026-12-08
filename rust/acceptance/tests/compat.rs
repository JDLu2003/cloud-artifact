//! 换程序接管数据：一个版本写下的数据，另一个版本直接打开就能用。
//! 两个方向都测：升级（Go 版写、被测程序读）和回退（被测程序写、Go 版读）。
//! 参照程序由 `ARTIFACTD_GO_BIN` 指定，默认是仓库里的 `bin/artifactd`。

use acceptance::s3::FakeS3;
use acceptance::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn go_binary() -> PathBuf {
    match std::env::var("ARTIFACTD_GO_BIN") {
        Ok(p) => PathBuf::from(p),
        Err(_) => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin/artifactd"),
    }
}

/// 第一个程序留下的、第二个程序必须认得的东西。
struct Fixture {
    agent_key: String,
    session: Client,
    alice_key: String,
    guest: Client,
    public: String,
    private: String,
    history: String,
    shared: String,
}

fn populate(s: &Server) -> Fixture {
    let admin = s.admin();
    admin.put("/api/admin/settings", json!({"quota_artifacts": 77, "cdn_allowlist": ["https://cdn.example.com"]}));
    let agent = s.agent();
    let alice = s.key_for(&s.user("alice"));

    let public = agent.publish(json!({"title": "公开", "visibility": "public", "files": {
        "index.html": "<title>公开</title><p>公开内容</p>", "img/a.png": {"content": b64(b"PNG1"), "encoding": "base64"}
    }}))["id"].as_str().unwrap().to_string();
    let private = alice.publish(json!({"visibility": "private", "files": {"doc.md": "# 私有文档\n\n正文"}}))["id"].as_str().unwrap().to_string();

    let history = agent.publish(json!({"message": "一", "files": {"index.html": "<p>第一版</p>", "keep.css": "a{}"}}))["id"].as_str().unwrap().to_string();
    agent.put(&format!("/api/v1/artifacts/{history}"), json!({"message": "二", "files": {"index.html": "<p>第二版</p>"}}));
    agent.post(&format!("/api/v1/artifacts/{history}/edits"), json!({"edits": [{"old_str": "第二版", "new_str": "第三版"}]}));

    let decl = json!({"connections": {"tasks": "store", "inbox": "inbox", "votes": {"use": "store", "do": {"set": "guest"}}}});
    let shared = agent.publish(json!({"files": {
        "index.html": "<title>共享</title><script src=\"/_lib/art.js\"></script>", "artifact.json": decl.to_string()
    }}))["id"].as_str().unwrap().to_string();
    for t in ["甲", "乙"] {
        agent.post(&format!("/api/v1/artifacts/{shared}/connections/tasks/add"), json!({"args": {"title": t}}));
    }
    agent.post(&format!("/api/v1/artifacts/{shared}/connections/inbox/deliver"), json!({"args": {"text": "待办"}}));
    let inv = agent.post(&format!("/api/v1/artifacts/{shared}/participants"), json!({"guest": true})).json();
    let (guest, _) = s.anon().join(&shared, inv["url"].as_str().unwrap(), "访客林");
    guest.post(&format!("/api/v1/artifacts/{shared}/connections/votes/set"), json!({"args": {"key": "me", "choice": "B"}}));

    Fixture {
        agent_key: agent.key().to_string(),
        session: s.login("alice", "alice-password-1"),
        alice_key: alice.key().to_string(),
        guest,
        public,
        private,
        history,
        shared,
    }
}

fn verify(s: &Server, f: &Fixture) {
    let with = |c: &Client| s.client(c.auth.clone());
    let agent = s.client(Auth::Bearer(f.agent_key.clone()));
    let alice = s.client(Auth::Bearer(f.alice_key.clone()));

    // Key、登录会话、访客身份都还有效
    assert_eq!(agent.get("/api/v1/me").json()["user"]["name"], ADMIN);
    assert_eq!(with(&f.session).get("/api/admin/me").json()["user"]["name"], "alice");
    assert_eq!(with(&f.guest).get(&format!("/api/v1/artifacts/{}/connections/me", f.shared)).json()["name"], "访客林");
    s.login(ADMIN, ADMIN_PASSWORD);

    // 设置
    let st = s.admin().get("/api/admin/settings").json()["settings"].clone();
    assert_eq!(st["quota_artifacts"], 77);
    assert_eq!(st["cdn_allowlist"], json!(["https://cdn.example.com"]));

    // 内容和可见性
    let reader = s.anon();
    assert!(reader.read_file(&f.public, "").text().contains("公开内容"));
    assert_eq!(reader.read_file(&f.public, "img/a.png").body, b"PNG1");
    assert_eq!(reader.get(&format!("/a/{}", f.private)).status, 404);
    assert!(alice.get(&format!("/api/v1/artifacts/{}/versions/1/files/doc.md", f.private)).text().contains("私有文档"));
    assert!(reader.get("/").text().contains("公开"));
    let found = alice.get("/api/v1/artifacts?q=%E7%A7%81%E6%9C%89").json();
    assert_eq!(found["items"].as_array().unwrap().len(), 1, "检索索引可用");

    // 历史版本、未改动的文件、对比
    let h = &f.history;
    assert_eq!(agent.get(&format!("/api/v1/artifacts/{h}/versions")).json()["versions"].as_array().unwrap().len(), 3);
    assert_eq!(agent.get(&format!("/api/v1/artifacts/{h}/versions/1/files/index.html")).text(), "<p>第一版</p>");
    assert_eq!(agent.get(&format!("/api/v1/artifacts/{h}/versions/3/files/keep.css")).text(), "a{}", "沿用旧版本的文件");
    let d = agent.get(&format!("/api/v1/artifacts/{h}/diff?from=1&to=3&format=unified")).text();
    assert!(d.contains("+<p>第三版</p>"));
    assert!(reader.get(&s.admin().content_url(h, "?v=1").unwrap()).text().contains("第一版"), "旧签名规则一致");

    // 继续在旧数据上工作：新版本号接着排，新记录编号接着排，事件序号连续
    let r = agent.put(&format!("/api/v1/artifacts/{h}"), json!({"base_version": 3, "files": {"index.html": "<p>第四版</p>"}}));
    assert_eq!(r.json()["version"], 4, "{}", r.text());
    let sh = &f.shared;
    let tasks = agent.get(&format!("/api/v1/artifacts/{sh}/connections/tasks")).json();
    assert_eq!(tasks["items"].as_array().unwrap().len(), 2);
    let max_id = tasks["items"].as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).max().unwrap();
    let added = agent.post(&format!("/api/v1/artifacts/{sh}/connections/tasks/add"), json!({"args": {"title": "丙"}})).json();
    assert!(added["result"]["item"]["id"].as_i64().unwrap() > max_id);
    let evs = agent.get(&format!("/api/v1/artifacts/{sh}/events?since=0")).json();
    let seqs: Vec<i64> = evs["events"].as_array().unwrap().iter().map(|e| e["seq"].as_i64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "事件序号连续：{seqs:?}");
    assert_eq!(agent.get("/api/v1/inbox").json()["items"].as_array().unwrap().len(), 1);
    let votes = agent.get(&format!("/api/v1/artifacts/{sh}/connections/votes")).json();
    assert_eq!(votes["items"][0]["choice"], "B");
    let v: Value = with(&f.guest).post(&format!("/api/v1/artifacts/{sh}/connections/votes/set"), json!({"args": {"key": "me", "choice": "C"}})).json();
    assert!(v["seq"].as_i64().is_some(), "访客可以继续写：{v}");

    // 审计日志接着记
    let audit = s.admin().get("/api/admin/audit").json();
    assert!(audit["total"].as_i64().unwrap() > 5);
}

fn takeover(first: PathBuf, second: PathBuf, extra: &[(&str, &str)]) {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Server::on(dir.path().to_path_buf(), first, extra);
    a.spawn();
    let f = populate(&a);
    a.stop();
    let mut b = Server::on(dir.path().to_path_buf(), second, extra);
    b.spawn();
    verify(&b, &f);
}

#[test]
fn upgrade_takes_over_local_data() {
    takeover(go_binary(), binary(), &[]);
}

#[test]
fn rollback_takes_over_local_data() {
    takeover(binary(), go_binary(), &[]);
}

#[test]
fn upgrade_takes_over_object_storage_data() {
    let s3 = FakeS3::start();
    let env = s3.env();
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    takeover(go_binary(), binary(), &pairs);
}

#[test]
fn rollback_takes_over_object_storage_data() {
    let s3 = FakeS3::start();
    let env = s3.env();
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    takeover(binary(), go_binary(), &pairs);
}
