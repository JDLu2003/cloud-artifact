//! 页面里的共享数据：版本里的 artifact.json 声明连接，参与者按角色读写记录，每次修改追加一个事件。
//! 运行数据只写在写节点本机（runtime.db）；参与者和邀请属于控制元数据，随集群复制。

use crate::access::{Access, Creds, Op, Role, display_name, relation, require, user_pid};
use crate::db::{Read, Tx};
use crate::decl::{self, Conn, Decl, Need};
use crate::error::{Error, Result, bad_request};
use crate::http::{Req, Resp, cookie, escape_query};
use crate::model::{Artifact, Invite, Participant};
use crate::tokens::{hash_token, random_string};
use crate::{App, fail, p, row_struct};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const NOTE_MAX: usize = 500;
const TEXT_MAX: usize = 4000;

// ---------- 通知 ----------

/// 有新事件时唤醒等待者。等待者醒来后自己按序号去读，不会漏也不会积压。
#[derive(Default)]
pub struct Hub {
    seq: Mutex<u64>,
    cv: Condvar,
}

impl Hub {
    pub fn changed(&self) {
        *self.seq.lock().unwrap() += 1;
        self.cv.notify_all();
    }
    pub fn now(&self) -> u64 {
        *self.seq.lock().unwrap()
    }
    /// 等到计数超过 `seen` 或超时，返回新的计数。
    pub fn wait(&self, seen: u64, timeout: Duration) -> u64 {
        let g = self.seq.lock().unwrap();
        *self.cv.wait_timeout_while(g, timeout, |s| *s <= seen).unwrap().0
    }
}

// ---------- 记录和事件 ----------

#[derive(Default, Clone)]
struct Record {
    artifact_id: String,
    conn: String,
    id: i64,
    kind: String,
    key: Option<String>,
    data: String,
    by_id: String,
    by_name: String,
    created_at: i64,
    updated_at: i64,
}
row_struct!(Record { artifact_id, conn, id, kind, key, data, by_id, by_name, created_at, updated_at });
const RECORD_COLS: &str = "artifact_id, conn, id, kind, key, data, by_id, by_name, created_at, updated_at";

impl Record {
    /// 返回给页面和 agent 的形式：数据字段加上 id、_by、_at、_updated、_key。
    fn item(&self) -> Value {
        let mut m: Map<String, Value> = serde_json::from_str(&self.data).unwrap_or_default();
        m.insert("id".into(), self.id.into());
        m.insert("_by".into(), json!({"id": self.by_id, "name": self.by_name}));
        m.insert("_at".into(), self.created_at.into());
        m.insert("_updated".into(), self.updated_at.into());
        if let Some(k) = &self.key {
            m.insert("_key".into(), k.clone().into());
        }
        Value::Object(m)
    }
}

#[derive(Default, Clone)]
pub struct Event {
    pub seq: i64,
    pub conn: String,
    action: String,
    args: String,
    result: String,
    by_id: String,
    by_name: String,
    via: String,
    note: String,
    ts: i64,
}
row_struct!(Event { seq, conn, action, args, result, by_id, by_name, via, note, ts });
const EVENT_SELECT: &str = "SELECT seq, conn, action, args, result, by_id, by_name, via, note, ts FROM events";

/// 汇总读取时的事件，带上所在的 artifact 和运行库里的编号。
#[derive(Default)]
struct FeedEvent {
    id: i64,
    artifact_id: String,
    seq: i64,
    conn: String,
    action: String,
    args: String,
    result: String,
    by_id: String,
    by_name: String,
    via: String,
    note: String,
    ts: i64,
}
row_struct!(FeedEvent { id, artifact_id, seq, conn, action, args, result, by_id, by_name, via, note, ts });

impl FeedEvent {
    fn event(self) -> Event {
        let FeedEvent { seq, conn, action, args, result, by_id, by_name, via, note, ts, .. } = self;
        Event { seq, conn, action, args, result, by_id, by_name, via, note, ts }
    }
}

impl Event {
    fn json(&self) -> Value {
        let raw = |s: &str| serde_json::from_str::<Value>(s).unwrap_or(json!({}));
        json!({
            "seq": self.seq, "connection": self.conn, "action": self.action, "args": raw(&self.args), "result": raw(&self.result),
            "by": {"id": self.by_id, "name": self.by_name}, "via": self.via, "note": self.note, "at": self.ts,
        })
    }
}

impl App {
    pub fn last_seq(&self, id: &str) -> Result<i64> {
        Ok(self.data.row::<(Option<i64>,)>("SELECT MAX(seq) FROM events WHERE artifact_id=?", &p![id])?.and_then(|r| r.0).unwrap_or(0))
    }

    fn events_since(&self, id: &str, seq: i64, limit: i64) -> Result<Vec<Event>> {
        self.data.rows(&format!("{EVENT_SELECT} WHERE artifact_id=? AND seq>? ORDER BY seq LIMIT ?"), &p![id, seq, limit])
    }

    /// 追加一个事件，定期只保留最近的若干个。
    fn append(&self, tx: &Tx, id: &str, conn: &str, kind: &str, action: &str, args: &Value, res: &Value, who: &Access, note: &str) -> Result<i64> {
        let seq: i64 = tx.val("SELECT COALESCE(MAX(seq),0)+1 FROM events WHERE artifact_id=?", &p![id])?;
        tx.exec(
            "INSERT INTO events(artifact_id,seq,conn,kind,action,args,result,by_id,by_name,via,note,ts) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            p![id, seq, conn, kind, action, args.to_string(), res.to_string(), &who.pid, &who.name, who.via, note, crate::now()],
        )?;
        let keep = self.settings().runtime_events_keep;
        if seq % 200 == 0 && seq > keep {
            tx.exec("DELETE FROM events WHERE artifact_id=? AND seq<=?", p![id, seq - keep])?;
        }
        Ok(seq)
    }

