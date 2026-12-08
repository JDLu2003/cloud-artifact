//! 数据库。
//!
//! 控制库（artifact.db）的每次写入都是一个“语句批次”，经集群在每台机器上按同样顺序执行，
//! 格式与 Go 版完全一致，新旧节点可以混在一个集群里。连接按用途分成三类：
//!
//! - 试执行：写节点上在真实事务里执行，记下语句和影响行数，回滚后再提交批次；
//! - 状态机：只执行复制来的批次（`apply`）和整体恢复（`restore`）；
//! - 只读：连接池。
//!
//! 运行库（runtime.db）只写在写节点本机，直接在事务里写，见 [`Local`]。

use crate::error::{Error, Result};
use rusqlite::types::{FromSql, ToSql, ToSqlOutput, Value as SqlValue};
use rusqlite::{Connection, Row};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

// ---------- 参数 ----------

/// 带类型的参数。JSON 编码与 Go 版的 `Arg` 相同：`{"i":1}`、`{"s":"x"}`、`{}` 为 NULL。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Val {
    #[serde(skip_serializing_if = "Option::is_none")]
    i: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    f: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    s: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    b: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    t: Option<bool>,
}

impl ToSql for Val {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        use base64::Engine;
        Ok(ToSqlOutput::Owned(match self {
            Val { i: Some(n), .. } => SqlValue::Integer(*n),
            Val { f: Some(x), .. } => SqlValue::Real(*x),
            Val { s: Some(s), .. } => SqlValue::Text(s.clone()),
            Val { b: Some(b), .. } => SqlValue::Blob(base64::engine::general_purpose::STANDARD.decode(b).unwrap_or_default()),
            Val { t: Some(t), .. } => SqlValue::Integer(*t as i64),
            _ => SqlValue::Null,
        }))
    }
}

macro_rules! val_from {
    ($field:ident: $($t:ty => $conv:expr),*) => {$(
        impl From<$t> for Val {
            fn from(v: $t) -> Val { Val { $field: Some(($conv)(v)), ..Val::default() } }
        }
    )*};
}
val_from!(i: i64 => |v| v, i32 => |v: i32| v as i64, usize => |v: usize| v as i64, u64 => |v: u64| v as i64);
val_from!(s: &str => |v: &str| v.to_string(), String => |v| v, &String => |v: &String| v.clone());
val_from!(f: f64 => |v| v);
val_from!(t: bool => |v| v);

impl<T: Into<Val>> From<Option<T>> for Val {
    fn from(v: Option<T>) -> Val {
        v.map(Into::into).unwrap_or_default()
    }
}

/// 参数列表：`p![id, name, None::<i64>]`。
#[macro_export]
macro_rules! p {
    ($($e:expr),* $(,)?) => { vec![$($crate::db::Val::from($e)),*] };
}

// ---------- 行映射 ----------

pub trait FromRow: Sized {
    fn from_row(r: &Row) -> rusqlite::Result<Self>;
}

macro_rules! tuple_row {
    ($($t:ident $i:tt),+) => {
        impl<$($t: FromSql),+> FromRow for ($($t,)+) {
            fn from_row(r: &Row) -> rusqlite::Result<Self> { Ok(($(r.get($i)?,)+)) }
        }
    };
}
tuple_row!(A 0);
tuple_row!(A 0, B 1);
tuple_row!(A 0, B 1, C 2);
tuple_row!(A 0, B 1, C 2, D 3);

/// 按 SELECT 的列序把一行映射到结构体：`row_struct!(User { id, name, .. })`。
#[macro_export]
macro_rules! row_struct {
    ($t:ident { $($f:ident),* $(,)? }) => {
        impl $crate::db::FromRow for $t {
            fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Self> {
                let mut _i = 0usize;
                Ok($t { $($f: { let v = r.get(_i)?; _i += 1; v },)* ..Default::default() })
            }
        }
    };
}

