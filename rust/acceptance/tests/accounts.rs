//! 后台账号：登录、改密码、单点登录、配额与限速、设置、审计。

use acceptance::*;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;

#[test]
fn login_logout_and_csrf() {
    let s = Server::start();
    let r = s.anon().post("/api/admin/login", json!({"username": ADMIN, "password": "wrong-password"}));
    assert_eq!(r.status, 401);
    assert_eq!(r.code(), "bad_credentials");

    let admin = s.admin();
    let me = admin.get("/api/admin/me").json();
    assert_eq!(me["user"]["name"], ADMIN);
    assert!(me["csrf"].as_str().unwrap().len() > 10);

    // 写操作要 CSRF 令牌，也要同源
    let mut no_csrf = admin.clone();
    if let Auth::Session { csrf, .. } = &mut no_csrf.auth {
        *csrf = "bad".into();
    }
    assert_eq!(no_csrf.post("/api/admin/keys", json!({})).status, 403);
    let cross = admin.send("POST", "/api/admin/keys", Some(json!({})), &[("Origin", "https://evil.example")]);
    assert_eq!(cross.status, 403);

    assert_eq!(admin.post("/api/admin/logout", json!({})).status, 200);
    assert_eq!(admin.get("/api/admin/overview").status, 401);
}

#[test]
fn repeated_login_failures_are_throttled() {
    let s = Server::start();
    let mut last = 0;
    for _ in 0..15 {
        last = s.anon().post("/api/admin/login", json!({"username": ADMIN, "password": "wrong-password"})).status;
    }
    assert_eq!(last, 429);
}