    /// 在本机运行库里修改，成功后通知等待者。
    fn data_write<R>(&self, f: impl FnOnce(&Tx) -> Result<R>) -> Result<R> {
        let r = self.data.write(f)?;
        self.hub.changed();
        Ok(r)
    }

    /// 删除已经彻底删除的 artifact 留下的运行数据，返回清理的 artifact 数。
    pub fn sweep_runtime(&self) -> Result<usize> {
        let ids: Vec<(String,)> = self.data.rows("SELECT artifact_id FROM records UNION SELECT artifact_id FROM events ORDER BY 1", &[])?;
        let mut n = 0;
        for (id,) in ids {
            if self.artifact(&id)?.is_none() {
                self.data.write(|tx| {
                    for t in ["records", "events", "counters"] {
                        tx.exec(&format!("DELETE FROM {t} WHERE artifact_id=?"), p![&id])?;
                    }
                    Ok(())
                })?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// artifact 当前版本的声明；没有声明文件时为 None。
    pub fn decl(&self, art: &Artifact) -> Result<Option<Arc<Decl>>> {
        let Some(f) = self.version_file(&art.id, art.current_version, decl::FILE)? else { return Ok(None) };
        if let Some(d) = self.decls.lock().unwrap().get(&f.sha256) {
            return Ok(Some(d.clone()));
        }
        let src = self.read_file(&art.id, art.current_version, decl::FILE)?;
        let st = self.settings();
        let d = Arc::new(decl::parse(&src, st.connection_limit, st.connection_limit_max).map_err(|e| Error::new(500, "bad_declaration", e))?);
        let mut cache = self.decls.lock().unwrap();
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(f.sha256, d.clone());
        Ok(Some(d))
    }
}

// ---------- 读取 ----------

fn can_read(c: &Conn, who: &Access) -> bool {
    who.role >= c.read
}

fn can_do(c: &Conn, action: &str, who: &Access) -> bool {
    who.joined() && c.need(action).allows(who.role)
}

fn who_zh(who: &Access) -> &'static str {
    if who.joined() { who.role.zh() } else { "读者（还没有加入）" }
}

fn list(names: &[String]) -> String {
    if names.is_empty() { "（无）".into() } else { names.join("、") }
}

/// 找到声明里的连接。
fn conn<'a>(d: Option<&'a Decl>, name: &str) -> Result<&'a Conn> {
    let Some(d) = d else {
        return Err(fail!(404, "no_connections", "这个 artifact 没有声明连接。在版本里加 {}，例如 {{\"connections\":{{\"{name}\":\"store\"}}}}", decl::FILE));
    };
    d.conn(name).ok_or_else(|| fail!(404, "no_connection", "没有连接 {name}，声明里有 {}{}", list(&d.names()), decl::suggest(name, &d.names())))
}

/// 身份和它能用的动作。
fn me(d: Option<&Decl>, who: &Access) -> Value {
    let (mut can, mut rules, mut read) = (Map::new(), Map::new(), vec![]);
    for c in d.map(|d| d.conns.as_slice()).unwrap_or_default() {
        if can_read(c, who) {
            read.push(c.name.clone());
        }
        let acts: Vec<&str> = c.backend.actions.iter().filter(|a| can_do(c, a.name, who)).map(|a| a.name).collect();
        can.insert(c.name.clone(), json!(acts));
        rules.insert(c.name.clone(), Value::Object(c.rules()));
    }
    json!({"id": who.pid, "name": who.name, "role": who.role, "via": who.via, "joined": who.joined(), "read": read, "can": can, "rules": rules})
}

/// 一次共享数据请求的上下文：artifact、凭据和由它们得到的关系。
pub struct Ctx {
    pub art: Artifact,
    pub creds: Creds,
    pub who: Access,
}

impl Ctx {
    /// 参与者变化后重新计算关系。
    fn refresh(&mut self, app: &App) -> Result<()> {
        if let Some(a) = app.artifact(&self.art.id)? {
            self.art = a;
        }
        self.who = relation(app, &self.creds, &self.art)?;
        Ok(())
    }
}

impl App {
    pub fn ctx(&self, req: &Req, id: &str) -> Result<Ctx> {
        let art = self.find(id)?;
        let creds = self.creds(req, id)?;
        let who = relation(self, &creds, &art)?;
        require(&who, &art, Op::View)?;
        Ok(Ctx { art, creds, who })
    }

    fn visible_event(&self, q: &Ctx, d: Option<&Decl>, e: &Event) -> bool {
        if e.conn == "_" {
            return q.who.role >= Role::Reader;
        }
        conn(d, &e.conn).is_ok_and(|c| can_read(c, &q.who))
    }
}

pub fn describe(app: &App, q: &Ctx) -> Result<Resp> {
    let d = app.decl(&q.art)?;
    let d = d.as_deref();
    let id = &q.art.id;
    let conns: Vec<Value> = d
        .map(|d| d.conns.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|c| {
            let acts: Vec<Value> = c
                .backend
                .actions
                .iter()
                .map(|a| {
                    json!({
                        "name": a.name, "doc": a.doc, "args": a.args, "any_fields": a.any_fields, "role": c.need(a.name).as_str(),
                        "can": can_do(c, a.name, &q.who),
                        "cli": format!("art do {id} {}.{} '{}'", c.name, a.name, a.example),
                        "js": format!("await art.connect({:?}).do({:?}, {})", c.name, a.name, a.example),
                    })
                })
                .collect();
            let mut v = json!({
                "name": c.name, "use": c.backend.name, "doc": c.backend.doc, "shape": c.backend.shape, "state": c.backend.state,
                "read": c.read, "can_read": can_read(c, &q.who), "limit": c.limit, "actions": acts,
            });
            if !c.about.is_empty() {
                v["about"] = c.about.clone().into();
            }
            v
        })
        .collect();
    Ok(Resp::ok(json!({
        "artifact": {"id": id, "title": q.art.title, "version": q.art.current_version},
        "me": me(d, &q.who), "connections": conns, "last_seq": app.last_seq(id)?, "declared": d.is_some(),
        "events": {"cli": format!("art watch {id} --since <序号>"), "api": format!("GET /api/v1/artifacts/{id}/events?since=<序号>&wait=25")},
    })))
}

