//! 运营方：首次启动、命令行、技能分发、内置库、清理和备份。

use acceptance::*;
use serde_json::json;
use std::process::Command;

fn stdout(o: &std::process::Output) -> String {
    assert!(o.status.success(), "命令失败：{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn find_key(text: &str) -> String {
    let i = text.find("art_").expect("输出里没有 Key");
    text[i..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect()
}

#[test]
fn first_boot_creates_the_admin_once_and_prints_a_working_prompt() {
    let mut s = Server::start_with(&[("ARTIFACT_ADMIN_PASSWORD", "")]);
    let log = s.log();
    assert!(log.contains(&format!("{}/admin/", s.url)), "{log}");
    let pw_line = log.lines().find(|l| l.starts_with("密码：")).expect("随机密码");
    let pw = pw_line.trim_start_matches("密码：").trim();
    s.login(ADMIN, pw);

    let key = find_key(&log);
    assert!(log.contains(&s.url), "提示词里带服务地址");
    let agent = s.client(Auth::Bearer(key));
    assert_eq!(agent.get("/api/v1/me").status, 200, "提示词里的 Key 可以直接用");

    s.restart();
    assert!(!s.log().contains("首次启动"), "只显示一次");
}

#[test]
fn command_line_manages_users_and_keys() {
    let s = Server::start();
    let out = stdout(&s.cli(&["user", "add", "jack", "--password", "jack-password-1"]));
    assert!(out.contains("jack"));
    s.login("jack", "jack-password-1");

    let key = stdout(&s.cli(&["key", "issue", "jack", "--name", "laptop"])).trim().to_string();
    assert!(key.starts_with("art_"));
    let agent = s.client(Auth::Bearer(key));
    assert_eq!(agent.get("/api/v1/me").json()["user"]["name"], "jack");

    let list = stdout(&s.cli(&["key", "list", "jack"]));
    assert!(list.contains("laptop"));
    let id = s.admin().get("/api/admin/keys").json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["name"] == "laptop")
        .unwrap()["id"]
        .to_string();
    stdout(&s.cli(&["key", "revoke", &id]));
    assert_eq!(agent.get("/api/v1/me").status, 401);

    let out = stdout(&s.cli(&["user", "passwd", "jack", "--password", "jack-password-2"]));
    assert!(out.contains("jack"));
    s.login("jack", "jack-password-2");

    let users = stdout(&s.cli(&["user", "list"]));
    assert!(users.contains("jack") && users.contains(ADMIN));

    let prompt = stdout(&s.cli(&["prompt", "jack"]));
    assert!(prompt.contains(&s.url));
    let agent = s.client(Auth::Bearer(find_key(&prompt)));
    assert_eq!(agent.get("/api/v1/me").status, 200);
}

#[test]
fn command_line_checks_pages_and_lists_rules() {
    let s = Server::start();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<p>随着人工智能技术的飞速发展，我们需要全方位地思考这件事情的意义。</p>").unwrap();
    let out = stdout(&s.cli(&["check", dir.path().to_str().unwrap()]));
    assert!(out.contains("missing-title") && out.contains("zh-grand-opener"), "{out}");
    let rules = stdout(&s.cli(&["rules"]));
    assert!(rules.contains("zh-buzzword") && rules.contains("赋能"));
}

#[test]
fn lint_rules_can_be_overridden_by_the_operator() {
    let rules = tempfile::tempdir().unwrap();
    std::fs::write(
        rules.path().join("site.yaml"),
        "rules:\n  - id: zh-buzzword\n    add_words: [生态位]\n  - id: missing-title\n    enabled: false\n",
    )
    .unwrap();
    let s = Server::start_with(&[("ARTIFACT_LINT_RULES", rules.path().to_str().unwrap())]);
    let r = s.agent().post("/api/v1/check", json!({"files": {"index.html": "<p>我们要找准自己的生态位，这句话足够长，用来触发中文的检查规则。</p>"}}));
    let ws = r.json()["warnings"].clone();
    let ids: Vec<&str> = ws.as_array().unwrap().iter().map(|w| w["rule"].as_str().unwrap()).collect();
    assert!(ids.contains(&"zh-buzzword") && !ids.contains(&"missing-title"), "{ids:?}");

    std::fs::write(rules.path().join("site.yaml"), "rules:\n  - id: zh-buzzword\n    levle: warn\n").unwrap();
    let mut bad = Server::on(tempfile::tempdir().unwrap().keep(), binary(), &[("ARTIFACT_LINT_RULES", rules.path().to_str().unwrap())]);
    let out = bad.cli(&["rules"]);
    assert!(!out.status.success(), "规则文件写错时拒绝运行");
    bad.stop();
}

fn rules_hit(agent: &Client, text: &str) -> Vec<String> {
    let r = agent.post("/api/v1/check", json!({"files": {"index.html": format!("<title>页</title><p>{text}</p>")}}));
    r.json()["warnings"].as_array().unwrap().iter().map(|w| w["rule"].as_str().unwrap().to_string()).collect()
}

#[test]
fn admins_edit_lint_rules_without_a_restart() {
    let mut s = Server::start();
    let admin = s.admin();
    let agent = s.agent();
    let text = "我们处理单子时要赋能团队，这句话写得足够长，用来触发中文的检查规则。";
    let hit = |a: &Client, id: &str| rules_hit(a, text).iter().any(|r| r == id);
    let one = |id: &str| admin.get("/api/admin/lint").json()["items"].as_array().unwrap().iter().find(|r| r["id"] == id).cloned();

    // 新增、修改
    let yaml = "id: site-term\nkind: pattern\nscope: text\nlevel: warn\nmessage: 用工单\npatterns:\n  - regex: 单子\nexamples:\n  hit: [处理单子]\n";
    assert_eq!(admin.post("/api/admin/lint/rules", json!({"yaml": yaml})).status, 200);
    assert!(hit(&agent, "site-term"));
    assert_eq!(admin.post("/api/admin/lint/rules", json!({"yaml": yaml})).status, 409);
    assert_eq!(admin.put("/api/admin/lint/rules/site-term", json!({"yaml": yaml.replace("单子", "表单")})).status, 200);
    assert!(!hit(&agent, "site-term"));

    // 写错的内容不会保存
    for bad in [yaml.replace("regex: 单子", "regex: '('"), yaml.replace("处理单子", "处理工单"), yaml.replace("level: warn", "levle: warn"), "- x".into()] {
        assert_eq!(admin.put("/api/admin/lint/rules/site-term", json!({"yaml": bad})).status, 400, "{bad}");
    }
    let r = admin.post("/api/admin/lint/try", json!({"yaml": yaml, "text": "一张单子"})).json();
    assert_eq!(r["warnings"][0]["rule"], "site-term");

    // 默认规则：关闭，重启后仍关闭，打开后不留下改动
    assert!(hit(&agent, "zh-buzzword"));
    assert_eq!(admin.patch("/api/admin/lint/rules/zh-buzzword", json!({"enabled": false})).status, 200);
    assert!(!hit(&agent, "zh-buzzword"));
    s.restart();
    assert!(!hit(&agent, "zh-buzzword"));
    assert_eq!(one("zh-buzzword").unwrap()["changed"], true);
    assert_eq!(admin.patch("/api/admin/lint/rules/zh-buzzword", json!({"enabled": true})).status, 200);
    assert!(hit(&agent, "zh-buzzword"));
    assert_eq!(one("zh-buzzword").unwrap()["changed"], false);

    // 删除自建的规则；没改过的默认规则没有可还原的
    assert_eq!(admin.delete("/api/admin/lint/rules/site-term").status, 200);
    assert!(one("site-term").is_none());
    assert_eq!(admin.delete("/api/admin/lint/rules/zh-buzzword").status, 404);

    assert_eq!(s.user("lintuser").get("/api/admin/lint").status, 403, "只有管理员能管理规则");
}

#[test]
fn the_skill_is_served_with_this_servers_address() {
    let s = Server::start();
    let r = s.anon().get("/skill.tar.gz");
    assert_eq!(r.status, 200);
    assert!(r.header("x-skill-version").is_some());
    let dir = tempfile::tempdir().unwrap();
    let tgz = dir.path().join("skill.tar.gz");
    std::fs::write(&tgz, &r.body).unwrap();
    let ok = Command::new("tar").arg("-xzf").arg(&tgz).arg("-C").arg(dir.path()).status().unwrap();
    assert!(ok.success());
    assert!(dir.path().join("artifact/SKILL.md").exists());
    let api = std::fs::read_to_string(dir.path().join("artifact/references/api.md")).unwrap();
    assert!(api.contains(&s.url) && !api.contains("{{SERVER_URL}}"));

    let v = s.anon().get("/skill/version").json();
    assert!(v["files"].as_array().unwrap().iter().any(|f| f == "SKILL.md"));
    let f = s.anon().get("/skill/references/api.md").text();
    assert!(f.contains(&s.url));
}

#[test]
fn built_in_libraries_and_health() {
    let s = Server::start();
    assert_eq!(s.anon().get("/healthz").text(), "ok");
    let art = s.anon().get("/_lib/art.js");
    assert_eq!(art.status, 200);
    assert!(art.header("content-type").unwrap().contains("javascript"));
    let libs = s.agent().get("/api/v1/libs").json();
    let text = libs.to_string();
    assert!(text.contains("/_lib/"), "{text}");
    let me = s.agent().get("/api/v1/me").json();
    assert!(me["cdn_allowlist"].as_array().unwrap().len() >= 1);
}

#[test]
fn purged_artifacts_free_their_storage() {
    let s = Server::start();
    let agent = s.agent();
    let id = agent.publish(json!({"files": {"index.html": "<p>x</p>", "big.txt": "y".repeat(50_000)}}))["id"].as_str().unwrap().to_string();
    let blobs = s.data.join("blobs").join(&id);
    assert!(blobs.exists(), "文件按 artifact 存放");
    let admin = s.admin();
    admin.delete(&format!("/api/admin/artifacts/{id}"));
    admin.delete(&format!("/api/admin/artifacts/{id}/purge"));
    let r = admin.post("/api/admin/gc", json!({}));
    assert_eq!(r.status, 200);
    assert_eq!(count_files(&blobs), 0, "彻底删除后文件被回收");
}

#[test]
fn backup_writes_consistent_database_copies() {
    let s = Server::start();
    s.agent().publish_html("<p>x</p>");
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("backup.db");
    let out = stdout(&s.cli(&["backup", target.to_str().unwrap()]));
    assert!(out.contains("backup.db"));
    for f in [target.clone(), dir.path().join("backup-runtime.db")] {
        let head = std::fs::read(&f).unwrap();
        assert!(head.starts_with(b"SQLite format 3"), "{} 不是 SQLite 文件", f.display());
    }
    assert!(!s.cli(&["backup", target.to_str().unwrap()]).status.success(), "不覆盖已有文件");
}

#[test]
fn version_command_reports_a_version() {
    let s = Server::start();
    let out = stdout(&s.cli(&["version"]));
    assert!(!out.trim().is_empty());
}

fn count_files(dir: &std::path::Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten().map(|e| if e.path().is_dir() { count_files(&e.path()) } else { 1 }).sum()
}

/// 运行技能脚本，返回（标准输出，标准错误）。
fn run_skill(s: &Server, key: &str, script: &std::path::Path, args: &[&str]) -> (String, String) {
    let home = tempfile::tempdir().unwrap();
    let o = Command::new("python3")
        .arg("-B")
        .arg(script)
        .args(args)
        .envs([("ARTIFACT_SERVER", s.url.as_str()), ("ARTIFACT_API_KEY", key), ("ARTIFACT_NO_PROXY", "1")])
        .env("ARTIFACT_CONFIG_DIR", home.path())
        .output()
        .unwrap();
    let (out, err) = (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());
    assert!(o.status.success(), "{args:?}\n{out}\n{err}");
    (out, err)
}

#[test]
fn outdated_skills_are_told_to_update() {
    let s = Server::start();
    let agent = s.agent();
    let version = s.anon().get("/skill/version").json()["version"].as_str().unwrap().to_string();
    assert_eq!(agent.get("/api/v1/me").header("x-skill-version"), Some(version.as_str()));

    let dir = tempfile::tempdir().unwrap();
    let page = dir.path().join("page");
    std::fs::create_dir(&page).unwrap();
    std::fs::write(page.join("index.html"), "<!doctype html><title>季度安排</title><p>正文</p>").unwrap();
    let page = page.to_str().unwrap();
    let tgz = dir.path().join("skill.tar.gz");
    std::fs::write(&tgz, s.anon().get("/skill.tar.gz").body).unwrap();
    assert!(Command::new("tar").arg("-xzf").arg(&tgz).arg("-C").arg(dir.path()).status().unwrap().success());
    let script = dir.path().join("artifact/scripts/artifact.py");
    assert!(!dir.path().join("artifact/scripts/__pycache__").exists());

    // 从服务器安装的就是最新版，没有提示
    let current = std::fs::read_to_string(&script).unwrap();
    let (out, err) = run_skill(&s, agent.key(), &script, &["check", page]);
    assert!(!out.contains("skill-update") && !err.contains("新版本"), "{out}{err}");

    // 旧版（含从 GitHub 安装、没有版本号的）：提示在标准错误，标准输出不变；更新后提示消失
    for old in ["0123456789", "{{SKILL_VERSION}}"] {
        std::fs::write(&script, current.replace(&version, old)).unwrap();
        let (old_out, err) = run_skill(&s, agent.key(), &script, &["check", page]);
        assert_eq!(old_out, out);
        assert_eq!(err.matches("self-update").count(), 1, "{err}");
        assert!(std::fs::read_to_string(&script).unwrap().contains(old), "没有运行 self-update 时不能改动技能");
        run_skill(&s, agent.key(), &script, &["self-update"]);
        assert_eq!(std::fs::read_to_string(&script).unwrap(), current);
        assert_eq!(run_skill(&s, agent.key(), &script, &["whoami"]).1, "");
    }

    // 更早的脚本不认识响应头，提示随检查结果送达
    let legacy = current.replace(&format!("SKILL_VERSION = \"{version}\""), "SKILL_VERSION = \"0123456789\"").replace("+ \" notice\"", "").replace("    notice_update(", "    len(");
    std::fs::write(&script, legacy).unwrap();
    let (out, err) = run_skill(&s, agent.key(), &script, &["check", page]);
    assert!(out.contains("skill-update") && out.contains(&format!("curl -fsSL {}/skill.tar.gz", s.url)), "{out}");
    assert_eq!(err, "");
}