fn query<T: FromRow>(c: &Connection, sql: &str, params: &[Val]) -> Result<Vec<T>> {
    let mut st = c.prepare_cached(sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(params), |r| T::from_row(r))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// 只读查询的公共方法（连接池、试执行事务都用它）。
pub trait Read {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R>;

    fn rows<T: FromRow>(&self, sql: &str, params: &[Val]) -> Result<Vec<T>> {
        self.with(|c| query(c, sql, params))
    }
    fn row<T: FromRow>(&self, sql: &str, params: &[Val]) -> Result<Option<T>> {
        Ok(self.rows(sql, params)?.into_iter().next())
    }
    /// 单个值；没有行时取默认值。
    fn val<T: FromSql + Default>(&self, sql: &str, params: &[Val]) -> Result<T> {
        Ok(self.row::<(T,)>(sql, params)?.map(|r| r.0).unwrap_or_default())
    }
}

// ---------- 连接 ----------

fn open(path: &Path) -> Result<Connection> {
    let c = Connection::open(path)?;
    c.busy_timeout(std::time::Duration::from_secs(8))?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
    Ok(c)
}

/// 按 PRAGMA user_version 依次执行尚未执行的迁移。
fn migrate(c: &mut Connection, steps: &[&str]) -> Result<()> {
    let ver: usize = c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
    for (i, step) in steps.iter().enumerate().skip(ver) {
        let tx = c.transaction()?;
        tx.execute_batch(step).map_err(|e| Error::internal(format!("migration {}: {e}", i + 1)))?;
        tx.execute_batch(&format!("PRAGMA user_version = {}", i + 1))?;
        tx.commit()?;
    }
    Ok(())
}

/// 只读连接池：按需打开，用完放回。
struct Pool {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
}

impl Read for Pool {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        let c = match self.idle.lock().unwrap().pop() {
            Some(c) => c,
            None => open(&self.path)?,
        };
        let r = f(&c);
        let mut idle = self.idle.lock().unwrap();
        if idle.len() < 8 {
            idle.push(c);
        }
        r
    }
}

fn vacuum_into(c: &Connection, dest: &Path) -> Result<()> {
    c.execute("VACUUM INTO ?1", [dest.to_string_lossy()])?;
    Ok(())
}

/// 用快照文件整体替换 `dst` 的内容（SQLite 在线备份接口），其他连接无需重建。
fn restore_from(dst: &mut Connection, snapshot: &Path) -> Result<()> {
    let src = Connection::open(snapshot)?;
    let b = rusqlite::backup::Backup::new(&src, dst)?;
    b.run_to_completion(256, std::time::Duration::ZERO, None)?;
    Ok(())
}

fn temp_path(dir: &Path, tag: &str) -> PathBuf {
    dir.join(format!(".{tag}-{}.db", crate::now_nanos()))
}

// ---------- 复制的控制库 ----------

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Stmt {
    pub q: String,
    #[serde(rename = "a", default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<Val>,
    #[serde(rename = "e")]
    pub expect: i64,
}

#[derive(Serialize, Deserialize, Default)]
struct Batch {
    stmts: Vec<Stmt>,
}

/// 批次中最后一条语句的结果。
#[derive(Serialize, Deserialize, Default, Debug, Clone, Copy)]
pub struct Exec {
    pub last_id: i64,
    pub rows: i64,
}

/// 与 Go 版 store.ErrConflict 相同的文字，跨节点传递冲突结果时按它识别。
pub const CONFLICT: &str = "数据已被并发修改，请重试";
const APPLIED_KEY: &str = "cluster.applied";

/// 把批次提交到集群；返回执行结果，或各节点一致的失败原因。
pub type Submit = Arc<dyn Fn(Vec<u8>) -> std::result::Result<Vec<u8>, String> + Send + Sync>;

pub struct Db {
    path: PathBuf,
    pool: Pool,
    trial: Mutex<Connection>,
    fsm: Mutex<Connection>,
    applied: AtomicU64,
    /// 每执行一个批次加一，供缓存（例如设置）判断是否过期。
    pub generation: AtomicU64,
    submit: RwLock<Option<Submit>>,
    on_apply: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    pending: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    views: HashMap<String, i64>,
    keys: HashMap<i64, (i64, String)>,
}

impl Read for Db {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        self.pool.with(f)
    }
}