pub fn state(app: &App, q: &Ctx, name: &str) -> Result<Resp> {
    let d = app.decl(&q.art)?;
    if name == "me" {
        return Ok(Resp::ok(me(d.as_deref(), &q.who)));
    }
    require(&q.who, &q.art, Op::Data)?;
    let c = conn(d.as_deref(), name)?;
    if !can_read(c, &q.who) {
        return Err(fail!(403, "forbidden", "连接 {name} 需要{}才能读取，你是{}", c.read.zh(), who_zh(&q.who)));
    }
    let seq = app.last_seq(&q.art.id)?; // 先取序号再取记录：之后的事件按序号重放，结果一致
    let recs: Vec<Record> = app.data.rows(&format!("SELECT {RECORD_COLS} FROM records WHERE artifact_id=? AND conn=? ORDER BY id"), &p![&q.art.id, name])?;
    Ok(Resp::ok(json!({"items": recs.iter().map(Record::item).collect::<Vec<_>>(), "seq": seq})))
}

// ---------- 动作 ----------

#[derive(Deserialize, Default)]
#[serde(default)]
struct DoBody {
    args: Map<String, Value>,
    note: String,
}

pub fn act(app: &App, req: &Req, q: &Ctx, name: &str, action: &str) -> Result<Resp> {
    let body: DoBody = req.json().map_err(|e| bad_request(format!("请求体应为 {{\"args\":{{…}},\"note\":\"说明\"}}：{}", e.msg)))?;
    let v = req.header("x-art-version");
    if !v.is_empty() && v != q.art.current_version.to_string() {
        return Err(fail!(409, "old_version", "你打开的是历史版本 v{v}，连接只能读取。回到当前版本 v{} 再修改", q.art.current_version));
    }
    require(&q.who, &q.art, Op::Data)?;
    if name == "me" {
        return Err(fail!(400, "read_only", "me 只能读取"));
    }
    let d = app.decl(&q.art)?;
    let c = conn(d.as_deref(), name)?;
    let Some(a) = c.backend.action(action) else {
        let names = c.backend.action_names();
        return Err(fail!(404, "no_action", "{name}（{}）没有动作 {action}，可用的有 {}{}", c.backend.name, list(&names), decl::suggest(action, &names)));
    };
    if !can_do(c, action, &q.who) {
        let need = c.need(action).zh();
        if !q.who.joined() {
            return Err(fail!(403, "not_joined", "{name}.{action} 需要{need}，你还没有加入这个 artifact。请所有者用 art share 邀请你"));
        }
        return Err(fail!(403, "forbidden", "{name}.{action} 需要{need}，你是{}", q.who.role.zh()));
    }
    for arg in a.args.iter().filter(|x| x.required) {
        if matches!(body.args.get(arg.name), None | Some(Value::Null)) || body.args.get(arg.name) == Some(&json!("")) {
            return Err(fail!(400, "missing_arg", "{name}.{action} 缺少参数 {}（{}）。例如 {}", arg.name, arg.doc, a.example));
        }
    }
    if body.note.chars().count() > NOTE_MAX {
        return Err(fail!(400, "note_too_long", "说明最长 {NOTE_MAX} 个字"));
    }
    let args = Value::Object(body.args.clone());
    let out = app.data_write(|tx| {
        let ex = Exec { app, tx, art: &q.art, c, who: &q.who };
        let res = ex.run(action, &body.args)?;
        let seq = app.append(tx, &q.art.id, name, c.backend.name, action, &args, &res, &q.who, &body.note)?;
        Ok(json!({"seq": seq, "result": res}))
    })?;
    Ok(Resp::ok(out))
}

/// 一次动作的执行环境。
struct Exec<'a> {
    app: &'a App,
    tx: &'a Tx<'a>,
    art: &'a Artifact,
    c: &'a Conn,
    who: &'a Access,
}

