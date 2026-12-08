//! agent 发布、更新、局部编辑、查看版本和回滚。

use acceptance::*;
use serde_json::json;

#[test]
fn publish_gives_a_link_that_shows_the_page() {
    let s = Server::start();
    let agent = s.agent();
    let r = agent.publish(json!({
        "title": "迁移方案", "description": "步骤与回滚预案", "message": "初版",
        "files": {
            "index.html": "<title>迁移方案</title><h1>你好</h1><img src=\"img/a.png\" alt=\"图\">",
            "img/a.png": {"content": b64(b"\x89PNG\r\n\x1a\nfake"), "encoding": "base64"},
        }
    }));
    let id = r["id"].as_str().unwrap();
    assert_eq!(r["version"], 1);
    assert_eq!(r["created"], true);
    assert_eq!(r["entry"], "index.html");
    assert_eq!(r["kind"], "html");
    assert_eq!(r["files"], 2);
    assert_eq!(r["visibility"], "unlisted", "默认持链接可看");
    assert_eq!(r["url"], format!("{}/a/{id}", s.url));

    let reader = s.anon();
    assert_eq!(reader.get(&format!("/a/{id}")).status, 200);
    let page = reader.read_file(id, "");
    assert_eq!(page.status, 200);
    assert!(page.text().contains("<h1>你好</h1>"));
    let img = reader.read_file(id, "img/a.png");
    assert_eq!(img.body, b"\x89PNG\r\n\x1a\nfake");
    assert_eq!(img.header("content-type"), Some("image/png"));
}

#[test]
fn title_and_entry_are_inferred() {
    let s = Server::start();
    let agent = s.agent();
    let r = agent.publish(json!({"files": {"index.html": "<html><head><title>季度报告</title></head><body>x</body></html>"}}));
    assert_eq!(r["title"], "季度报告");

    let r = agent.publish(json!({"files": {"notes.md": "# 会议纪要\n\n内容"}}));
    assert_eq!(r["title"], "会议纪要");
    assert_eq!(r["entry"], "notes.md");
    assert_eq!(r["kind"], "markdown");

    let r = agent.publish(json!({"files": {"README.md": "---\ntitle: 前言标题\n---\n# 正文标题\n"}}));
    assert_eq!(r["title"], "前言标题", "front matter 优先");
    assert_eq!(r["entry"], "README.md");

    let r = agent.publish(json!({"files": {"index.svg": "<svg xmlns=\"http://www.w3.org/2000/svg\"><text>图</text></svg>"}}));
    assert_eq!(r["entry"], "index.svg");

    let r = agent.post("/api/v1/artifacts", json!({"files": {"a.css": "body{}"}}));
    assert_eq!(r.status, 400, "没有可作为入口的页面");
}

#[test]
fn multipart_upload_works_like_json() {
    let s = Server::start();
    let agent = s.agent();
    let boundary = "XyZ123";
    let body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"meta\"\r\n\r\n{{\"title\":\"表单上传\"}}\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"file:index.html\"; filename=\"index.html\"\r\n\r\n<p>多部分</p>\r\n\
         --{b}--\r\n",
        b = boundary
    );
    let url = format!("{}/api/v1/artifacts", s.url);
    let req = ureq::http::Request::post(&url)
        .header("Authorization", format!("Bearer {}", agent.key()))
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(body)
        .unwrap();
    let agent_http: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut res = agent_http.run(req).unwrap();
    assert_eq!(res.status(), 201);
    let v: serde_json::Value = res.body_mut().read_json().unwrap();
    assert_eq!(v["title"], "表单上传");
    let id = v["id"].as_str().unwrap();
    assert!(s.anon().read_file(id, "").text().contains("多部分"));
}