#[test]
fn changing_password_ends_other_sessions() {
    let s = Server::start();
    let first = s.user("erin");
    let second = s.login("erin", "erin-password-1");
    let r = first.post("/api/admin/password", json!({"old": "erin-password-1", "new": "erin-password-2"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(second.get("/api/admin/overview").status, 401);
    assert_eq!(s.anon().post("/api/admin/login", json!({"username": "erin", "password": "erin-password-1"})).status, 401);
    s.login("erin", "erin-password-2");
}

#[test]
fn ordinary_users_cannot_use_admin_functions() {
    let s = Server::start();
    let u = s.user("frank");
    for path in ["/api/admin/users", "/api/admin/settings", "/api/admin/audit"] {
        assert_eq!(u.get(path).status, 403, "{path}");
    }
    assert_eq!(u.get("/api/admin/overview").status, 200);
    // 普通用户能给自己签 Key；管理员关掉后就不行
    assert!(u.post("/api/admin/keys", json!({})).status < 300);
    let admin = s.admin();
    assert_eq!(admin.put("/api/admin/settings", json!({"allow_self_keys": false})).status, 200);
    assert_eq!(u.post("/api/admin/keys", json!({})).status, 403);
}

fn ticket(key: &SigningKey, aud: &str, jti: &str, iat: i64, exp: i64) -> String {
    let e = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let h = e.encode(json!({"alg": "EdDSA", "typ": "JWT"}).to_string());
    let p = e.encode(json!({"iss": "vps-manager", "aud": aud, "sub": "admin", "iat": iat, "exp": exp, "jti": jti}).to_string());
    let sig = key.sign(format!("{h}.{p}").as_bytes());
    format!("{h}.{p}.{}", e.encode(sig.to_bytes()))
}

#[test]
fn panel_admin_enters_with_a_one_time_ticket() {
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let pubkey = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let s = Server::start_with(&[("ARTIFACT_PANEL_SSO_KEY", &pubkey)]);
    assert_eq!(s.anon().get("/api/admin/me").json()["panel_sso"], true);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;

    let t = ticket(&key, &s.url, "t-1", now, now + 60);
    let r = s.anon().post("/api/admin/sso", json!({"ticket": t}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["user"]["name"], ADMIN);
    assert!(r.cookie("artifact_session").is_some());

    let again = s.anon().post("/api/admin/sso", json!({"ticket": t}));
    assert_eq!(again.status, 401, "凭据只能用一次");
    let wrong_aud = ticket(&key, "https://other.example", "t-2", now, now + 60);
    assert_eq!(s.anon().post("/api/admin/sso", json!({"ticket": wrong_aud})).status, 401);
    let expired = ticket(&key, &s.url, "t-3", now - 600, now - 540);
    assert_eq!(s.anon().post("/api/admin/sso", json!({"ticket": expired})).status, 401);
    let other = SigningKey::generate(&mut rand::rngs::OsRng);
    assert_eq!(s.anon().post("/api/admin/sso", json!({"ticket": ticket(&other, &s.url, "t-4", now, now + 60)})).status, 401);

    let plain = Server::start();
    assert_eq!(plain.anon().post("/api/admin/sso", json!({"ticket": t})).status, 404, "没配置时没有这个入口");
}

#[test]
fn quotas_are_enforced_and_reported() {
    let s = Server::start();
    let admin = s.admin();
    let r = admin.put("/api/admin/settings", json!({"quota_artifacts": 2, "quota_file_mb": 1}));
    assert_eq!(r.status, 200, "{}", r.text());
    let agent = s.key_for(&s.user("gina"));

    let big = "a".repeat(1_200_000);
    let r = agent.post("/api/v1/artifacts", json!({"files": {"index.html": big}}));
    assert_eq!(r.status, 413);
    assert_eq!(r.code(), "file_too_large");

    agent.publish_html("<p>1</p>");
    agent.publish_html("<p>2</p>");
    let r = agent.post("/api/v1/artifacts", json!({"files": {"index.html": "<p>3</p>"}}));
    assert_eq!(r.status, 403);
    assert_eq!(r.code(), "quota_artifacts");

    let me = agent.get("/api/v1/me").json();
    assert_eq!(me["user"]["name"], "gina");
    assert_eq!(me["usage"]["artifacts"], 2);
    assert_eq!(me["quota"]["artifacts"], 2);
}

#[test]
fn publishing_too_fast_is_throttled() {
    let s = Server::start();
    s.admin().put("/api/admin/settings", json!({"quota_publish_per_min": 2}));
    let agent = s.key_for(&s.user("ivy"));
    agent.publish_html("<p>1</p>");
    agent.publish_html("<p>2</p>");
    let r = agent.post("/api/v1/artifacts", json!({"files": {"index.html": "<p>3</p>"}}));
    assert_eq!(r.status, 429, "{}", r.text());
    assert_eq!(r.code(), "rate_limited");
    assert!(r.header("retry-after").is_some());
}

#[test]
fn settings_round_trip_and_are_validated() {
    let s = Server::start();
    let admin = s.admin();
    let st = admin.get("/api/admin/settings").json()["settings"].clone();
    assert_eq!(st["default_visibility"], "unlisted");
    assert!(st["cdn_allowlist"].as_array().unwrap().iter().any(|o| o == "https://cdnjs.cloudflare.com"));

    let r = admin.put("/api/admin/settings", json!({"default_visibility": "private", "cdn_allowlist": ["https://cdn.example.com/"]}));
    assert_eq!(r.status, 200, "{}", r.text());
    let st = admin.get("/api/admin/settings").json()["settings"].clone();
    assert_eq!(st["default_visibility"], "private");
    assert_eq!(st["cdn_allowlist"], json!(["https://cdn.example.com"]));
    let id = s.agent().publish_html("<p>x</p>");
    assert_eq!(s.anon().get(&format!("/a/{id}")).status, 404, "新发布的默认私有");

    assert_eq!(admin.put("/api/admin/settings", json!({"default_visibility": "everyone"})).status, 400);
    assert_eq!(admin.put("/api/admin/settings", json!({"cdn_allowlist": ["http://insecure.example"]})).status, 400);
}

#[test]
fn important_actions_are_audited() {
    let s = Server::start();
    s.anon().post("/api/admin/login", json!({"username": ADMIN, "password": "wrong-password"}));
    let agent = s.agent();
    let id = agent.publish_html("<p>x</p>");
    agent.delete(&format!("/api/v1/artifacts/{id}"));
    let log = s.admin().get("/api/admin/audit").json();
    let actions: Vec<String> = log["items"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap().to_string()).collect();
    for want in ["login.fail", "login", "key.issue", "artifact.create", "artifact.delete"] {
        assert!(actions.iter().any(|a| a == want), "审计里缺少 {want}：{actions:?}");
    }
}

#[test]
fn admin_manages_trash_rollback_and_users() {
    let s = Server::start();
    let agent = s.key_for(&s.user("hank"));
    let id = agent.publish_html("<p>v1</p>");
    agent.put(&format!("/api/v1/artifacts/{id}"), json!({"files": {"index.html": "<p>v2</p>"}}));
    let admin = s.admin();

    let list = admin.get("/api/admin/artifacts").json();
    assert!(list["items"].as_array().unwrap().iter().any(|a| a["id"] == id.as_str()), "管理员看到所有人的");

    assert_eq!(admin.post(&format!("/api/admin/artifacts/{id}/rollback"), json!({"version": 1})).status, 200);
    assert!(s.anon().read_file(&id, "").text().contains("v1"));

    assert_eq!(admin.delete(&format!("/api/admin/artifacts/{id}")).status, 200);
    assert_eq!(s.anon().get(&format!("/a/{id}")).status, 404);
    assert_eq!(admin.post(&format!("/api/admin/artifacts/{id}/undelete"), json!({})).status, 200);
    assert_eq!(s.anon().get(&format!("/a/{id}")).status, 200);

    admin.delete(&format!("/api/admin/artifacts/{id}"));
    assert_eq!(admin.delete(&format!("/api/admin/artifacts/{id}/purge")).status, 200);
    assert_eq!(agent.get(&format!("/api/v1/artifacts/{id}")).status, 404, "彻底删除");

    // 管理员的身份不能被降级或停用到没有管理员
    let users = admin.get("/api/admin/users").json();
    let me = users["items"].as_array().unwrap().iter().find(|u| u["user"]["name"] == ADMIN).unwrap()["user"]["id"].as_i64().unwrap();
    assert_eq!(admin.patch(&format!("/api/admin/users/{me}"), json!({"role": "user"})).status, 400);
}