impl Exec<'_> {
    fn run(&self, action: &str, args: &Map<String, Value>) -> Result<Value> {
        let need = self.c.need(action);
        match (self.c.backend.name, action) {
            ("store", "add") => Ok(json!({"item": self.insert(None, clean_fields(args, &[])?)?.item()})),
            ("store", "update") => {
                let rec = self.target(args, need, "修改")?;
                let fields = clean_fields(args, &["id"])?;
                if fields.is_empty() {
                    return Err(fail!(400, "no_fields", "update 至少要带一个要修改的字段，例如 {{\"id\":{},\"done\":true}}", rec.id));
                }
                let mut data: Map<String, Value> = serde_json::from_str(&rec.data).unwrap_or_default();
                for (k, v) in fields {
                    if v.is_null() {
                        data.remove(&k);
                    } else {
                        data.insert(k, v);
                    }
                }
                self.save(rec, data)
            }
            ("store", "set") => {
                let key = match args.get("key") {
                    Some(Value::String(k)) if !k.trim().is_empty() => k.clone(),
                    _ => return Err(fail!(400, "bad_key", "key 必须是字符串，例如 {{\"key\":\"me\",\"choice\":\"B\"}}")),
                };
                let key = if key == "me" { self.who.pid.clone() } else { key };
                if key.chars().count() > 100 {
                    return Err(fail!(400, "bad_key", "key 最长 100 个字符"));
                }
                let data = clean_fields(args, &["key"])?;
                let rec: Option<Record> = self.tx.row(
                    &format!("SELECT {RECORD_COLS} FROM records WHERE artifact_id=? AND conn=? AND key=?"),
                    &p![&self.art.id, &self.c.name, &key],
                )?;
                match rec {
                    None => Ok(json!({"item": self.insert(Some(key), data)?.item()})),
                    Some(rec) => {
                        check_author(need, self.who, &rec, "修改")?;
                        self.save(rec, data)
                    }
                }
            }
            ("store" | "inbox", "remove") => {
                let rec = self.target(args, need, "删除")?;
                self.tx.exec("DELETE FROM records WHERE artifact_id=? AND conn=? AND id=?", p![&self.art.id, &self.c.name, rec.id])?;
                Ok(json!({"id": rec.id, "removed": true}))
            }
            ("store", "clear") => {
                let n = self.tx.exec("DELETE FROM records WHERE artifact_id=? AND conn=?", p![&self.art.id, &self.c.name])?;
                Ok(json!({"cleared": n}))
            }
            ("inbox", "deliver") => {
                let text = match args.get("text") {
                    Some(Value::String(t)) if !t.trim().is_empty() => t.clone(),
                    _ => return Err(fail!(400, "bad_text", "text 必须是非空字符串")),
                };
                if text.chars().count() > TEXT_MAX {
                    return Err(fail!(400, "bad_text", "text 最长 {TEXT_MAX} 个字"));
                }
                let refs = args.get("refs").cloned().unwrap_or(json!([]));
                let refs = if refs.is_null() { json!([]) } else { refs };
                if !refs.as_array().is_some_and(|r| r.len() <= 100) {
                    return Err(fail!(400, "bad_refs", "refs 必须是数组，最多 100 项，例如 [{{\"connection\":\"notes\",\"id\":3}}]"));
                }
                let data = json!({"text": text, "refs": refs, "status": "open", "reply": ""});
                Ok(json!({"item": self.insert(None, data.as_object().unwrap().clone())?.item()}))
            }
            ("inbox", "done") => {
                let rec = self.target(args, need, "处理")?;
                let reply = args.get("reply").and_then(|r| r.as_str()).unwrap_or("").to_string();
                if reply.chars().count() > TEXT_MAX {
                    return Err(fail!(400, "bad_reply", "reply 最长 {TEXT_MAX} 个字"));
                }
                let mut data: Map<String, Value> = serde_json::from_str(&rec.data).unwrap_or_default();
                data.insert("status".into(), "done".into());
                data.insert("reply".into(), reply.into());
                data.insert("done_by".into(), self.who.name.clone().into());
                self.save(rec, data)
            }
            (b, a) => Err(Error::internal(format!("动作 {b}.{a} 没有实现"))),
        }
    }

    /// 取出 args.id 指向的记录，并检查“记录的创建者”规则。
    fn target(&self, args: &Map<String, Value>, need: Need, verb: &str) -> Result<Record> {
        let id = match args.get("id") {
            Some(Value::Number(n)) => n.as_f64().filter(|f| f.fract() == 0.0 && *f > 0.0).map(|f| f as i64),
            Some(Value::String(s)) => s.parse::<i64>().ok().filter(|n| *n > 0),
            _ => None,
        }
        .ok_or_else(|| fail!(400, "bad_id", "id 必须是记录编号（正整数），例如 {{\"id\":3}}"))?;
        let rec: Record = self
            .tx
            .row(&format!("SELECT {RECORD_COLS} FROM records WHERE artifact_id=? AND conn=? AND id=?"), &p![&self.art.id, &self.c.name, id])?
            .ok_or_else(|| fail!(404, "no_record", "{} 里没有编号 {id} 的记录", self.c.name))?;
        check_author(need, self.who, &rec, verb)?;
        Ok(rec)
    }

    fn limits(&self) -> (usize, i64) {
        let st = self.app.settings();
        ((st.runtime_record_kb as usize) << 10, st.runtime_quota_mb << 20)
    }

    fn total_bytes(&self) -> Result<i64> {
        self.tx.val("SELECT COALESCE(SUM(length(CAST(data AS BLOB))),0) FROM records WHERE artifact_id=?", &p![&self.art.id])
    }

    fn insert(&self, key: Option<String>, data: Map<String, Value>) -> Result<Record> {
        let b = Value::Object(data).to_string();
        let (rec_max, total_max) = self.limits();
        if b.len() > rec_max {
            return Err(fail!(413, "record_too_large", "一条记录最大 {} KB，这条有 {:.1} KB", rec_max >> 10, b.len() as f64 / 1024.0));
        }
        let n: i64 = self.tx.val("SELECT COUNT(*) FROM records WHERE artifact_id=? AND conn=?", &p![&self.art.id, &self.c.name])?;
        if n >= self.c.limit {
            let max = self.app.settings().connection_limit_max;
            return Err(fail!(413, "limit_reached", "{} 已有 {n} 条记录，达到上限。删掉不用的记录，或在声明里调高 limit（最大 {max}）", self.c.name));
        }
        if self.total_bytes()? + b.len() as i64 > total_max {
            return Err(fail!(413, "data_full", "这个 artifact 的运行数据已达上限 {} MB", total_max >> 20));
        }
        let (aid, conn) = (&self.art.id, &self.c.name);
        self.tx.exec("INSERT INTO counters(artifact_id,conn,next) VALUES(?,?,1) ON CONFLICT(artifact_id,conn) DO UPDATE SET next=next+1", p![aid, conn])?;
        let id: i64 = self.tx.val("SELECT next FROM counters WHERE artifact_id=? AND conn=?", &p![aid, conn])?;
        let now = crate::now();
        let rec = Record {
            artifact_id: aid.clone(),
            conn: conn.clone(),
            id,
            kind: self.c.backend.name.into(),
            key,
            data: b,
            by_id: self.who.pid.clone(),
            by_name: self.who.name.clone(),
            created_at: now,
            updated_at: now,
        };
        self.tx.exec(
            "INSERT INTO records(artifact_id,conn,id,kind,key,data,by_id,by_name,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
            p![aid, conn, id, &rec.kind, rec.key.clone(), &rec.data, &rec.by_id, &rec.by_name, now, now],
        )?;
        Ok(rec)
    }

    fn save(&self, mut rec: Record, data: Map<String, Value>) -> Result<Value> {
        let b = Value::Object(data).to_string();
        let (rec_max, total_max) = self.limits();
        if b.len() > rec_max {
            return Err(fail!(413, "record_too_large", "一条记录最大 {} KB", rec_max >> 10));
        }
        if self.total_bytes()? - rec.data.len() as i64 + b.len() as i64 > total_max {
            return Err(fail!(413, "data_full", "这个 artifact 的运行数据已达上限 {} MB", total_max >> 20));
        }
        (rec.data, rec.updated_at) = (b, crate::now());
        self.tx.exec(
            "UPDATE records SET data=?, updated_at=? WHERE artifact_id=? AND conn=? AND id=?",
            p![&rec.data, rec.updated_at, &rec.artifact_id, &rec.conn, rec.id],
        )?;
        Ok(json!({"item": rec.item()}))
    }
}

