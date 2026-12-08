//! 多机：任意一台都能访问和发布，数据在机器之间同步；升级过程中新旧版本可以混在一个集群里。
//! 同步由 vps-cluster 完成，这里只验证业务结果，不测选主、故障切换（那是 vps-cluster 自己的测试）。

use acceptance::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SEED: &str = "5f1c9a7e3b2d4c6a8e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d";

fn go_binary() -> PathBuf {
    match std::env::var("ARTIFACTD_GO_BIN") {
        Ok(p) => PathBuf::from(p),
        Err(_) => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin/artifactd"),
    }
}

struct Machine {
    server: Server,
    cluster_addr: String,
    _dir: tempfile::TempDir,
}

fn machine(bin: PathBuf, id: &str, peers: &[&Machine]) -> Machine {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port().to_string();
    // 所有机器共用一个对外地址（实际部署是同一个域名），这里用第一台的地址
    let public = peers.first().map(|m| m.server.public_url.clone());
    let peers = peers.iter().map(|m| m.cluster_addr.clone()).collect::<Vec<_>>().join(",");
    let mut env = vec![
        ("NODE_ID", id),
        ("PUBLIC_HOST", "127.0.0.1"),
        ("CLUSTER_PORT", port.as_str()),
        ("CLUSTER_SEED", SEED),
        ("CLUSTER_PEERS", peers.as_str()),
    ];
    if let Some(u) = &public {
        env.push(("ARTIFACT_PUBLIC_URL", u.as_str()));
    }
    let mut server = Server::on(dir.path().to_path_buf(), bin, &env);
    server.spawn();
    Machine { server, cluster_addr: format!("127.0.0.1:{port}"), _dir: dir }
}

/// 等到条件成立（同步需要一点时间）。
fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < deadline, "等待超时：{what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn on(m: &Machine, c: &Client) -> Client {
    m.server.client(c.auth.clone())
}

fn shared_work(a: &Machine, b: &Machine) {
    // 在第二台（不是写节点）签发 Key、发布，第一台马上能看到
    let agent_b = b.server.agent();
    let id = agent_b
        .publish(json!({"files": {"index.html": "<p>从 B 发布</p>", "big.txt": "z".repeat(20_000)}}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let agent_a = on(a, &agent_b);
    eventually("A 看到 B 发布的 artifact", || agent_a.get(&format!("/api/v1/artifacts/{id}")).status == 200);
    for m in [a, b] {
        let r = m.server.anon().read_file(&id, "");
        assert!(r.text().contains("从 B 发布"), "{} 上读不到内容", m.server.url);
        assert_eq!(m.server.anon().read_file(&id, "big.txt").body.len(), 20_000);
    }

    // 在第一台更新，第二台看到新版本
    let r = agent_a.put(&format!("/api/v1/artifacts/{id}"), json!({"files": {"index.html": "<p>A 改的</p>"}}));
    assert_eq!(r.status, 200, "{}", r.text());
    eventually("B 看到新版本", || b.server.anon().read_file(&id, "").text().contains("A 改的"));

    // 共享数据：写在哪台都一样
    let decl = json!({"connections": {"tasks": "store"}}).to_string();
    let sid = agent_a.publish(json!({"files": {"index.html": "<script src=\"/_lib/art.js\"></script>", "artifact.json": decl}}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    eventually("B 看到共享页", || agent_b.get(&format!("/api/v1/artifacts/{sid}")).status == 200);
    let r = agent_b.post(&format!("/api/v1/artifacts/{sid}/connections/tasks/add"), json!({"args": {"title": "从 B 写"}}));
    assert_eq!(r.status, 200, "{}", r.text());
    let items = agent_a.get(&format!("/api/v1/artifacts/{sid}/connections/tasks")).json();
    assert_eq!(items["items"][0]["title"], "从 B 写");

    // 一台上登录，另一台上会话也有效
    let session = a.server.admin();
    assert_eq!(on(b, &session).get("/api/admin/me").json()["user"]["name"], ADMIN);
}

#[test]
fn two_machines_share_artifacts_data_and_logins() {
    let a = machine(binary(), "a", &[]);
    let b = machine(binary(), "b", &[&a]);
    shared_work(&a, &b);
}

#[test]
fn old_writer_with_new_follower_during_upgrade() {
    let a = machine(go_binary(), "a", &[]);
    let b = machine(binary(), "b", &[&a]);
    shared_work(&a, &b);
}

#[test]
fn new_writer_with_old_follower_during_upgrade() {
    let a = machine(binary(), "a", &[]);
    let b = machine(go_binary(), "b", &[&a]);
    shared_work(&a, &b);
}

#[test]
fn command_line_refuses_writes_in_cluster_mode() {
    let a = machine(binary(), "a", &[]);
    let out = a.server.cli(&["user", "add", "kim"]);
    assert!(!out.status.success(), "集群模式下命令行不能直接写");
    assert!(!a.server.cli(&["user", "list"]).status.success(), "user 整个命令在集群模式下都交给后台");
    assert!(a.server.cli(&["content-key"]).status.success(), "只读命令照常");
}