#[test]
fn update_merges_replaces_and_deletes_files() {
    let s = Server::start();
    let agent = s.agent();
    let id = agent.publish(json!({"files": {"index.html": "<p>一</p>", "a.css": "a{}", "b.css": "b{}"}}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/api/v1/artifacts/{id}");

    // 合并：只换传入的文件，null 表示删除
    let r = agent.put(&path, json!({"files": {"index.html": "<p>二</p>", "b.css": null}, "message": "第二版"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["version"], 2);
    assert_eq!(r.json()["created"], false);
    let files = file_paths(&agent, &id);
    assert_eq!(files, vec!["a.css", "index.html"]);

    // 整体替换
    let r = agent.put(&path, json!({"mode": "replace", "files": {"index.html": "<p>三</p>"}}));
    assert_eq!(r.json()["version"], 3);
    assert_eq!(file_paths(&agent, &id), vec!["index.html"]);

    // 内容没变时不产生新版本
    let r = agent.put(&path, json!({"files": {"index.html": "<p>三</p>"}}));
    assert_eq!(r.json()["unchanged"], true);
    assert_eq!(r.json()["version"], 3);
}

#[test]
fn stale_base_version_is_rejected() {
    let s = Server::start();
    let agent = s.agent();
    let id = agent.publish_html("<p>一</p>");
    let path = format!("/api/v1/artifacts/{id}");
    assert_eq!(agent.put(&path, json!({"base_version": 1, "files": {"index.html": "<p>二</p>"}})).status, 200);
    let r = agent.put(&path, json!({"base_version": 1, "files": {"index.html": "<p>别人的修改</p>"}}));
    assert_eq!(r.status, 409);
    assert_eq!(r.code(), "conflict");
    assert_eq!(r.json()["error"]["data"]["current_version"], 2);
    assert!(s.anon().read_file(&id, "").text().contains("二"));
}

#[test]
fn partial_edits_apply_all_or_nothing() {
    let s = Server::start();
    let agent = s.agent();
    let id = agent.publish(json!({"files": {"index.html": "<h2>背景</h2><p>降低了 60%</p>", "a.md": "甲乙甲"}}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/api/v1/artifacts/{id}/edits");

    let r = agent.post(&path, json!({"base_version": 1, "message": "修正数字", "edits": [
        {"path": "index.html", "old_str": "降低了 60%", "new_str": "降低了 58%"},
        {"old_str": "<h2>背景</h2>", "new_str": "<h2>原因</h2>"},
    ]}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["version"], 2);
    let html = s.anon().read_file(&id, "").text();
    assert!(html.contains("降低了 58%") && html.contains("<h2>原因</h2>"));

    // 第二条不唯一：整批失败，不产生新版本
    let r = agent.post(&path, json!({"edits": [
        {"old_str": "原因", "new_str": "缘由"},
        {"path": "a.md", "old_str": "甲", "new_str": "丙"},
    ]}));
    assert_eq!(r.status, 422);
    assert_eq!(r.code(), "edit_failed");
    // 文档约定 index 是请求里出错的那一条。Go 版给的是同一文件内的序号（这里会是 0），见 docs/rust-rewrite.md。
    assert_eq!(r.json()["error"]["data"]["index"], 1);

    let r = agent.post(&path, json!({"edits": [{"old_str": "不存在的文字", "new_str": "x"}]}));
    assert_eq!(r.status, 422);
    assert_eq!(agent.get(&format!("/api/v1/artifacts/{id}")).json()["current_version"], 2);
}

#[test]
fn metadata_changes_do_not_create_versions() {
    let s = Server::start();
    let agent = s.agent();
    let id = agent.publish_html("<title>旧标题</title>");
    let r = agent.patch(&format!("/api/v1/artifacts/{id}"), json!({"title": "新标题", "description": "说明", "visibility": "public"}));
    assert_eq!(r.status, 200, "{}", r.text());
    let a = agent.get(&format!("/api/v1/artifacts/{id}")).json();
    assert_eq!(a["title"], "新标题");
    assert_eq!(a["description"], "说明");
    assert_eq!(a["visibility"], "public");
    assert_eq!(a["current_version"], 1);
}

#[test]
fn versions_files_diff_and_restore() {
    let s = Server::start();
    let agent = s.agent();
    let id = agent.publish(json!({"message": "初版", "files": {"index.html": "<p>第一行</p>\n"}}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/v1/artifacts/{id}");
    agent.put(&base, json!({"message": "改字", "files": {"index.html": "<p>第二行</p>\n"}}));

    let vs = agent.get(&format!("{base}/versions")).json();
    let items = vs["versions"].as_array().expect("versions");
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|v| v["message"] == "初版"));

    let v1 = agent.get(&format!("{base}/versions/1")).json();
    assert_eq!(v1["version"]["number"], 1);
    assert_eq!(v1["files"][0]["path"], "index.html");
    let latest = agent.get(&format!("{base}/versions/latest")).json();
    assert_eq!(latest["version"]["number"], 2);

    let f = agent.get(&format!("{base}/versions/1/files/index.html"));
    assert_eq!(f.text(), "<p>第一行</p>\n");

    let d = agent.get(&format!("{base}/diff?from=1&to=2"));
    assert_eq!(d.status, 200);
    let u = agent.get(&format!("{base}/diff?from=1&to=2&format=unified")).text();
    assert!(u.contains("-<p>第一行</p>") && u.contains("+<p>第二行</p>"), "{u}");

    let r = agent.post(&format!("{base}/restore"), json!({"version": 1}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["version"], 3);
    assert!(s.anon().read_file(&id, "").text().contains("第一行"));
    assert_eq!(agent.get(&format!("{base}/versions")).json()["versions"].as_array().unwrap().len(), 3, "历史不改写");
}

#[test]
fn list_search_and_trash() {
    let s = Server::start();
    let agent = s.agent();
    let a = agent.publish(json!({"title": "缓存迁移", "files": {"index.html": "<p>Redis</p>"}}))["id"].as_str().unwrap().to_string();
    let _b = agent.publish(json!({"title": "季度报表", "files": {"index.html": "<p>营收</p>"}}));

    let all = agent.get("/api/v1/artifacts").json();
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    let hit = agent.get("/api/v1/artifacts?q=%E7%BC%93%E5%AD%98").json();
    let items = hit["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], a.as_str());

    assert_eq!(agent.delete(&format!("/api/v1/artifacts/{a}")).status, 200);
    assert_eq!(agent.get("/api/v1/artifacts").json()["items"].as_array().unwrap().len(), 1);
    let trash = agent.get("/api/v1/artifacts?deleted=1").json();
    assert_eq!(trash["items"].as_array().unwrap().len(), 1);
    assert_eq!(s.anon().get(&format!("/a/{a}")).status, 404, "回收站里的读者看不到");
    let r = agent.put(&format!("/api/v1/artifacts/{a}"), json!({"files": {"index.html": "x"}}));
    assert_eq!(r.status, 410);
    assert_eq!(r.code(), "deleted");
}

#[test]
fn bad_paths_and_types_are_rejected() {
    let s = Server::start();
    let agent = s.agent();
    for bad in ["../x.html", "/abs.html", ".hidden/a.html", "a//b.html", "a?.html"] {
        let r = agent.post("/api/v1/artifacts", json!({"files": {"index.html": "x", bad: "y"}}));
        assert_eq!(r.status, 400, "{bad} 应被拒绝：{}", r.text());
    }
    let r = agent.post("/api/v1/artifacts", json!({"files": {
        "index.html": "x", "tool.exe": {"content": b64(&[0u8, 159, 146, 150, 0, 1, 2]), "encoding": "base64"}
    }}));
    assert_eq!(r.status, 415);
    assert_eq!(r.code(), "bad_type");
}

#[test]
fn check_reports_without_saving() {
    let s = Server::start();
    let agent = s.agent();
    let r = agent.post("/api/v1/check", json!({"files": {"index.html": "<p>随着人工智能技术的飞速发展，我们对系统进行了全方位的优化，这段文字足够长。</p><img src=\"missing.png\">"}}));
    assert_eq!(r.status, 200);
    let v = r.json();
    assert_eq!(v["entry"], "index.html");
    let rules: Vec<&str> = v["warnings"].as_array().unwrap().iter().map(|w| w["rule"].as_str().unwrap()).collect();
    for want in ["missing-file", "missing-title", "zh-buzzword", "zh-grand-opener"] {
        assert!(rules.contains(&want), "缺少 {want}：{rules:?}");
    }
    assert!(v["summary"]["error"].as_i64().unwrap() >= 1);
    assert_eq!(agent.get("/api/v1/artifacts").json()["items"].as_array().unwrap().len(), 0, "检查不保存");

    let rules = agent.get("/api/v1/check/rules").json();
    let buzz = rules["rules"].as_array().unwrap().iter().find(|r| r["id"] == "zh-buzzword").expect("zh-buzzword");
    assert!(buzz["words"].as_array().unwrap().iter().any(|w| w == "赋能"));

    // 发布时也返回同样的检查结果
    let p = agent.publish(json!({"files": {"index.html": "<img src=\"missing.png\">"}}));
    assert!(p["warnings"].as_array().unwrap().iter().any(|w| w["rule"] == "missing-file"));
}

fn file_paths(agent: &Client, id: &str) -> Vec<String> {
    let a = agent.get(&format!("/api/v1/artifacts/{id}")).json();
    let mut out: Vec<String> = a["files"].as_array().expect("files").iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
    out.sort();
    out
}