fn check_author(need: Need, who: &Access, rec: &Record, verb: &str) -> Result<()> {
    if need != Need::Author || who.role == Role::Owner || rec.by_id == who.pid {
        return Ok(());
    }
    Err(fail!(403, "not_author", "只有这条记录的创建者（{}）和所有者可以{verb}它", rec.by_name))
}

/// 数据字段：id 和以 _ 开头的字段由 cloud-artifact 维护。
fn clean_fields(args: &Map<String, Value>, skip: &[&str]) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    for (k, v) in args.iter().filter(|(k, _)| !skip.contains(&k.as_str())) {
        if k == "id" || k.starts_with('_') {
            return Err(fail!(400, "reserved_field", "字段 {k} 由 cloud-artifact 维护，不能写入；id、_by、_at 等会自动带上"));
        }
        if k.is_empty() || k.chars().count() > 64 || k.contains(['\0', '\n', '\r', '\t']) {
            return Err(fail!(400, "bad_field", "字段名 {k:?} 不合法：1 到 64 个字符，不含换行和制表符"));
        }
        out.insert(k.clone(), v.clone());
    }
    Ok(out)
}

// ---------- 事件 ----------

fn wait_secs(req: &Req) -> u64 {
    req.q("wait").parse::<u64>().unwrap_or(0).min(55)
}

/// 按序号续读事件；wait>0 时没有新事件就等待（长轮询）。
pub fn events(app: &App, req: &Req, mut q: Ctx) -> Result<Resp> {
    let since: i64 = req.q("since").parse().unwrap_or(0);
    let limit = match req.q("limit").parse::<i64>() {
        Ok(n @ 1..=1000) => n,
        _ => 200,
    };
    let wait = wait_secs(req);
    let deadline = Instant::now() + Duration::from_secs(wait);
    let mut seen = app.hub.now();
    loop {
        let evs = app.events_since(&q.art.id, since, limit)?;
        if !evs.is_empty() || Instant::now() >= deadline {
            let gap = since > 0 && evs.first().is_some_and(|e| e.seq > since + 1);
            let mut out = vec![];
            let d = app.decl(&q.art)?;
            for e in &evs {
                if e.conn == "_" {
                    q.refresh(app)?;
                }
                if app.visible_event(&q, d.as_deref(), e) {
                    out.push(e.json());
                }
            }
            let last = evs.last().map(|e| e.seq).unwrap_or(since);
            return Ok(Resp::ok(json!({"events": out, "last_seq": last, "more": evs.len() as i64 == limit, "gap": gap})));
        }
        seen = app.hub.wait(seen, deadline - Instant::now());
    }
}

