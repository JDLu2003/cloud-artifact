//! 页面里的共享数据：声明连接、按角色读写、参与者和邀请、事件、交给 agent 的事项。

use acceptance::*;
use serde_json::{Value, json};

const PAGE: &str = "<title>清单</title><script src=\"/_lib/art.js\"></script><art-list connection=\"tasks\"></art-list>";

fn publish_with(agent: &Client, visibility: &str, decl: Value) -> String {
    agent
        .publish(json!({"visibility": visibility, "files": {"index.html": PAGE, "artifact.json": decl.to_string()}}))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn act(c: &Client, id: &str, conn: &str, action: &str, args: Value) -> serde_json::Value {
    let r = c.post(&format!("/api/v1/artifacts/{id}/connections/{conn}/{action}"), json!({"args": args}));
    assert_eq!(r.status, 200, "{conn}.{action} 失败：{}", r.text());
    r.json()
}

fn items(c: &Client, id: &str, conn: &str) -> Vec<Value> {
    let r = c.get(&format!("/api/v1/artifacts/{id}/connections/{conn}"));
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()["items"].as_array().unwrap().clone()
}

#[test]
fn declaration_errors_reject_the_publish() {
    let s = Server::start();
    let agent = s.agent();
    let r = agent.post(
        "/api/v1/artifacts",
        json!({"files": {"index.html": PAGE, "artifact.json": json!({"connections": {"tasks": "stor"}}).to_string()}}),
    );
    assert_eq!(r.status, 400);
    assert_eq!(r.code(), "bad_declaration");
    assert!(r.text().contains("store"), "提示最接近的正确写法：{}", r.text());

    let r = agent.post("/api/v1/artifacts", json!({"files": {"index.html": PAGE}}));
    let rules: Vec<String> = r.json()["warnings"].as_array().unwrap().iter().map(|w| w["rule"].as_str().unwrap().to_string()).collect();
    assert!(rules.contains(&"missing-declaration".to_string()), "用了连接却没声明：{rules:?}");
}

#[test]
fn describe_lists_connections_actions_and_my_rights() {
    let s = Server::start();
    let agent = s.agent();
    let id = publish_with(&agent, "unlisted", json!({"connections": {"tasks": "store", "inbox": "inbox"}}));
    let d = agent.get(&format!("/api/v1/artifacts/{id}/connections")).json();
    let text = d.to_string();
    for want in ["tasks", "inbox", "add", "deliver", "owner"] {
        assert!(text.contains(want), "自描述里缺少 {want}：{text}");
    }
    let me = agent.get(&format!("/api/v1/artifacts/{id}/connections/me")).json();
    assert_eq!(me["role"], "owner");
}

#[test]
fn describe_shows_what_the_author_wrote_about_a_connection() {
    let s = Server::start();
    let agent = s.agent();
    let about = "需求审批。key 是需求代号，decision 为 yes 或 no";
    let id = publish_with(&agent, "unlisted", json!({"connections": {"approvals": {"use": "store", "about": about}, "tasks": "store"}}));
    let d = agent.get(&format!("/api/v1/artifacts/{id}/connections")).json();
    let find = |n: &str| d["connections"].as_array().unwrap().iter().find(|c| c["name"] == n).unwrap().clone();
    assert_eq!(find("approvals")["about"], about);
    assert!(find("tasks").get("about").is_none(), "没写说明时输出不变");
    let out = run_skill(&s, &agent, &["describe", &id]);
    assert_eq!(out.matches(&format!("说明：{about}")).count(), 1, "{out}");

    for bad in [json!(3), json!("长".repeat(501))] {
        let decl = json!({"connections": {"a": {"use": "store", "about": bad}}});
        let r = agent.post("/api/v1/artifacts", json!({"files": {"index.html": PAGE, "artifact.json": decl.to_string()}}));
        assert!(r.status == 400 || r.status == 422, "{}", r.text());
        assert!(r.text().contains("about"));
    }
}

/// 说明书里的做法：只关心过程时反复写同一个 key，记录只有一条，每次写入仍有事件。
#[test]
fn writing_one_key_repeatedly_keeps_one_record_and_every_event() {
    let s = Server::start();
    let agent = s.agent();
    let id = publish_with(&agent, "unlisted", json!({"connections": {"clicks": {"use": "store", "limit": 1}}}));
    for x in 1..=5 {
        act(&agent, &id, "clicks", "set", json!({"key": "last", "x": x}));
    }
    let list = items(&agent, &id, "clicks");
    assert_eq!((list.len(), list[0]["x"].as_i64()), (1, Some(5)));
    let out = run_skill(&s, &agent, &["watch", &id, "--include-agent"]);
    assert_eq!(out.lines().filter(|l| l.contains("clicks.set")).count(), 5, "{out}");
}

/// 运行技能脚本，返回标准输出。
fn run_skill(s: &Server, key: &Client, args: &[&str]) -> String {
    let home = tempfile::tempdir().unwrap();
    let o = std::process::Command::new("python3")
        .arg("-B")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../skill/artifact/scripts/artifact.py"))
        .args(args)
        .envs([("ARTIFACT_SERVER", s.url.as_str()), ("ARTIFACT_API_KEY", key.key()), ("ARTIFACT_NO_PROXY", "1")])
        .env("ARTIFACT_CONFIG_DIR", home.path())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn store_records_carry_author_and_follow_roles() {
    let s = Server::start();
    let owner = s.agent();
    let id = publish_with(&owner, "unlisted", json!({"connections": {"tasks": "store"}}));

    let added = act(&owner, &id, "tasks", "add", json!({"title": "校对"}));
    let rid = added["result"]["item"]["id"].as_i64().unwrap();
    assert!(added["seq"].as_i64().unwrap() >= 1);
    act(&owner, &id, "tasks", "update", json!({"id": rid, "done": true}));
    let list = items(&owner, &id, "tasks");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["title"], "校对");
    assert_eq!(list[0]["done"], true);
    assert_eq!(list[0]["_by"]["name"].is_string(), true);
    assert!(list[0]["_at"].as_i64().unwrap() > 1_700_000_000);

    // 字段名不能以下划线开头
    let r = owner.post(&format!("/api/v1/artifacts/{id}/connections/tasks/add"), json!({"args": {"_by": "伪造"}}));
    assert_eq!(r.status, 400);

    // 没加入的读者能读，不能写
    let reader = s.anon();
    assert_eq!(items(&reader, &id, "tasks").len(), 1);
    let r = reader.post(&format!("/api/v1/artifacts/{id}/connections/tasks/add"), json!({"args": {"title": "x"}}));
    assert_eq!(r.status, 403, "{}", r.text());

    // 别的账号的 agent 也一样：不是参与者就不能写
    let bob = s.key_for(&s.user("bob"));
    let r = bob.post(&format!("/api/v1/artifacts/{id}/connections/tasks/add"), json!({"args": {"title": "x"}}));
    assert_eq!(r.status, 403);

    // 加为成员后可以写，但 clear 仍只属于所有者
    let r = owner.post(&format!("/api/v1/artifacts/{id}/participants"), json!({"user": "bob", "role": "member"}));
    assert_eq!(r.status, 200, "{}", r.text());
    act(&bob, &id, "tasks", "add", json!({"title": "bob 的"}));
    let r = bob.post(&format!("/api/v1/artifacts/{id}/connections/tasks/clear"), json!({"args": {}}));
    assert_eq!(r.status, 403);
    act(&owner, &id, "tasks", "clear", json!({}));
    assert!(items(&owner, &id, "tasks").is_empty());
}

#[test]
fn set_me_keeps_one_record_per_person_and_author_rule_protects_others() {
    let s = Server::start();
    let owner = s.agent();
    let id = publish_with(
        &owner,
        "unlisted",
        json!({"connections": {"signups": {"use": "store", "do": {"set": "guest", "remove": "author"}}}}),
    );
    let inv = owner.post(&format!("/api/v1/artifacts/{id}/participants"), json!({"guest": true}));
    assert_eq!(inv.status, 200, "{}", inv.text());
    let url = inv.json()["url"].as_str().unwrap().to_string();

    let (lin, joined) = s.anon().join(&id, &url, "林");
    assert_eq!(joined["me"]["name"], "林");
    assert_eq!(joined["me"]["role"], "guest");
    let (wang, _) = s.anon().join(&id, &url, "王");

    act(&lin, &id, "signups", "set", json!({"key": "me", "choice": "A"}));
    act(&lin, &id, "signups", "set", json!({"key": "me", "choice": "B"}));
    act(&wang, &id, "signups", "set", json!({"key": "me", "choice": "A"}));
    let list = items(&owner, &id, "signups");
    assert_eq!(list.len(), 2, "每人一条：{list:?}");
    let lin_rec = list.iter().find(|r| r["_by"]["name"] == "林").unwrap();
    assert_eq!(lin_rec["choice"], "B");

    // 只有作者本人（和所有者）能删
    let rid = lin_rec["id"].as_i64().unwrap();
    let r = wang.post(&format!("/api/v1/artifacts/{id}/connections/signups/remove"), json!({"args": {"id": rid}}));
    assert_eq!(r.status, 403);
    act(&lin, &id, "signups", "remove", json!({"id": rid}));
    assert_eq!(items(&owner, &id, "signups").len(), 1);

    // 访客写入需要 CSRF 令牌
    let mut no_csrf = lin.clone();
    if let Auth::Guest { csrf, .. } = &mut no_csrf.auth {
        *csrf = "wrong".into();
    }
    let r = no_csrf.post(&format!("/api/v1/artifacts/{id}/connections/signups/set"), json!({"args": {"key": "me"}}));
    assert_eq!(r.status, 403);
}

#[test]
fn private_artifacts_open_for_participants_and_invite_holders_only() {
    let s = Server::start();
    let owner = s.agent();
    let id = publish_with(&owner, "private", json!({"connections": {"tasks": "store"}}));
    assert_eq!(s.anon().get(&format!("/a/{id}")).status, 404);

    let inv = owner.post(&format!("/api/v1/artifacts/{id}/participants"), json!({"guest": true, "name": "评审"})).json();
    let url = inv["url"].as_str().unwrap().to_string();
    let path = url.trim_start_matches(&s.url).to_string();
    assert_eq!(s.anon().get(&path).status, 200, "持邀请链接可以打开");

    let (guest, _) = s.anon().join(&id, &url, "");
    assert_eq!(guest.get(&format!("/a/{id}")).status, 200, "加入后不带邀请也能打开");
    assert!(guest.read_file(&id, "").status == 200);

    // 作废邀请、移除参与者后就打不开了
    let ps = owner.get(&format!("/api/v1/artifacts/{id}/participants")).json();
    let inv_id = ps["invites"][0]["id"].as_str().map(str::to_string).unwrap_or_else(|| ps["invites"][0]["id"].to_string());
    assert_eq!(owner.delete(&format!("/api/v1/artifacts/{id}/invites/{inv_id}")).status, 200);
    assert_eq!(s.anon().get(&path).status, 404);
    let pid = ps["participants"].as_array().unwrap().iter().find(|p| p["role"] == "guest").unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(owner.delete(&format!("/api/v1/artifacts/{id}/participants/{pid}")).status, 200);
    assert_eq!(guest.get(&format!("/a/{id}")).status, 404);
}

#[test]
fn events_can_be_followed_and_waited_for() {
    let s = Server::start();
    let owner = s.agent();
    let id = publish_with(&owner, "unlisted", json!({"connections": {"tasks": "store"}}));
    act(&owner, &id, "tasks", "add", json!({"title": "一"}));
    let r = owner.post(&format!("/api/v1/artifacts/{id}/connections/tasks/add"), json!({"args": {"title": "二"}, "note": "补一条"}));
    assert_eq!(r.status, 200);

    let ev = owner.get(&format!("/api/v1/artifacts/{id}/events?since=0")).json();
    let evs = ev["events"].as_array().unwrap();
    assert_eq!(evs.len(), 2);
    assert_eq!(evs[1]["connection"], "tasks");
    assert_eq!(evs[1]["action"], "add");
    assert_eq!(evs[1]["note"], "补一条");
    assert_eq!(evs[1]["via"], "agent");
    let last = ev["last_seq"].as_i64().unwrap();

    // 长轮询：另一个线程稍后写入，等待中的请求立即返回
    let writer = owner.clone();
    let id2 = id.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        act(&writer, &id2, "tasks", "add", json!({"title": "三"}));
    });
    let start = std::time::Instant::now();
    let ev = owner.get(&format!("/api/v1/artifacts/{id}/events?since={last}&wait=20")).json();
    t.join().unwrap();
    assert_eq!(ev["events"].as_array().unwrap().len(), 1);
    assert!(start.elapsed().as_secs() < 10, "新事件到来时应立即返回");

    // 没有新事件时等到超时，返回空
    let last = ev["last_seq"].as_i64().unwrap();
    let ev = owner.get(&format!("/api/v1/artifacts/{id}/events?since={last}&wait=1")).json();
    assert!(ev["events"].as_array().unwrap().is_empty());
}