impl Db {
    pub fn open(path: PathBuf) -> Result<Db> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut fsm = open(&path)?;
        migrate(&mut fsm, crate::schema::CONTROL)?;
        let db = Db {
            pool: Pool { path: path.clone(), idle: Mutex::new(vec![]) },
            trial: Mutex::new(open(&path)?),
            fsm: Mutex::new(fsm),
            path,
            applied: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            submit: RwLock::new(None),
            on_apply: Mutex::new(vec![]),
            pending: Mutex::new(Pending::default()),
        };
        db.load_applied()?;
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_applied(&self) -> Result<()> {
        let v: String = self.val("SELECT value FROM kv WHERE key=?", &crate::p![APPLIED_KEY])?;
        self.applied.store(v.parse().unwrap_or(0), Ordering::SeqCst);
        Ok(())
    }

    /// 已应用的位置（状态机接口）。
    pub fn applied(&self) -> u64 {
        self.applied.load(Ordering::SeqCst)
    }

    /// 设置集群提交入口；不设置时在本地执行（单机）。
    pub fn set_submit(&self, s: Submit) {
        *self.submit.write().unwrap() = Some(s);
    }

    /// 批次执行成功后调用（例如触发备份）。
    pub fn on_apply(&self, f: Arc<dyn Fn() + Send + Sync>) {
        self.on_apply.lock().unwrap().push(f);
    }

    fn submit(&self, stmts: Vec<Stmt>) -> Result<Exec> {
        let raw = serde_json::to_vec(&Batch { stmts })?;
        let submit = self.submit.read().unwrap().clone();
        let out = match submit {
            Some(s) => s(raw),
            None => {
                let fsm = self.fsm.lock().unwrap();
                self.apply_locked(&fsm, self.applied() + 1, &raw)
            }
        };
        match out {
            Ok(b) => Ok(serde_json::from_slice(&b).unwrap_or_default()),
            Err(e) if e == CONFLICT => Err(Error::new(409, "conflict", "版本冲突：有另一个写入同时修改了这条数据，请重试。")),
            Err(e) if e.contains("UNIQUE") => Err(Error::new(400, "duplicate", e)),
            Err(e) => Err(Error::internal(e)),
        }
    }

    /// 提交一条写语句。
    pub fn exec(&self, sql: &str, params: Vec<Val>) -> Result<Exec> {
        self.submit(vec![Stmt { q: sql.into(), args: params, expect: -1 }])
    }

    /// 在写节点上试执行 `f`，然后把记下的语句作为一个批次提交。`f` 出错时什么都不提交。
    /// 试执行事务在提交批次之前就已回滚，不会和状态机执行互相等待。
    pub fn tx<R>(&self, f: impl FnOnce(&Trial) -> Result<R>) -> Result<R> {
        let gate = self.trial.lock().unwrap();
        let (out, stmts) = {
            gate.execute_batch("BEGIN IMMEDIATE")?;
            let t = Trial { conn: &gate, stmts: Mutex::new(vec![]) };
            let out = f(&t);
            gate.execute_batch("ROLLBACK")?;
            (out?, t.stmts.into_inner().unwrap())
        };
        if !stmts.is_empty() {
            self.submit(stmts)?;
        }
        drop(gate);
        Ok(out)
    }

    /// 执行一个批次（状态机接口）。无论成功与否都把已应用位置推进到 `pos`；
    /// 失败原因作为结果返回，在各节点上一致。
    pub fn apply(&self, pos: u64, raw: &[u8]) -> std::result::Result<Vec<u8>, String> {
        let fsm = self.fsm.lock().unwrap();
        self.apply_locked(&fsm, pos, raw)
    }

