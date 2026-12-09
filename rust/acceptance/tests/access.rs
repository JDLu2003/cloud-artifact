//! 谁能看、谁能改：可见性、所有权、签名链接、内容隔离、凭据失效。

use acceptance::*;
use serde_json::json;

fn publish(agent: &Client, visibility: &str, html: &str) -> String {
    agent.publish(json!({"visibility": visibility, "files": {"index.html": html}}))["id"].as_str().unwrap().to_string()
}

#[test]
fn visibility_decides_who_can_open_the_link() {
    let s = Server::start();
    let agent = s.agent();
    let unlisted = publish(&agent, "unlisted", "<p>持链接</p>");
    let public = publish(&agent, "public", "<title>公开页</title><p>公开</p>");
    let private = publish(&agent, "private", "<p>私有</p>");
    let reader = s.anon();

    for id in [&unlisted, &public] {
        assert_eq!(reader.get(&format!("/a/{id}")).status, 200);
        assert_eq!(reader.read_file(id, "").status, 200);
    }
    assert_eq!(reader.get(&format!("/a/{private}")).status, 404);
    assert_eq!(reader.get(&format!("/a/{private}/raw")).status, 404);
    let unsigned = format!("/c/{private}/v1/-/");
    assert_eq!(reader.get(&unsigned).status, 403, "私有内容不签名打不开");

    // 所有者登录后台后能看私有的
    let owner = s.admin();
    assert!(owner.read_file(&private, "").text().contains("私有"));

    // 首页只列公开的
    let home = reader.get("/").text();
    assert!(home.contains("公开页"));
    assert!(!home.contains(&unlisted) && !home.contains(&private));
}

#[test]
fn old_versions_need_a_signed_link() {
    let s = Server::start();
    let agent = s.agent();
    let id = publish(&agent, "unlisted", "<p>旧</p>");
    agent.put(&format!("/api/v1/artifacts/{id}"), json!({"files": {"index.html": "<p>新</p>"}}));
    let reader = s.anon();

    let r = reader.get(&format!("/c/{id}/v1/-/index.html"));
    assert_eq!(r.status, 403, "旧版本不签名打不开");
    let r = reader.get(&format!("/c/{id}/v1/-/"));
    assert_eq!(r.status, 302, "旧链接被带回查看页");
    assert_eq!(r.header("location"), Some(format!("{}/a/{id}", s.url).as_str()));
    assert_eq!(reader.get(&format!("/c/{id}/v2/-/")).status, 200);

    // 读者不能用 ?v= 看历史；所有者可以，拿到的是签名链接
    let mine = s.admin().content_url(&id, "?v=1").unwrap();
    assert!(mine.contains("/v1/") && !mine.contains("/-/"));
    assert!(reader.get(&mine).text().contains("旧"), "签名链接本身就是访问凭据");
    assert!(reader.content_url(&id, "?v=1").unwrap().contains("/v2/"));

    let forged = mine.replace("/v1/", "/v2/");
    assert_eq!(reader.get(&forged).status, 200, "当前版本本来就公开");
    let tampered = format!("{}x/index.html", mine.trim_end_matches('/'));
    assert_eq!(reader.get(&tampered).status, 403, "令牌被改动后无效");
}

#[test]
fn signed_link_lifetime_follows_settings() {
    let s = Server::start();
    let id = publish(&s.agent(), "private", "<p>私有</p>");
    let owner = s.admin();
    let expiry = |hours: i64| {
        assert_eq!(owner.put("/api/admin/settings", json!({"content_token_hours": hours})).status, 200);
        let url = owner.content_url(&id, "").expect("所有者能打开");
        // 地址形如 /c/{id}/v1/{过期时间（36 进制）}.{签名}/
        let tok = url.split('/').rev().nth(1).unwrap().to_string();
        let exp = i64::from_str_radix(tok.split('.').next().unwrap(), 36).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        exp - now
    };
    let one = expiry(1);
    assert!((3500..=3700).contains(&one), "设为 1 小时，实际剩余 {one} 秒");
    let day = expiry(24);
    assert!((86300..=86500).contains(&day), "设为 24 小时，实际剩余 {day} 秒");
    assert_eq!(owner.put("/api/admin/settings", json!({"content_token_hours": 0})).status, 400);
}