/// 用技能脚本读取事件，返回标准输出的各行。
fn watch(s: &Server, key: &Client, home: &std::path::Path, args: &[&str]) -> Vec<String> {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skill/artifact/scripts/artifact.py");
    let o = std::process::Command::new("python3")
        .arg(script)
        .arg("watch")
        .args(args)
        .envs([("ARTIFACT_SERVER", s.url.as_str()), ("ARTIFACT_API_KEY", key.key()), ("ARTIFACT_NO_PROXY", "1")])
        .env("ARTIFACT_CONFIG_DIR", home)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect()
}

#[test]
fn one_feed_covers_all_my_artifacts_and_nobody_elses() {
    let s = Server::start();
    let page = s.user("feeder");
    let agent = s.key_for(&page);
    let decl = json!({"connections": {"tasks": "store"}});
    let (a, b) = (publish_with(&agent, "unlisted", decl.clone()), publish_with(&agent, "unlisted", decl.clone()));
    let other = s.agent();
    let c = publish_with(&other, "unlisted", decl);

    let feed = |q: &str| agent.get(&format!("/api/v1/events{q}")).json();
    let start = feed("")["cursor"].as_i64().unwrap();
    act(&page, &a, "tasks", "add", json!({"title": "甲"}));
    act(&other, &c, "tasks", "add", json!({"title": "别人的"}));
    act(&page, &b, "tasks", "add", json!({"title": "乙"}));
    act(&agent, &b, "tasks", "add", json!({"title": "agent 写的"}));

    let r = feed(&format!("?since={start}"));
    let got: Vec<_> = r["events"].as_array().unwrap().iter().map(|e| e["artifact"].as_str().unwrap().to_string()).collect();
    assert_eq!(got, [a.clone(), b.clone(), b.clone()]);
    // 分页续读不重不漏
    let p1 = feed(&format!("?since={start}&limit=1"));
    assert_eq!(p1["more"], true);
    let p2 = feed(&format!("?since={}", p1["cursor"]));
    assert_eq!(p2["events"].as_array().unwrap().len(), 2);
    assert_eq!(feed("?since=999999")["reset"], true);
    assert_eq!(s.anon().get("/api/v1/events?since=0").status, 401);

    // 等待中的请求在页面写入后立即返回
    let (writer, id) = (page.clone(), a.clone());
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        act(&writer, &id, "tasks", "add", json!({"title": "丙"}));
    });
    let begun = std::time::Instant::now();
    let r = feed(&format!("?since={}&wait=20", p2["cursor"]));
    t.join().unwrap();
    assert_eq!(r["events"].as_array().unwrap().len(), 1);
    assert!(begun.elapsed().as_secs() < 10);

    // 脚本：每行一条，默认不含 agent 的写入；进度按名字分开记
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| watch(&s, &agent, home.path(), args);
    let all = run(&[]);
    assert_eq!(all.len(), 3, "{all:?}");
    assert!(all[0].contains(&a) && all[0].contains("tasks.add") && all[0].contains("甲"));
    assert_eq!(run(&["--include-agent"]).len(), 4);
    assert_eq!(run(&["--unseen"]).len(), 3);
    assert_eq!(run(&["--unseen"]).len(), 0);
    assert_eq!(run(&["--unseen", "--as", "二号"]).len(), 3);
    act(&page, &b, "tasks", "add", json!({"title": "第一行\n第二行"}));
    assert_eq!(run(&["--unseen"]).len(), 1);
    assert_eq!(run(&[&b, "--unseen"]).len(), 2, "单个 artifact 的进度另外记");
}

