//! 后台维护的检查规则：保存在控制库里（随集群复制），叠加在内置规则和覆盖目录之上，保存后立即生效。

use crate::App;
use crate::access::Principal;
use crate::accounts::Actor;
use crate::error::{Error, Result, bad_request};
use crate::http::{Req, Resp};
use crate::lint::{self, Policy, Rule};
use serde_json::{Map, Value, json};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const KEY: &str = "lint_rules";

/// 读出、修改、写回之间不能插入另一次保存。
static SAVING: Mutex<()> = Mutex::new(());

impl App {
    fn lint_overlay(&self) -> Result<String> {
        Ok(self.db.kv(KEY)?.unwrap_or_default())
    }

    /// 当前生效的检查规则。控制库有写入时才重新读取，内容变了才重新编译。
    pub fn lint(&self) -> Arc<Policy> {
        let generation = self.db.generation.load(Ordering::SeqCst);
        let mut cache = self.lint_cache.lock().unwrap();
        if let Some((g, _, p)) = &*cache {
            if *g == generation {
                return p.clone();
            }
        }
        let overlay = match self.lint_overlay() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("读取后台检查规则失败：{e}");
                return cache.as_ref().map(|c| c.2.clone()).unwrap_or_else(|| Arc::new(self.lint_base.clone()));
            }
        };
        if let Some((g, old, p)) = &mut *cache {
            if *old == overlay {
                *g = generation;
                return p.clone();
            }
        }
        let (p, errs) = self.lint_base.layered(&overlay);
        for (id, e) in &errs {
            eprintln!("后台检查规则 {id} 未生效：{e}");
        }
        let p = Arc::new(p);
        *cache = Some((generation, overlay, p.clone()));
        p
    }
}

fn nodes(overlay: &str) -> Result<Vec<Value>> {
    let doc: Value = if overlay.trim().is_empty() { json!({}) } else { serde_saphyr::from_str(overlay).map_err(|e| Error::internal(e.to_string()))? };
    Ok(doc["rules"].as_array().cloned().unwrap_or_default())
}

fn view(app: &App, r: &Rule, changed: bool) -> Value {
    let origin = match app.lint_base.get(&r.id) {
        None => "custom",
        Some(b) if b.source.starts_with("rules/") => "default",
        Some(_) => "site",
    };
    json!({
        "id": r.id, "level": r.level, "kind": r.kind, "scope": r.scope, "lang": r.lang, "message": r.message, "enabled": r.on,
        "words": r.words.len(), "patterns": r.patterns.len(), "origin": origin, "changed": changed,
        "yaml": lint::to_yaml(&Value::Object(lint::rule_doc(r))),
    })
}

pub fn list(app: &App) -> Result<Resp> {
    let overlay = app.lint_overlay()?;
    let changed: Vec<String> = nodes(&overlay)?.iter().filter_map(|n| n["id"].as_str().map(String::from)).collect();
    let (p, errs) = app.lint_base.layered(&overlay);
    Ok(Resp::ok(json!({
        "items": p.rules().iter().map(|r| view(app, r, changed.contains(&r.id))).collect::<Vec<_>>(),
        "errors": errs.iter().map(|(id, e)| json!({"id": id, "message": e})).collect::<Vec<_>>(),
        "overlay": overlay,
    })))
}

/// 解析编辑器里的 YAML：一条规则，不带外层的 rules。
fn parse_rule(yaml: &str) -> Result<Map<String, Value>> {
    match serde_saphyr::from_str::<Value>(yaml) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(bad_request("规则应当是 YAML 对象，例如 id: my-rule")),
        Err(e) => Err(bad_request(format!("YAML 格式错误：{e}"))),
    }
}

fn id_of(m: &Map<String, Value>) -> Result<String> {
    let id = m.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let ok = !id.is_empty() && id.len() <= 64 && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    if ok { Ok(id) } else { Err(bad_request("id 只能用小写字母、数字和连字符，最长 64 个字符")) }
}