/// 用 Server-Sent Events 推送事件，供查看页转给页面。
pub fn stream(app: &App, req: &Req, mut q: Ctx) -> Result<Resp> {
    let (resp, tx) = Resp::stream(200, "text/event-stream; charset=utf-8");
    let since = req.q("since").to_string();
    let app = app.me.upgrade().ok_or_else(|| Error::internal("服务正在关闭"))?;
    std::thread::spawn(move || {
        let send = |event: &str, v: Value| tx.blocking_send(Bytes::from(format!("event: {event}\ndata: {v}\n\n"))).is_ok();
        let mut run = || -> Result<()> {
            let mut seen = app.hub.now();
            let mut last = app.last_seq(&q.art.id)?;
            if !since.is_empty() {
                let since: i64 = since.parse().unwrap_or(0);
                let evs = app.events_since(&q.art.id, since, 1000)?;
                if evs.len() == 1000 || (since > 0 && evs.first().is_some_and(|e| e.seq > since + 1)) {
                    send("resync", json!({"seq": last}));
                } else {
                    let d = app.decl(&q.art)?;
                    for e in &evs {
                        if e.conn == "_" {
                            q.refresh(&app)?;
                        }
                        if app.visible_event(&q, d.as_deref(), e) && !send("event", e.json()) {
                            return Ok(());
                        }
                    }
                }
            }
            let d = app.decl(&q.art)?;
            if !send("hello", json!({"seq": last, "version": q.art.current_version, "me": me(d.as_deref(), &q.who)})) {
                return Ok(());
            }
            let mut ping = Instant::now();
            loop {
                seen = app.hub.wait(seen, Duration::from_secs(5));
                if tx.is_closed() || app.stopping() {
                    return Ok(());
                }
                for e in app.events_since(&q.art.id, last, 1000)? {
                    last = e.seq;
                    if e.conn == "_" {
                        q.refresh(&app)?;
                        if q.who.role < Role::Reader {
                            send("closed", json!({"reason": "你已不能访问这个 artifact"}));
                            return Ok(());
                        }
                        let d = app.decl(&q.art)?;
                        if !send("me", me(d.as_deref(), &q.who)) {
                            return Ok(());
                        }
                    }
                    let d = app.decl(&q.art)?;
                    if app.visible_event(&q, d.as_deref(), &e) && !send("event", e.json()) {
                        return Ok(());
                    }
                }
                if ping.elapsed() >= Duration::from_secs(20) {
                    ping = Instant::now();
                    if !app.is_writer() {
                        return Ok(()); // 换了写节点：断开，页面重连后由新的写节点推送
                    }
                    match app.artifact(&q.art.id)? {
                        Some(a) if !a.trashed() => {
                            q.art = a;
                            if !send("ping", json!({"version": q.art.current_version})) {
                                return Ok(());
                            }
                        }
                        _ => {
                            send("closed", json!({"reason": "artifact 已删除"}));
                            return Ok(());
                        }
                    }
                }
            }
        };
        if run().is_err() {
            send("closed", json!({"reason": "暂时读不到数据，请稍后刷新"}));
        }
    });
    Ok(resp.header("Cache-Control", "no-store").header("X-Accel-Buffering", "no"))
}

// ---------- 参与者 ----------

impl App {
    fn invite_url(&self, id: &str, inv: &str) -> String {
        format!("{}?invite={}", self.view_url(id), escape_query(&self.signer().invite_token(id, inv)))
    }

    /// 记录参与者的变化（连接名为 "_" 的事件），打开着的页面据此刷新身份。
    fn participants_changed(&self, id: &str, action: &str, pid: &str, name: &str, role: &str, by: &Access) -> Result<()> {
        self.data_write(|tx| self.append(tx, id, "_", "_", action, &json!({"id": pid, "name": name, "role": role}), &json!({}), by, ""))?;
        Ok(())
    }
}

fn require_owner(q: &Ctx) -> Result<()> {
    if q.who.role != Role::Owner {
        return Err(fail!(403, "forbidden", "只有所有者可以管理参与者"));
    }
    require(&q.who, &q.art, Op::Change)
}

fn check_name(name: &str, allow_empty: bool) -> Result<()> {
    let n = name.chars().count();
    if (name.is_empty() && allow_empty) || ((1..=24).contains(&n) && !name.contains(['\0', '\n', '\r', '\t', '<', '>'])) {
        return Ok(());
    }
    Err(fail!(400, "bad_name", "名字要 1 到 24 个字，不含换行和尖括号"))
}

pub fn participants(app: &App, q: &Ctx) -> Result<Resp> {
    if q.who.role != Role::Owner {
        return Err(fail!(403, "forbidden", "只有所有者可以查看参与者"));
    }
    let ps: Vec<Participant> =
        app.db.rows("SELECT pid, role, name, invite, created_at FROM participants WHERE artifact_id=? ORDER BY created_at, pid", &p![&q.art.id])?;
    let invs: Vec<Invite> = app.db.rows("SELECT id, role, name, uses, created_at FROM invites WHERE artifact_id=? ORDER BY created_at, id", &p![&q.art.id])?;
    let invites: Vec<Value> = invs
        .iter()
        .map(|i| {
            json!({"id": i.id, "name": i.name, "uses": i.uses, "created_at": i.created_at, "url": app.invite_url(&q.art.id, &i.id),
                "used_up": !i.name.is_empty() && i.uses > 0})
        })
        .collect();
    Ok(Resp::ok(json!({"owner": q.art.owner_name, "participants": ps, "invites": invites})))
}

pub fn add_participant(app: &App, req: &Req, q: &Ctx) -> Result<Resp> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct B {
        user: String,
        role: String,
        guest: bool,
        name: String,
    }
    let b: B = req.json()?;
    require_owner(q)?;
    let id = &q.art.id;
    if b.guest {
        let name = b.name.trim();
        check_name(name, true)?;
        let inv = Invite { id: random_string(8), role: "guest".into(), name: name.into(), uses: 0, created_at: crate::now() };
        app.db.exec(
            "INSERT INTO invites(artifact_id,id,role,name,uses,created_by,created_at) VALUES(?,?,?,?,0,?,?)",
            p![id, &inv.id, &inv.role, &inv.name, q.who.user_id, inv.created_at],
        )?;
        return Ok(Resp::ok(json!({"url": app.invite_url(id, &inv.id), "invite": inv})));
    }
    if b.user.trim().is_empty() {
        return Err(bad_request("请给出 user（账号用户名），或用 {\"guest\":true} 生成访客邀请链接"));
    }
    let u = app.user_by_name(&b.user)?.ok_or_else(|| fail!(404, "no_user", "没有账号 {}", b.user))?;
    let role = if b.role.is_empty() { "member" } else { &b.role };
    if role != "member" && role != "guest" {
        return Err(fail!(400, "bad_role", "角色只能是 member 或 guest"));
    }
    if u.id == q.art.owner_id {
        return Err(fail!(400, "is_owner", "{} 是所有者", u.name));
    }
    let p = Participant { pid: user_pid(u.id), role: role.into(), name: display_name(&u), invite: String::new(), created_at: crate::now() };
    app.db.exec(
        "INSERT INTO participants(artifact_id,pid,role,name,invite,created_at) VALUES(?,?,?,?,?,?) ON CONFLICT(artifact_id,pid) DO UPDATE SET role=excluded.role",
        p![id, &p.pid, &p.role, &p.name, "", p.created_at],
    )?;
    app.participants_changed(id, "join", &p.pid, &p.name, role, &q.who)?;
    Ok(Resp::ok(json!({"participant": p})))
}

