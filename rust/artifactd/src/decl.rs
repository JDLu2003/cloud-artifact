//! 版本里的 artifact.json：页面要用哪些连接、各用什么后端、谁能读、谁能做哪个动作。
//! 只负责解析和校验；执行在 connections 模块。

use crate::access::Role;
use serde::Serialize;
use serde_json::{Map, Value};

pub const FILE: &str = "artifact.json";

#[derive(Serialize, Clone, Debug)]
pub struct Arg {
    pub name: &'static str,
    pub doc: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

#[derive(Clone, Debug)]
pub struct Action {
    pub name: &'static str,
    pub doc: &'static str,
    pub args: &'static [Arg],
    pub example: &'static str,
    pub role: Need,
    pub any_fields: bool,
    /// 针对某条已有记录的动作，可以设为“记录的创建者”。
    pub per_record: bool,
}

#[derive(Debug)]
pub struct Backend {
    pub name: &'static str,
    pub doc: &'static str,
    pub shape: &'static str,
    pub state: &'static str,
    pub read: Role,
    pub actions: &'static [Action],
}

impl Backend {
    pub fn action(&self, name: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.name == name)
    }
    pub fn action_names(&self) -> Vec<String> {
        self.actions.iter().map(|a| a.name.to_string()).collect()
    }
}

/// 动作要求的身份：至少某个角色，或者是记录的创建者（所有者也可以）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Need {
    Role(Role),
    Author,
}

impl Need {
    pub fn parse(s: &str) -> Option<Need> {
        if s == "author" { Some(Need::Author) } else { Role::parse(s).map(Need::Role) }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Need::Role(r) => r.as_str(),
            Need::Author => "author",
        }
    }
    pub fn zh(&self) -> &'static str {
        match self {
            Need::Role(r) => r.zh(),
            Need::Author => "记录的创建者",
        }
    }
    /// 角色层面能否做（author 还要再按记录判断）。
    pub fn allows(&self, role: Role) -> bool {
        match self {
            Need::Role(r) => role >= *r,
            Need::Author => role >= Role::Guest,
        }
    }
}

const fn arg(name: &'static str, doc: &'static str, required: bool) -> Arg {
    Arg { name, doc, required }
}

const ID: &[Arg] = &[arg("id", "记录编号", true)];