#[test]
fn content_runs_isolated_with_security_headers() {
    let s = Server::start();
    let agent = s.agent();
    let id = publish(&agent, "unlisted", "<p>x</p>");
    let r = s.anon().read_file(&id, "");
    let csp = r.header("content-security-policy").unwrap();
    assert!(csp.starts_with("sandbox allow-scripts"), "{csp}");
    assert!(!csp.contains("allow-same-origin"), "内容在不透明源里运行");
    assert!(csp.contains("form-action 'none'"));
    assert!(csp.contains("https://cdnjs.cloudflare.com"), "白名单 CDN 可用：{csp}");
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(r.header("referrer-policy"), Some("no-referrer"));

    let view = s.anon().get(&format!("/a/{id}"));
    assert!(view.header("content-security-policy").unwrap().contains("frame-ancestors 'self'"));
}

#[test]
fn users_cannot_touch_each_others_artifacts() {
    let s = Server::start();
    let alice = s.key_for(&s.user("alice"));
    let bob = s.key_for(&s.user("bob"));
    let id = publish(&alice, "unlisted", "<p>alice</p>");
    let p = format!("/api/v1/artifacts/{id}");

    for r in [
        bob.get(&p),
        bob.put(&p, json!({"files": {"index.html": "x"}})),
        bob.patch(&p, json!({"title": "x"})),
        bob.delete(&p),
        bob.get(&format!("{p}/versions")),
    ] {
        assert_eq!(r.status, 404, "他人的 artifact 一律 404：{}", r.text());
    }
    assert_eq!(bob.get("/api/v1/artifacts").json()["items"].as_array().unwrap().len(), 0);

    // 管理员可以操作所有人的
    let admin = s.agent();
    assert_eq!(admin.get(&p).status, 200);
    assert_eq!(admin.patch(&p, json!({"title": "管理员改的"})).status, 200);
}

#[test]
fn missing_or_revoked_keys_are_refused() {
    let s = Server::start();
    let session = s.user("carol");
    let agent = s.key_for(&session);
    assert_eq!(agent.get("/api/v1/me").status, 200);
    assert_eq!(s.anon().get("/api/v1/me").status, 401);
    let bad = s.client(Auth::Bearer("art_wrongwrongwrongwrongwrongwrongwrong".into()));
    assert_eq!(bad.get("/api/v1/me").status, 401);

    let keys = session.get("/api/admin/keys").json();
    let kid = keys["items"][0]["id"].as_i64().unwrap();
    assert_eq!(session.delete(&format!("/api/admin/keys/{kid}")).status, 200);
    let r = agent.get("/api/v1/me");
    assert_eq!(r.status, 401);
    assert_eq!(r.code(), "unauthorized");
}

#[test]
fn disabling_a_user_cuts_off_keys_and_sessions() {
    let s = Server::start();
    let session = s.user("dave");
    let agent = s.key_for(&session);
    let admin = s.admin();
    let uid = admin.get("/api/admin/users").json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["user"]["name"] == "dave")
        .unwrap()["user"]["id"]
        .as_i64()
        .unwrap();
    assert_eq!(admin.patch(&format!("/api/admin/users/{uid}"), json!({"disabled": true})).status, 200);
    assert!(matches!(agent.get("/api/v1/me").status, 401 | 403));
    assert_eq!(session.get("/api/admin/overview").status, 401);
    let r = s.anon().post("/api/admin/login", json!({"username": "dave", "password": "dave-password-1"}));
    assert_eq!(r.status, 401);
}

#[test]
fn view_page_offers_login_only_to_visitors() {
    let s = Server::start();
    let id = publish(&s.agent(), "unlisted", "<p>持链接</p>");
    let path = format!("/a/{id}");

    // 模板会把属性里的 / 转成 &#x2f;，浏览器读取时还原
    let anon = s.anon().get(&path).text().replace("&#x2f;", "/");
    assert!(anon.contains(">登录</a>"), "未登录时工具栏有登录入口");
    assert!(anon.contains(&format!("/admin/?next=%2Fa%2F{id}#/login")), "登录后回到这个页面");

    let owner = s.admin().get(&path).text();
    assert!(!owner.contains(">登录</a>"), "已登录不再显示");
}