pub fn remove_participant(app: &App, q: &Ctx, pid: &str) -> Result<Resp> {
    require_owner(q)?;
    let p: Participant = app
        .db
        .row("SELECT pid, role, name, invite, created_at FROM participants WHERE artifact_id=? AND pid=?", &p![&q.art.id, pid])?
        .ok_or_else(|| fail!(404, "no_participant", "没有参与者 {pid}"))?;
    app.db.exec("DELETE FROM participants WHERE artifact_id=? AND pid=?", p![&q.art.id, pid])?;
    app.participants_changed(&q.art.id, "remove", pid, &p.name, &p.role, &q.who)?;
    Ok(Resp::ok(json!({"ok": true})))
}

pub fn revoke_invite(app: &App, q: &Ctx, inv: &str) -> Result<Resp> {
    require_owner(q)?;
    if app.db.exec("DELETE FROM invites WHERE artifact_id=? AND id=?", p![&q.art.id, inv])?.rows == 0 {
        return Err(fail!(404, "no_invite", "没有邀请 {inv}"));
    }
    Ok(Resp::ok(json!({"ok": true})))
}

/// 凭邀请加入：登录用户以账号加入；否则创建访客并写入 cookie。
pub fn join(app: &App, req: &Req, id: &str) -> Result<Resp> {
    if !app.same_origin(req) {
        return Err(fail!(403, "bad_origin", "请求来源不被允许"));
    }
    if let Err(wait) = app.limiter.allow(&format!("join:{}", app.client_ip(req)), app.settings().join_per_min) {
        let mut e = fail!(429, "rate_limited", "尝试过于频繁，请稍后再试");
        e.retry_after = Some(wait);
        return Err(e);
    }
    let art = app.artifact(id)?.ok_or_else(|| fail!(404, "not_found", "artifact 不存在"))?;
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct B {
        invite: String,
        name: String,
    }
    let b: B = req.json()?;
    let inv = app.valid_invite(&art, &b.invite)?.ok_or_else(|| fail!(404, "bad_invite", "邀请链接无效或已被作废，请所有者重新发一个"))?;
    let creds = app.page_creds(req, id)?;
    let current = relation(app, &creds, &art)?;
    let reply = |who: &Access, secret: &str| {
        let d = app.decl(&art)?;
        Ok(Resp::ok(json!({"me": me(d.as_deref(), who), "csrf": app.signer().csrf(secret)})))
    };
    if creds.principal.is_none() && current.guest_token.is_some() && !art.trashed() {
        return reply(&current, current.guest_token.as_deref().unwrap());
    }
    if art.trashed() {
        return Err(fail!(410, "deleted", "artifact {} 在回收站里", art.id));
    }
    if !inv.name.is_empty() && inv.uses > 0 {
        return Err(fail!(410, "invite_used", "这个邀请链接已经用过了，请所有者重新发一个"));
    }
    let (who, token) = match &creds.principal {
        Some(p) => {
            let secret = match &p.channel {
                crate::access::Channel::Session(s) => s.clone(),
                _ => String::new(),
            };
            if current.joined() && current.role != Role::Reader {
                return reply(&current, &secret);
            }
            let who = Access { role: Role::parse(&inv.role).unwrap_or(Role::Guest), pid: user_pid(p.user.id), name: display_name(&p.user), via: "page", user_id: Some(p.user.id), guest_token: None };
            (who, secret)
        }
        None => {
            let name = if inv.name.is_empty() { b.name.trim().to_string() } else { inv.name.clone() };
            if name.is_empty() {
                return Err(fail!(400, "need_name", "请填写你的名字"));
            }
            check_name(&name, false)?;
            let who = Access { role: Role::parse(&inv.role).unwrap_or(Role::Guest), pid: format!("g:{}", random_string(10)), name, via: "page", user_id: None, guest_token: None };
            (who, random_string(32))
        }
    };
    let guest = creds.principal.is_none();
    let th = guest.then(|| hash_token(&token));
    let joined = app.db.tx(|t| {
        t.exec(
            "INSERT INTO participants(artifact_id,pid,role,name,token_hash,invite,created_at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(artifact_id,pid) DO NOTHING",
            p![id, &who.pid, who.role.as_str(), &who.name, th.clone(), &inv.id, crate::now()],
        )?;
        Ok(t.exec("UPDATE invites SET uses=uses+1 WHERE artifact_id=? AND id=? AND (name='' OR uses=0)", p![id, &inv.id])? > 0)
    });
    match joined {
        Ok(true) => {}
        Ok(false) | Err(Error { status: 409, .. }) => return Err(fail!(410, "invite_used", "这个邀请链接已经失效，请所有者重新发一个")),
        Err(e) => return Err(e),
    }
    app.participants_changed(id, "join", &who.pid, &who.name, who.role.as_str(), &who)?;
    let resp = reply(&who, &token)?;
    Ok(if guest {
        resp.header("Set-Cookie", cookie(&crate::access::guest_cookie(id), &token, app.settings().guest_days * 86400, app.is_https(req)))
    } else {
        resp
    })
}

// ---------- agent 的收件箱 ----------

