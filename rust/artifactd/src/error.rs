//! 对外的错误：状态码、机器可读的 code、给人看的说明，以及可选的附加数据。

use serde_json::{Value, json};
use std::fmt;

#[derive(Debug, Clone)]
pub struct Error {
    pub status: u16,
    pub code: &'static str,
    pub msg: String,
    pub data: Option<Value>,
    pub retry_after: Option<u64>,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(status: u16, code: &'static str, msg: impl Into<String>) -> Error {
        Error { status, code, msg: msg.into(), data: None, retry_after: None }
    }
    pub fn with(mut self, data: Value) -> Error {
        self.data = Some(data);
        self
    }
    pub fn body(&self) -> Value {
        let mut e = json!({"code": self.code, "message": self.msg});
        if let Some(d) = &self.data {
            e["data"] = d.clone();
        }
        json!({ "error": e })
    }
    pub fn internal(msg: impl fmt::Display) -> Error {
        Error::new(500, "internal", format!("服务器内部错误：{msg}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Error {}

/// 构造错误：`fail!(404, "not_found", "artifact {} 不存在", id)`。
#[macro_export]
macro_rules! fail {
    ($status:expr, $code:expr, $($arg:tt)+) => {
        $crate::error::Error::new($status, $code, format!($($arg)+))
    };
}

pub fn bad_request(msg: impl Into<String>) -> Error {
    Error::new(400, "bad_request", msg)
}

pub fn not_found(msg: impl Into<String>) -> Error {
    Error::new(404, "not_found", msg)
}

pub fn forbidden(msg: impl Into<String>) -> Error {
    Error::new(403, "forbidden", msg)
}

macro_rules! internal_from {
    ($($t:ty),*) => {$(
        impl From<$t> for Error {
            fn from(e: $t) -> Error { Error::internal(e) }
        }
    )*};
}
internal_from!(rusqlite::Error, std::io::Error, serde_json::Error);