#[test]
fn owner_hands_items_to_the_agent_through_the_inbox() {
    let s = Server::start();
    let owner = s.agent();
    let id = publish_with(&owner, "unlisted", json!({"connections": {"notes": "store", "inbox": "inbox"}}));
    let note = act(&owner, &id, "notes", "add", json!({"text": "第二节太长"}));
    let nid = note["result"]["item"]["id"].as_i64().unwrap();
    act(&owner, &id, "inbox", "deliver", json!({"text": "按意见修改第二节", "refs": [{"connection": "notes", "id": nid}]}));

    let inbox = owner.get("/api/v1/inbox").json();
    let todo = inbox["items"].as_array().unwrap();
    assert_eq!(todo.len(), 1);
    assert_eq!(todo[0]["artifact"], id.as_str());
    assert_eq!(todo[0]["text"], "按意见修改第二节");
    assert!(todo[0]["done"].as_str().unwrap().contains("inbox.done"));

    let did = todo[0]["id"].as_i64().unwrap();
    act(&owner, &id, "inbox", "done", json!({"id": did, "reply": "已改，见 v2"}));
    assert!(owner.get("/api/v1/inbox").json()["items"].as_array().unwrap().is_empty());
    let all = items(&owner, &id, "inbox");
    assert_eq!(all[0]["status"], "done");
    assert_eq!(all[0]["reply"], "已改，见 v2");

    // 收件箱默认只有所有者能读
    assert_eq!(s.anon().get(&format!("/api/v1/artifacts/{id}/connections/inbox")).status, 403);
}

