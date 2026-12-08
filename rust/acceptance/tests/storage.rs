//! 文件存在对象存储（R2）时：发布写入存储，读者经 Worker 直接拿到内容，回收后存储里也清理掉。

use acceptance::s3::FakeS3;
use acceptance::*;
use serde_json::{Value, json};
use std::process::Command;

/// 用仓库里的 Worker 代码，从对象存储里取一个内容地址。
fn via_worker(s3: &FakeS3, content_key: &str, url: &str) -> Value {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("worker-run.mjs");
    let out = Command::new("node").arg(script).arg(&s3.root).arg(content_key).arg(url).output().expect("需要 node");
    assert!(out.status.success(), "Worker 出错：{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn start(s3: &FakeS3) -> Server {
    let env: Vec<(&str, String)> = s3.env();
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    Server::start_with(&pairs)
}

#[test]
fn published_files_go_to_object_storage_and_the_worker_serves_them() {
    let s3 = FakeS3::start();
    let s = start(&s3);
    let agent = s.agent();
    let id = agent
        .publish(json!({"files": {"index.html": "<title>R2</title><p>经 Worker</p>", "img/a.png": {"content": b64(b"PNGDATA"), "encoding": "base64"}}}))
        ["id"].as_str().unwrap().to_string();

    let keys = s3.keys();
    assert!(keys.iter().any(|k| k == &format!("{id}/v1/index.html")), "文件按 artifact/版本/路径存放：{keys:?}");
    assert!(!s.data.join("blobs").join(&id).exists(), "配置存储后不再写本机");

    let key = String::from_utf8(s.cli(&["content-key"]).stdout).unwrap().trim().to_string();
    let r = via_worker(&s3, &key, &format!("https://content.example/c/{id}/v1/-/"));
    assert_eq!(r["status"], 200, "{r}");
    assert!(r["body"].as_str().unwrap().contains("经 Worker"));
    assert!(r["headers"]["content-security-policy"].as_str().unwrap().starts_with("sandbox"));
    let img = via_worker(&s3, &key, &format!("https://content.example/c/{id}/v1/-/img/a.png"));
    assert_eq!(img["status"], 200);
    assert_eq!(img["body"], "PNGDATA");

    // 服务端自己也能提供同样的内容
    assert!(s.anon().read_file(&id, "").text().contains("经 Worker"));
}

#[test]
fn the_worker_enforces_the_same_access_rules() {
    let s3 = FakeS3::start();
    let s = start(&s3);
    let agent = s.agent();
    let key = String::from_utf8(s.cli(&["content-key"]).stdout).unwrap().trim().to_string();
    let private = agent.publish(json!({"visibility": "private", "files": {"index.html": "<p>私有</p>"}}))["id"].as_str().unwrap().to_string();
    let r = via_worker(&s3, &key, &format!("https://content.example/c/{private}/v1/-/index.html"));
    assert_eq!(r["status"], 403, "私有的不签名打不开");
    let signed = s.admin().content_url(&private, "").unwrap();
    let path = &signed[signed.find("/c/").unwrap()..];
    let r = via_worker(&s3, &key, &format!("https://content.example{path}"));
    assert_eq!(r["status"], 200, "服务端签的令牌 Worker 认可：{r}");

    let id = agent.publish_html("<p>旧</p>");
    agent.put(&format!("/api/v1/artifacts/{id}"), json!({"files": {"index.html": "<p>新</p>"}}));
    let old = via_worker(&s3, &key, &format!("https://content.example/c/{id}/v1/-/index.html"));
    assert_eq!(old["status"], 403, "旧版本不签名打不开");
    let cur = via_worker(&s3, &key, &format!("https://content.example/c/{id}/v2/-/"));
    assert!(cur["body"].as_str().unwrap().contains("新"));

    agent.patch(&format!("/api/v1/artifacts/{id}"), json!({"visibility": "private"}));
    let r = via_worker(&s3, &key, &format!("https://content.example/c/{id}/v2/-/index.html"));
    assert_eq!(r["status"], 403, "改成私有后 Worker 立即拒绝");

    agent.patch(&format!("/api/v1/artifacts/{id}"), json!({"visibility": "unlisted"}));
    agent.delete(&format!("/api/v1/artifacts/{id}"));
    let r = via_worker(&s3, &key, &format!("https://content.example/c/{id}/v2/-/index.html"));
    assert_eq!(r["status"], 403, "删除后 Worker 立即拒绝");
}

#[test]
fn settings_reach_the_worker_and_purge_cleans_storage() {
    let s3 = FakeS3::start();
    let s = start(&s3);
    let admin = s.admin();
    admin.put("/api/admin/settings", json!({"cdn_allowlist": ["https://cdn.example.com"]}));
    let key = String::from_utf8(s.cli(&["content-key"]).stdout).unwrap().trim().to_string();
    let agent = s.agent();
    let id = agent.publish_html("<p>x</p>");
    let r = via_worker(&s3, &key, &format!("https://content.example/c/{id}/v1/-/"));
    assert!(r["headers"]["content-security-policy"].as_str().unwrap().contains("https://cdn.example.com"), "{r}");

    admin.delete(&format!("/api/admin/artifacts/{id}"));
    admin.delete(&format!("/api/admin/artifacts/{id}/purge"));
    admin.post("/api/admin/gc", json!({}));
    let left: Vec<String> = s3.keys().into_iter().filter(|k| k.contains(&id)).collect();
    assert!(left.is_empty(), "彻底删除并清理后不留对象：{left:?}");
}