    fn apply_locked(&self, c: &Connection, pos: u64, raw: &[u8]) -> std::result::Result<Vec<u8>, String> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let fatal = |e: rusqlite::Error| -> ! { panic!("数据库写入失败，无法继续复制: {e}") };
        let mark = |c: &Connection| {
            c.execute("INSERT INTO kv(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", (APPLIED_KEY, pos.to_string()))
        };
        let batch: Batch = match serde_json::from_slice(raw) {
            Ok(b) => b,
            Err(e) => {
                mark(c).unwrap_or_else(|e| fatal(e));
                self.applied.store(pos, Ordering::SeqCst);
                return Err(format!("命令格式错误: {e}"));
            }
        };
        c.execute_batch("BEGIN IMMEDIATE").unwrap_or_else(|e| fatal(e));
        let mut res = Exec::default();
        let mut failure = None;
        for st in &batch.stmts {
            match c.execute(&st.q, rusqlite::params_from_iter(&st.args)) {
                Ok(n) => {
                    res = Exec { last_id: c.last_insert_rowid(), rows: n as i64 };
                    if st.expect >= 0 && res.rows != st.expect {
                        failure = Some(CONFLICT.to_string());
                        break;
                    }
                }
                Err(e) => {
                    failure = Some(e.to_string());
                    break;
                }
            }
        }
        if failure.is_some() {
            c.execute_batch("ROLLBACK").unwrap_or_else(|e| fatal(e));
        }
        mark(c).unwrap_or_else(|e| fatal(e));
        if failure.is_none() {
            c.execute_batch("COMMIT").unwrap_or_else(|e| fatal(e));
        }
        self.applied.store(pos, Ordering::SeqCst);
        if let Some(e) = failure {
            return Err(e);
        }
        for f in self.on_apply.lock().unwrap().iter().cloned() {
            std::thread::spawn(move || f());
        }
        Ok(serde_json::to_vec(&res).unwrap())
    }

    /// 输出整个数据库（状态机接口）。已应用位置在 kv 表里，随数据一起导出。
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        let tmp = temp_path(self.path.parent().unwrap(), "snapshot");
        let r = {
            let fsm = self.fsm.lock().unwrap();
            vacuum_into(&fsm, &tmp).and_then(|_| Ok(std::fs::read(&tmp)?))
        };
        let _ = std::fs::remove_file(&tmp);
        r
    }

    /// 用快照替换整个数据库（状态机接口）。
    pub fn restore(&self, data: &[u8]) -> Result<()> {
        let tmp = temp_path(self.path.parent().unwrap(), "restore");
        std::fs::write(&tmp, data)?;
        let r = {
            let mut fsm = self.fsm.lock().unwrap();
            restore_from(&mut fsm, &tmp).and_then(|_| migrate(&mut fsm, crate::schema::CONTROL))
        };
        let _ = std::fs::remove_file(&tmp);
        self.generation.fetch_add(1, Ordering::SeqCst);
        r?;
        self.load_applied()
    }

    /// 把数据库在线导出到一个新文件。
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        self.with(|c| vacuum_into(c, dest))
    }

    pub fn size(&self) -> i64 {
        ["", "-wal", "-shm"]
            .iter()
            .filter_map(|s| std::fs::metadata(format!("{}{s}", self.path.display())).ok())
            .map(|m| m.len() as i64)
            .sum()
    }

    // ---- 高频小写入：先在内存里累积，定期合并成一个批次 ----

    pub fn inc_views(&self, id: &str) {
        *self.pending.lock().unwrap().views.entry(id.to_string()).or_default() += 1;
    }

    pub fn touch_key(&self, id: i64, ip: &str) {
        self.pending.lock().unwrap().keys.insert(id, (crate::now(), ip.to_string()));
    }

    /// 提交累积的浏览量和 Key 使用记录；失败时放回，下次再试。
    pub fn flush_pending(&self) {
        let p = std::mem::take(&mut *self.pending.lock().unwrap());
        if p.views.is_empty() && p.keys.is_empty() {
            return;
        }
        let mut stmts = vec![];
        for (id, n) in &p.views {
            stmts.push(Stmt { q: "UPDATE artifacts SET views=views+? WHERE id=?".into(), args: crate::p![*n, id], expect: -1 });
        }
        for (id, (at, ip)) in &p.keys {
            stmts.push(Stmt { q: "UPDATE api_keys SET last_used_at=?, last_ip=? WHERE id=?".into(), args: crate::p![*at, ip, *id], expect: -1 });
        }
        if self.submit(stmts).is_err() {
            let mut cur = self.pending.lock().unwrap();
            for (id, n) in p.views {
                *cur.views.entry(id).or_default() += n;
            }
            for (id, t) in p.keys {
                cur.keys.entry(id).or_insert(t);
            }
        }
    }

    // ---- 键值 ----

    pub fn kv(&self, key: &str) -> Result<Option<String>> {
        Ok(self.row::<(String,)>("SELECT value FROM kv WHERE key=?", &crate::p![key])?.map(|r| r.0))
    }

    pub fn set_kv(&self, key: &str, value: &str) -> Result<()> {
        self.exec("INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", crate::p![key, value])?;
        Ok(())
    }
}