pub static BACKENDS: &[Backend] = &[
    Backend {
        name: "inbox",
        shape: "list",
        read: Role::Owner,
        doc: "收件箱：所有者把事项交付给 agent，agent 处理后写回结果",
        state: r#"{"items":[{"id":1,"text":"…","refs":[],"status":"open","reply":"","_by":{"id":"u:1","name":"林"},"_at":1760000000}]}"#,
        actions: &[
            Action { name: "deliver", doc: "交付一件事项给 agent", role: Need::Role(Role::Owner), any_fields: false, per_record: false,
                args: &[arg("text", "要 agent 做什么", true), arg("refs", "相关记录，例如 [{\"connection\":\"notes\",\"id\":3}]", false)],
                example: r#"{"text":"按这三条意见修改第二节","refs":[{"connection":"notes","id":3}]}"# },
            Action { name: "done", doc: "把事项标为完成，并写回结果", role: Need::Role(Role::Owner), any_fields: false, per_record: false,
                args: &[arg("id", "事项编号", true), arg("reply", "给所有者的说明", false)], example: r#"{"id":1,"reply":"已改，见 v5"}"# },
            Action { name: "remove", doc: "删除一件事项", role: Need::Role(Role::Owner), any_fields: false, per_record: false,
                args: &[arg("id", "事项编号", true)], example: r#"{"id":1}"# },
        ],
    },
    Backend {
        name: "store",
        shape: "list",
        read: Role::Reader,
        doc: "长期保存的记录。每条记录是一个 JSON 对象，带编号、创建者和时间",
        state: r#"{"items":[{"id":1,"title":"…","_by":{"id":"u:1","name":"林"},"_at":1760000000}]}"#,
        actions: &[
            Action { name: "add", doc: "新增一条记录，返回编号", role: Need::Role(Role::Member), any_fields: true, per_record: false,
                args: &[], example: r#"{"title":"校对文案"}"# },
            Action { name: "update", doc: "修改一条记录的部分字段", role: Need::Role(Role::Member), any_fields: true, per_record: true,
                args: ID, example: r#"{"id":1,"done":true}"# },
            Action { name: "set", doc: "按 key 写入一条记录，已有则整条替换。key 写 \"me\" 表示当前参与者自己的那条", role: Need::Role(Role::Member), any_fields: true, per_record: true,
                args: &[arg("key", "记录的唯一键，或 \"me\"", true)], example: r#"{"key":"me","choice":"B"}"# },
            Action { name: "remove", doc: "删除一条记录", role: Need::Role(Role::Member), any_fields: false, per_record: true,
                args: ID, example: r#"{"id":1}"# },
            Action { name: "clear", doc: "删除全部记录", role: Need::Role(Role::Owner), any_fields: false, per_record: false,
                args: &[], example: "{}" },
        ],
    },
];

/// `about` 的最大字数。
const ABOUT_MAX: usize = 500;

const PLANNED: &[(&str, &str)] = &[("files", "文件"), ("llm", "模型问答"), ("room", "多人房间")];

#[derive(Debug, Clone)]
pub struct Conn {
    pub name: String,
    pub backend: &'static Backend,
    pub read: Role,
    /// 动作 → 要求（已补全默认值），按后端定义的顺序。
    pub can: Vec<(&'static str, Need)>,
    pub limit: i64,
    /// 制作者写的说明，原样显示给其他 agent；为空时没有写。
    pub about: String,
}

impl Conn {
    pub fn need(&self, action: &str) -> Need {
        self.can.iter().find(|(a, _)| *a == action).map(|x| x.1).unwrap_or(Need::Role(Role::Owner))
    }
    pub fn rules(&self) -> Map<String, Value> {
        self.can.iter().map(|(a, n)| (a.to_string(), n.as_str().into())).collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Decl {
    pub conns: Vec<Conn>,
}

impl Decl {
    pub fn conn(&self, name: &str) -> Option<&Conn> {
        self.conns.iter().find(|c| c.name == name)
    }
    pub fn names(&self) -> Vec<String> {
        self.conns.iter().map(|c| c.name.clone()).collect()
    }
}

macro_rules! bad {
    ($($a:tt)+) => { Err(format!("{FILE}：{}", format!($($a)+))) };
}

fn backend_list() -> String {
    BACKENDS.iter().map(|b| b.name).collect::<Vec<_>>().join("、")
}

/// 解析声明。`max_limit` 是连接记录数的上限（运营设置）。
pub fn parse(src: &[u8], default_limit: i64, max_limit: i64) -> Result<Decl, String> {
    let src = src.strip_prefix(b"\xef\xbb\xbf").unwrap_or(src);
    let top: Map<String, Value> = match serde_json::from_slice(src) {
        Ok(Value::Object(m)) => m,
        Ok(_) => return bad!("不是合法的 JSON：顶层必须是对象"),
        Err(e) => return bad!("不是合法的 JSON：{e}"),
    };
    if let Some(k) = top.keys().find(|k| *k != "connections" && *k != "$schema") {
        return bad!("不认识的字段 {k:?}，顶层只有 connections");
    }
    let Some(conns) = top.get("connections") else {
        return bad!("缺少 connections，例如 {{\"connections\":{{\"tasks\":\"store\"}}}}");
    };
    let Value::Object(conns) = conns else {
        return bad!("connections 必须是对象，例如 {{\"tasks\":\"store\"}}");
    };
    let conns = conns.iter().map(|(n, v)| parse_conn(n, v, default_limit, max_limit)).collect::<Result<_, _>>()?;
    Ok(Decl { conns })
}

fn parse_conn(name: &str, raw: &Value, default_limit: i64, max_limit: i64) -> Result<Conn, String> {
    if name == "me" {
        return bad!("连接名 {name:?} 是保留名字，当前访问者的身份用 art.connect(\"me\") 读取，不需要声明");
    }
    let ok = regex::Regex::new(r"^[a-z][a-z0-9_]{0,31}$").unwrap().is_match(name);
    if !ok {
        return bad!("连接名 {name:?} 不合法：用小写字母开头，只含小写字母、数字和下划线，最长 32 个字符");
    }
    let empty = Map::new();
    let (use_, fields) = match raw {
        Value::String(s) => (s.trim().to_string(), &empty),
        Value::Object(m) => {
            let full = "完整写法是 {\"use\":\"store\",\"read\":\"reader\",\"do\":{\"add\":\"guest\"},\"limit\":1000}";
            if let Some(k) = m.keys().find(|k| !["use", "read", "do", "limit", "about"].contains(&k.as_str())) {
                return bad!("connections.{name} 写错了：不认识的字段 {k:?}，可用的有 use、read、do、limit、about。{full}");
            }
            match m.get("use") {
                None | Some(Value::Null) => (String::new(), m),
                Some(Value::String(s)) => (s.trim().to_string(), m),
                Some(_) => return bad!("connections.{name} 写错了：use 必须是字符串。{full}"),
            }
        }
        _ => return bad!("connections.{name} 写错了：要么是后端名字，要么是对象"),
    };
    let backend = backend_for(name, &use_)?;
    let mut c = Conn {
        name: name.into(),
        backend,
        read: backend.read,
        can: backend.actions.iter().map(|a| (a.name, a.role)).collect(),
        limit: default_limit,
        about: String::new(),
    };
    match fields.get("read") {
        None | Some(Value::Null) => {}
        Some(Value::String(r)) if r.is_empty() => {}
        Some(Value::String(r)) => match Role::parse(r) {
            Some(r) if r > Role::None => c.read = r,
            _ => return bad!("connections.{name}.read 是 {r:?}，可用的角色有 reader、guest、member、owner"),
        },
        Some(_) => return bad!("connections.{name}.read 必须是角色名"),
    }
    match fields.get("do") {
        None | Some(Value::Null) => {}
        Some(Value::String(all)) => {
            let need = check_need(name, "*", all, None)?;
            for (act, n) in c.can.iter_mut() {
                if need != Need::Author || backend.action(act).unwrap().per_record {
                    *n = need;
                }
            }
        }
        Some(Value::Object(m)) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            for k in keys {
                let Some(act) = backend.action(k) else {
                    let names = backend.action_names();
                    return bad!("connections.{name}.do 里的 {k:?} 不是 {} 的动作，可用的有 {}{}", backend.name, names.join("、"), suggest(k, &names));
                };
                let Value::String(r) = &m[k] else {
                    return bad!("connections.{name}.do 要么是一个角色（如 \"guest\"），要么是 {{动作: 角色}}");
                };
                let need = check_need(name, k, r, Some(act))?;
                c.can.iter_mut().find(|x| x.0 == act.name).unwrap().1 = need;
            }
        }
        Some(_) => return bad!("connections.{name}.do 要么是一个角色（如 \"guest\"），要么是 {{动作: 角色}}"),
    }
    match fields.get("limit") {
        None | Some(Value::Null) => {}
        Some(v) => match v.as_i64() {
            Some(n) if (1..=max_limit).contains(&n) => c.limit = n,
            _ => return bad!("connections.{name}.limit 要在 1 到 {max_limit} 之间"),
        },
    }
    match fields.get("about") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.chars().count() <= ABOUT_MAX => c.about = s.trim().into(),
        Some(Value::String(_)) => return bad!("connections.{name}.about 最长 {ABOUT_MAX} 个字"),
        Some(_) => return bad!("connections.{name}.about 必须是一段文字，说明这份数据的含义"),
    }
    Ok(c)
}

fn check_need(conn: &str, action: &str, role: &str, act: Option<&Action>) -> Result<Need, String> {
    match Need::parse(role) {
        Some(Need::Author) if act.is_some_and(|a| !a.per_record) => {
            bad!("connections.{conn}.do.{action} 不能设为 author：这个动作不针对某条已有记录")
        }
        Some(Need::Role(Role::Reader)) => {
            bad!("connections.{conn}.do.{action} 不能设为 reader：读者没有身份，动作至少需要 guest（受邀访客）")
        }
        Some(n) if n != Need::Role(Role::None) => Ok(n),
        _ => bad!("connections.{conn}.do.{action} 是 {role:?}，可用的有 guest、member、owner、author"),
    }
}

fn backend_for(name: &str, use_: &str) -> Result<&'static Backend, String> {
    if let Some(b) = BACKENDS.iter().find(|b| b.name == use_) {
        return Ok(b);
    }
    let avail = backend_list();
    if use_.is_empty() {
        return bad!("connections.{name} 没有写后端，例如 \"{name}\": \"store\"。可用的有 {avail}");
    }
    if use_.starts_with("./") || use_.ends_with(".js") {
        return bad!("connections.{name} 指向脚本后端 {use_}，这一版还不支持。目前可用 {avail}");
    }
    if use_.starts_with('@') {
        return bad!("connections.{name} 指向外接后端 {use_}，这一版还不支持。目前可用 {avail}");
    }
    if use_.starts_with("artifact:") {
        return bad!("connections.{name} 连接其他 artifact，这一版还不支持。目前可用 {avail}");
    }
    if let Some((_, zh)) = PLANNED.iter().find(|p| p.0 == use_) {
        return bad!("connections.{name} 的后端 {use_}（{zh}）还没有实现。目前可用 {avail}");
    }
    let names: Vec<String> = BACKENDS.iter().map(|b| b.name.to_string()).collect();
    bad!("connections.{name} 的后端 {use_:?} 不存在。可用的有 {avail}{}", suggest(use_, &names))
}

/// 拼写最接近的候选（编辑距离小于 3），没有时为空。
pub fn suggest(x: &str, cands: &[String]) -> String {
    cands
        .iter()
        .map(|c| (distance(x, c), c))
        .filter(|(d, _)| *d < 3)
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| format!("，最接近的是 {c}"))
        .unwrap_or_default()
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push((prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + (ca != *cb) as usize));
        }
        prev = cur;
    }
    prev[b.len()]
}