#[test]
fn data_survives_new_versions_and_history_is_read_only() {
    let s = Server::start();
    let owner = s.agent();
    let id = publish_with(&owner, "unlisted", json!({"connections": {"tasks": "store"}}));
    act(&owner, &id, "tasks", "add", json!({"title": "保留"}));
    owner.put(&format!("/api/v1/artifacts/{id}"), json!({"files": {"index.html": format!("{PAGE}<p>v2</p>")}}));
    owner.post(&format!("/api/v1/artifacts/{id}/restore"), json!({"version": 1}));
    assert_eq!(items(&owner, &id, "tasks").len(), 1, "重新发布、回滚都不影响数据");
}

const DOC: &str = "---\ntitle: 评审稿\ncomments: notes\n---\n\n# 评审稿\n\n第一段。\n\n> [!WARNING]\n> 发布窗口需要提前。\n";

#[test]
fn markdown_comments_are_an_option_backed_by_a_declared_connection() {
    let s = Server::start();
    let agent = s.agent();
    let decl = json!({"connections": {"notes": {"use": "store", "do": {"add": "guest", "remove": "author"}}}});
    let id = agent.publish(json!({"files": {"index.md": DOC, "artifact.json": decl.to_string()}}))["id"].as_str().unwrap().to_string();
    let page = agent.read_file(&id, "index.md").text();
    assert!(page.contains(r#"data-comments="notes""#), "页面标明评论用的连接：{page}");
    assert!(page.contains("/_lib/art.js"), "开启评论时加载运行库");
    assert!(page.contains(r#"class="markdown-alert-warning""#), "GitHub 写法的提示块：{page}");

    // 评论就是连接里的记录，权限按声明
    let c = act(&agent, &id, "notes", "add", json!({"block": "k1", "quote": "第一段。", "text": "这里要补数据"}));
    assert_eq!(c["result"]["item"]["text"], "这里要补数据");
    assert_eq!(items(&agent, &id, "notes").len(), 1);

    // 不写 comments 的文档不带评论
    let plain = agent.publish(json!({"files": {"index.md": DOC.replace("comments: notes\n", "")}}))["id"].as_str().unwrap().to_string();
    let page = agent.read_file(&plain, "index.md").text();
    assert!(!page.contains("data-comments") && !page.contains("/_lib/art.js"), "没开启评论时不加载运行库");
}

#[test]
fn markdown_comments_without_a_declaration_are_flagged() {
    let s = Server::start();
    let agent = s.agent();
    let r = agent.post("/api/v1/artifacts", json!({"files": {"index.md": DOC}}));
    let rules: Vec<String> = r.json()["warnings"].as_array().unwrap().iter().map(|w| w["rule"].as_str().unwrap().to_string()).collect();
    assert!(rules.contains(&"missing-declaration".to_string()), "写了 comments 却没声明连接：{rules:?}");
    let decl = json!({"connections": {"talk": "store"}}).to_string();
    let r = agent.post("/api/v1/artifacts", json!({"files": {"index.md": DOC, "artifact.json": decl}}));
    let rules: Vec<String> = r.json()["warnings"].as_array().unwrap().iter().map(|w| w["rule"].as_str().unwrap().to_string()).collect();
    assert!(rules.contains(&"unknown-connection".to_string()), "comments 指向没声明的连接：{rules:?}");
}