/// 试执行中的事务：写语句真实执行并被记下，读语句看得到本事务之前的写入。
pub struct Trial<'a> {
    conn: &'a Connection,
    stmts: Mutex<Vec<Stmt>>,
}

impl Trial<'_> {
    pub fn exec(&self, sql: &str, params: Vec<Val>) -> Result<i64> {
        let n = self.conn.execute(sql, rusqlite::params_from_iter(&params)).map_err(|e| {
            if e.to_string().contains("UNIQUE") { Error::new(409, "conflict", CONFLICT) } else { Error::from(e) }
        })? as i64;
        self.stmts.lock().unwrap().push(Stmt { q: sql.into(), args: params, expect: n });
        Ok(n)
    }
}

impl Read for Trial<'_> {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        f(self.conn)
    }
}

// ---------- 本机的运行库 ----------

/// 只写在本机的数据库：直接在事务里写，记下最后写入时间（meta 表的 written_at），供备份比较新旧。
pub struct Local {
    path: PathBuf,
    pool: Pool,
    writer: Mutex<Connection>,
    written: AtomicI64,
}

impl Read for Local {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        self.pool.with(f)
    }
}

/// 本机写事务。
pub struct Tx<'a>(&'a Connection);

impl Tx<'_> {
    pub fn exec(&self, sql: &str, params: Vec<Val>) -> Result<usize> {
        Ok(self.0.execute(sql, rusqlite::params_from_iter(&params))?)
    }
}

impl Read for Tx<'_> {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        f(self.0)
    }
}

fn written_at(c: &Connection) -> i64 {
    c.query_row("SELECT value FROM meta WHERE key='written_at'", [], |r| r.get(0)).unwrap_or(0)
}

impl Local {
    pub fn open(path: PathBuf) -> Result<Local> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut w = open(&path)?;
        migrate(&mut w, crate::schema::RUNTIME)?;
        let written = written_at(&w);
        Ok(Local { pool: Pool { path: path.clone(), idle: Mutex::new(vec![]) }, writer: Mutex::new(w), path, written: AtomicI64::new(written) })
    }

    /// 最后一次写入的时间（纳秒），从未写入时为 0。
    pub fn written_at(&self) -> i64 {
        self.written.load(Ordering::SeqCst)
    }

    pub fn write<R>(&self, f: impl FnOnce(&Tx) -> Result<R>) -> Result<R> {
        let c = self.writer.lock().unwrap();
        c.execute_batch("BEGIN IMMEDIATE")?;
        let r = f(&Tx(&c)).and_then(|r| {
            let at = crate::now_nanos().max(self.written_at() + 1);
            c.execute("INSERT INTO meta(key,value) VALUES('written_at',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [at])?;
            c.execute_batch("COMMIT")?;
            self.written.store(at, Ordering::SeqCst);
            Ok(r)
        });
        if r.is_err() {
            let _ = c.execute_batch("ROLLBACK");
        }
        r
    }

    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        self.with(|c| vacuum_into(c, dest))
    }

    pub fn snapshot(&self) -> Result<Vec<u8>> {
        let tmp = temp_path(self.path.parent().unwrap(), "runtime-snapshot");
        let r = self.backup_to(&tmp).and_then(|_| Ok(std::fs::read(&tmp)?));
        let _ = std::fs::remove_file(&tmp);
        r
    }

    /// 快照比本机数据新时用它替换本机数据，返回是否替换了。
    pub fn restore_if_newer(&self, data: &[u8]) -> Result<bool> {
        let tmp = temp_path(self.path.parent().unwrap(), "runtime-restore");
        std::fs::write(&tmp, data)?;
        let r = (|| {
            let at = written_at(&Connection::open(&tmp)?);
            let mut w = self.writer.lock().unwrap();
            if at <= self.written_at() {
                return Ok(false);
            }
            restore_from(&mut w, &tmp)?;
            migrate(&mut w, crate::schema::RUNTIME)?;
            self.written.store(at, Ordering::SeqCst);
            Ok(true)
        })();
        let _ = std::fs::remove_file(&tmp);
        r
    }
}