/// 调用者名下所有 artifact 里未完成的交付事项；wait>0 时没有就等待新的交付。
/// 名下全部 artifact 的事件，按发生顺序。`cursor` 是运行库里的事件编号，跨 artifact 递增；
/// 省略 `since` 时只返回当前游标，不返回历史。谁看过什么由调用方自己记，服务端不保存阅读进度。
pub fn feed(app: &App, req: &Req, uid: i64) -> Result<Resp> {
    let newest = |app: &App| app.data.val::<i64>("SELECT COALESCE(MAX(id),0) FROM events", &[]);
    let top = newest(app)?;
    let since = match req.q("since") {
        "" => return Ok(Resp::ok(json!({"events": [], "cursor": top, "more": false}))),
        s => s.parse::<i64>().map_err(|_| bad_request("since 应为数字"))?,
    };
    // 运行库从备份恢复后编号可能变小，此时从现有的最后一条接着读
    if since > top {
        return Ok(Resp::ok(json!({"events": [], "cursor": top, "more": false, "reset": true})));
    }
    let limit = match req.q("limit").parse::<i64>() {
        Ok(n @ 1..=1000) => n,
        _ => 200,
    };
    let deadline = Instant::now() + Duration::from_secs(wait_secs(req));
    let mut seen = app.hub.now();
    loop {
        let top = newest(app)?;
        let arts: HashMap<String, String> = app
            .db
            .rows::<(String, String)>("SELECT id, title FROM artifacts WHERE owner_id=? AND deleted_at IS NULL", &p![uid])?
            .into_iter()
            .collect();
        let ids: Vec<&String> = arts.keys().collect();
        let mut evs: Vec<FeedEvent> = vec![];
        for chunk in ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut args = p![since, top];
            args.extend(chunk.iter().map(|s| crate::db::Val::from(s.as_str())));
            args.extend(p![limit]);
            evs.extend(app.data.rows::<FeedEvent>(
                &format!("SELECT id, artifact_id, seq, conn, action, args, result, by_id, by_name, via, note, ts FROM events WHERE id>? AND id<=? AND artifact_id IN ({marks}) ORDER BY id LIMIT ?"),
                &args,
            )?);
        }
        evs.sort_by_key(|e| e.id);
        let more = evs.len() as i64 >= limit;
        evs.truncate(limit as usize);
        if !evs.is_empty() || Instant::now() >= deadline || app.stopping() {
            let cursor = if more { evs.last().map_or(top, |e| e.id) } else { top.max(since) };
            let out: Vec<Value> = evs
                .into_iter()
                .map(|f| {
                    let (id, aid) = (f.id, f.artifact_id.clone());
                    let mut v = f.event().json();
                    v["cursor"] = id.into();
                    v["title"] = arts[&aid].clone().into();
                    v["url"] = app.view_url(&aid).into();
                    v["artifact"] = aid.into();
                    v
                })
                .collect();
            return Ok(Resp::ok(json!({"events": out, "cursor": cursor, "more": more})));
        }
        seen = app.hub.wait(seen, deadline - Instant::now());
    }
}

pub fn inbox(app: &App, req: &Req, uid: i64) -> Result<Resp> {
    let deadline = Instant::now() + Duration::from_secs(wait_secs(req));
    let mut seen = app.hub.now();
    loop {
        let items = app.inbox_items(uid, 100)?;
        if !items.is_empty() || Instant::now() >= deadline {
            return Ok(Resp::ok(json!({"items": items})));
        }
        seen = app.hub.wait(seen, deadline - Instant::now());
    }
}

impl App {
    fn inbox_items(&self, uid: i64, limit: usize) -> Result<Vec<Value>> {
        let arts: HashMap<String, String> = self
            .db
            .rows::<(String, String)>("SELECT id, title FROM artifacts WHERE owner_id=? AND deleted_at IS NULL", &p![uid])?
            .into_iter()
            .collect();
        let mut out = vec![];
        let ids: Vec<&String> = arts.keys().collect();
        for chunk in ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut args = p!["inbox"];
            args.extend(chunk.iter().map(|s| crate::db::Val::from(s.as_str())));
            args.extend(p![limit]);
            let recs: Vec<Record> = self.data.rows(
                &format!("SELECT {RECORD_COLS} FROM records WHERE kind=? AND artifact_id IN ({marks}) AND json_extract(data, '$.\"status\"')='open' ORDER BY created_at, artifact_id, id LIMIT ?"),
                &args,
            )?;
            out.extend(recs);
        }
        out.sort_by(|a, b| (a.created_at, &a.artifact_id, a.id).cmp(&(b.created_at, &b.artifact_id, b.id)));
        out.truncate(limit);
        Ok(out
            .iter()
            .map(|r| {
                let mut it = r.item();
                it["artifact"] = r.artifact_id.clone().into();
                it["title"] = arts[&r.artifact_id].clone().into();
                it["connection"] = r.conn.clone().into();
                it["url"] = self.view_url(&r.artifact_id).into();
                it["done"] = format!(r#"art do {} {}.done '{{"id":{},"reply":"做了什么"}}'"#, r.artifact_id, r.conn, r.id).into();
                it
            })
            .collect())
    }
}

/// 查看页需要的共享数据信息：是否声明了连接、CSRF、邀请。
pub fn page_info(app: &App, art: &Artifact, who: &Access, creds: &Creds) -> Result<Value> {
    let declared = app.decl(art).ok().flatten().is_some();
    let secret = match (&creds.principal, &who.guest_token) {
        (Some(p), _) => match &p.channel {
            crate::access::Channel::Session(s) => s.clone(),
            _ => String::new(),
        },
        (None, Some(g)) => g.clone(),
        _ => String::new(),
    };
    let csrf = if secret.is_empty() { String::new() } else { app.signer().csrf(&secret) };
    Ok(json!({"declared": declared, "csrf": csrf, "invite": creds.invite}))
}