/// 用编辑结果算出覆盖条目，并确认叠加后能生效。
fn build(app: &App, id: &str, edited: Map<String, Value>) -> Result<(Map<String, Value>, Rule)> {
    let node = lint::diff_node(app.lint_base.get(id), edited);
    let (p, errs) = app.lint_base.layered(&lint::to_yaml(&json!({"rules": [node]})));
    if let Some((_, e)) = errs.first() {
        return Err(bad_request(e.trim_start_matches("后台：").to_string()));
    }
    let r = p.get(id).cloned().ok_or_else(|| Error::internal("规则没有生效"))?;
    Ok((node, r))
}

fn write(app: &App, list: Vec<Value>) -> Result<()> {
    let text = if list.is_empty() { String::new() } else { lint::to_yaml(&json!({"rules": list})) };
    app.db.set_kv(KEY, &text)
}

/// 新增（`id` 为空）、整条修改（`yaml`）或只改几个字段（PATCH）。
pub fn save(app: &App, req: &Req, id: Option<&str>, p: &Principal) -> Result<Resp> {
    let body: Value = req.json()?;
    let _guard = SAVING.lock().unwrap();
    let overlay = app.lint_overlay()?;
    let current = app.lint_base.layered(&overlay).0;
    let edited = if req.method == "PATCH" {
        let id = id.unwrap_or_default();
        let Value::Object(patch) = body else { return Err(bad_request("请求体应为对象")) };
        let mut doc = lint::rule_doc(current.get(id).ok_or_else(|| Error::new(404, "not_found", "没有这条规则"))?);
        doc.extend(patch);
        doc
    } else {
        parse_rule(body["yaml"].as_str().unwrap_or(""))?
    };
    let rid = id_of(&edited)?;
    match id {
        Some(id) if id != rid => return Err(bad_request(format!("不能修改规则的 id（{id}）。要改名请新建一条，再删除旧的"))),
        Some(id) if current.get(id).is_none() => return Err(Error::new(404, "not_found", "没有这条规则")),
        None if current.get(&rid).is_some() => return Err(Error::new(409, "conflict", format!("已有名为 {rid} 的规则"))),
        _ => {}
    }
    let (node, rule) = build(app, &rid, edited)?;
    let bad = lint::example_failures(&rule);
    if !bad.is_empty() {
        return Err(bad_request(format!("例句与规则不符：{}", bad.join("；"))));
    }
    let mut list = nodes(&overlay)?;
    let at = list.iter().position(|n| n["id"] == *rid);
    // 只剩 id 说明与默认值相同，不需要覆盖
    let keep = node.len() > 1 || app.lint_base.get(&rid).is_none();
    match (at, keep) {
        (Some(i), true) => list[i] = Value::Object(node),
        (Some(i), false) => {
            list.remove(i);
        }
        (None, true) => list.push(Value::Object(node)),
        (None, false) => {}
    }
    write(app, list)?;
    let what = if id.is_none() { "新增" } else if !rule.on { "关闭" } else { "修改" };
    app.audit(&Actor::from(p), "lint.update", &rid, what);
    Ok(Resp::ok(json!({"rule": view(app, &rule, keep)})))
}

/// 去掉后台对一条规则的修改：自建的规则随之删除，默认规则恢复原样。
pub fn reset(app: &App, id: &str, p: &Principal) -> Result<Resp> {
    let _guard = SAVING.lock().unwrap();
    let mut list = nodes(&app.lint_overlay()?)?;
    let before = list.len();
    list.retain(|n| n["id"] != *id);
    if list.len() == before {
        return Err(Error::new(404, "not_found", "这条规则没有在后台修改过"));
    }
    write(app, list)?;
    let base = app.lint_base.get(id);
    app.audit(&Actor::from(p), "lint.delete", id, if base.is_some() { "恢复默认" } else { "删除" });
    Ok(Resp::ok(json!({"rule": base.map(|r| view(app, r, false))})))
}

/// 试运行编辑中的规则，不保存。
pub fn try_out(app: &App, req: &Req) -> Result<Resp> {
    let body: Value = req.json()?;
    let edited = parse_rule(body["yaml"].as_str().unwrap_or(""))?;
    let id = id_of(&edited)?;
    let (_, rule) = build(app, &id, edited)?;
    Ok(Resp::ok(json!({"warnings": lint::try_rule(&rule, body["text"].as_str().unwrap_or("")), "examples": lint::example_failures(&rule)})))
}
