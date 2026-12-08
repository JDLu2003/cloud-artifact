//! 文件存储。每个版本是一份完整快照，对象键为 `<artifact_id>/v<版本号>/<文件路径>`。
//! 后端是本机目录，或 S3 兼容的对象存储（如 Cloudflare R2）。
//!
//! 存在对象存储上时，另外维护给 Cloudflare Worker 的内容分发对象（键以 `_` 开头，GC 不碰）：
//! `_m/<id>.json` 访问控制，`_m/<id>/v<N>.json` 版本清单，`_r/<id>/v<N>/<路径>` 渲染好的页面，
//! `_m/_settings.json` 生成 CSP 用的设置。

use crate::config::S3Config;
use crate::error::{Error, Result};
use bytes::Bytes;
use hmac::{Hmac, Mac};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{LazyLock, RwLock};
use std::time::Duration;

static KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9]{1,32}/v[0-9]+/.+$").unwrap());
static LEGACY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{2}/[0-9a-f]{62}$").unwrap());
static EDGE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^_[mr]/[A-Za-z0-9_]{1,32}(\.json|/.+)$").unwrap());

pub fn key(id: &str, version: i64, path: &str) -> String {
    format!("{id}/v{version}/{path}")
}

/// 符合当前布局的文件键；GC 只处理这类键。
pub fn is_file_key(k: &str) -> bool {
    KEY_RE.is_match(k) && !k.contains("..") && !k.contains("//")
}

pub fn is_legacy_key(k: &str) -> bool {
    LEGACY_RE.is_match(k)
}

fn is_edge_key(k: &str) -> bool {
    EDGE_RE.is_match(k) && !k.contains("..") && !k.contains("//")
}

fn bad_key(k: &str) -> Error {
    Error::internal(format!("invalid key: {k:?}"))
}

/// 本机缺失时从别处（其他机器）取回文件。
pub type Fetch = Box<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

pub enum Backend {
    Local(PathBuf),
    S3(S3),
}

pub struct Blobs {
    pub backend: Backend,
    fetch: RwLock<Option<Fetch>>,
}

impl Blobs {
    pub fn new(backend: Backend) -> Blobs {
        Blobs { backend, fetch: RwLock::new(None) }
    }

    pub fn set_fetch(&self, f: Fetch) {
        *self.fetch.write().unwrap() = Some(f);
    }

    /// 文件在所有机器共用的对象存储上。
    pub fn shared(&self) -> bool {
        matches!(self.backend, Backend::S3(_))
    }

    pub fn put(&self, k: &str, data: &[u8]) -> Result<()> {
        if !is_file_key(k) {
            return Err(bad_key(k));
        }
        self.raw_put(k, data, "")
    }

    fn raw_put(&self, k: &str, data: &[u8], ctype: &str) -> Result<()> {
        match &self.backend {
            Backend::Local(dir) => {
                let p = dir.join(k);
                std::fs::create_dir_all(p.parent().unwrap())?;
                let tmp = p.with_file_name(format!(".tmp-{}", crate::tokens::random_string(8)));
                std::fs::write(&tmp, data)?;
                std::fs::rename(&tmp, &p).inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp);
                })?;
                Ok(())
            }
            Backend::S3(s) => s.put(k, data, ctype),
        }
    }

    /// 只读本机（其他机器拉取时用，避免互相转发形成环路）。
    pub fn read_local(&self, k: &str) -> Result<Option<Bytes>> {
        if !is_file_key(k) {
            return Err(bad_key(k));
        }
        match &self.backend {
            Backend::Local(dir) => match std::fs::read(dir.join(k)) {
                Ok(b) => Ok(Some(b.into())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            },
            Backend::S3(s) => s.get(k),
        }
    }

    /// 读取文件；本机缺失时尝试从别处取回并保存。
    pub fn read(&self, k: &str) -> Result<Option<Bytes>> {
        if let Some(b) = self.read_local(k)? {
            return Ok(Some(b));
        }
        let got = self.fetch.read().unwrap().as_ref().and_then(|f| f(k));
        Ok(got.map(|b| {
            let _ = self.put(k, &b);
            b.into()
        }))
    }

    pub fn has(&self, k: &str) -> bool {
        match &self.backend {
            Backend::Local(dir) => dir.join(k).exists(),
            Backend::S3(s) => s.head(k),
        }
    }

    pub fn delete(&self, k: &str) -> Result<()> {
        if !is_file_key(k) && !is_legacy_key(k) && !is_edge_key(k) {
            return Err(bad_key(k));
        }
        match &self.backend {
            Backend::Local(dir) => match std::fs::remove_file(dir.join(k)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            },
            Backend::S3(s) => s.delete(k),
        }
    }

    /// 全部对象键。
    pub fn list(&self, prefix: &str) -> Result<Vec<String>> {
        match &self.backend {
            Backend::Local(dir) => {
                let mut out = vec![];
                walk(dir, dir, &mut out);
                out.retain(|k| k.starts_with(prefix));
                Ok(out)
            }
            Backend::S3(s) => s.list(prefix),
        }
    }

    /// 本机文件的存在时长；不是本机目录时为 None。
    pub fn age(&self, k: &str) -> Option<Duration> {
        match &self.backend {
            Backend::Local(dir) => std::fs::metadata(dir.join(k)).ok()?.modified().ok()?.elapsed().ok(),
            Backend::S3(_) => None,
        }
    }

    // ---------- 内容分发对象 ----------

    pub fn put_edge(&self, k: &str, data: &[u8], ctype: &str) -> Result<()> {
        if !self.shared() {
            return Ok(());
        }
        if !is_edge_key(k) {
            return Err(bad_key(k));
        }
        self.raw_put(k, data, ctype)
    }

    pub fn delete_edge_prefix(&self, prefix: &str) -> Result<()> {
        if !self.shared() || !prefix.starts_with('_') {
            return Ok(());
        }
        for k in self.list(prefix)?.into_iter().filter(|k| is_edge_key(k)) {
            self.delete(&k)?;
        }
        Ok(())
    }
}

fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            let k = rel.to_string_lossy().replace('\\', "/");
            if !k.rsplit('/').next().unwrap_or("").starts_with(".tmp-") {
                out.push(k);
            }
        }
    }
}

// ---------- S3 兼容存储（AWS 签名 V4，路径风格） ----------

pub struct S3 {
    cfg: S3Config,
    agent: ureq::Agent,
}

const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn uri_encode(s: &str, keep_slash: bool) -> String {
    s.bytes()
        .map(|c| match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (c as char).to_string(),
            b'/' if keep_slash => "/".into(),
            _ => format!("%{c:02X}"),
        })
        .collect()
}

fn hmac(key: &[u8], msg: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).unwrap();
    m.update(msg.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

impl S3 {
    pub fn new(cfg: S3Config) -> Result<S3, String> {
        if cfg.endpoint.is_empty() || cfg.bucket.is_empty() || cfg.access_key.is_empty() || cfg.secret_key.is_empty() {
            return Err("S3 配置不完整：需要 endpoint、bucket、access key、secret key".into());
        }
        if !cfg.endpoint.contains("://") {
            return Err(format!("S3 endpoint 无效：{:?}", cfg.endpoint));
        }
        let agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(60))).build().into();
        Ok(S3 { cfg, agent })
    }

    fn request(&self, method: &str, key: &str, query: &[(&str, String)], body: &[u8], ctype: &str) -> Result<(u16, Vec<u8>)> {
        let (scheme, rest) = self.cfg.endpoint.split_once("://").unwrap();
        let (host, base_path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, String::new()));
        let full_key = if key.is_empty() { String::new() } else { format!("{}{key}", self.cfg.prefix) };
        let canon_path = uri_encode(&format!("{}/{}/{full_key}", base_path.trim_end_matches('/'), self.cfg.bucket), true);
        let mut qs: Vec<String> = query.iter().map(|(k, v)| format!("{}={}", uri_encode(k, false), uri_encode(v, false))).collect();
        qs.sort();
        let canon_query = qs.join("&");
        let body_sha = if body.is_empty() { EMPTY_SHA.to_string() } else { crate::tokens::hex(&Sha256::digest(body)) };
        let now = time::OffsetDateTime::now_utc();
        let amz_date = now.format(time::macros::format_description!("[year][month][day]T[hour][minute][second]Z")).unwrap();
        let day = &amz_date[..8];
        let signed = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!(
            "{method}\n{canon_path}\n{canon_query}\nhost:{host}\nx-amz-content-sha256:{body_sha}\nx-amz-date:{amz_date}\n\n{signed}\n{body_sha}"
        );
        let scope = format!("{day}/{}/s3/aws4_request", self.cfg.region);
        let to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", crate::tokens::hex(&Sha256::digest(canonical.as_bytes())));
        let mut k = hmac(format!("AWS4{}", self.cfg.secret_key).as_bytes(), day);
        for part in [self.cfg.region.as_str(), "s3", "aws4_request"] {
            k = hmac(&k, part);
        }
        let sig = crate::tokens::hex(&hmac(&k, &to_sign));
        let mut url = format!("{scheme}://{host}{canon_path}");
        if !canon_query.is_empty() {
            url = format!("{url}?{canon_query}");
        }
        let auth = format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={sig}", self.cfg.access_key);
        let req = ureq::http::Request::builder()
            .method(method)
            .uri(&url)
            .header("x-amz-date", &amz_date)
            .header("x-amz-content-sha256", &body_sha)
            .header("Authorization", auth);
        let req = if ctype.is_empty() { req } else { req.header("Content-Type", ctype) };
        let mut resp = self.agent.run(req.body(body.to_vec()).map_err(Error::internal)?).map_err(|e| Error::internal(format!("对象存储 {method} 失败：{e}")))?;
        let status = resp.status().as_u16();
        let data = if method == "HEAD" { vec![] } else { resp.body_mut().with_config().limit(u64::MAX).read_to_vec().unwrap_or_default() };
        Ok((status, data))
    }

    fn check(op: &str, (status, body): (u16, Vec<u8>)) -> Result<Vec<u8>> {
        if status / 100 == 2 {
            return Ok(body);
        }
        let msg = String::from_utf8_lossy(&body[..body.len().min(512)]).trim().to_string();
        Err(Error::internal(format!("对象存储 {op} 失败：HTTP {status} {msg}")))
    }

    fn put(&self, k: &str, data: &[u8], ctype: &str) -> Result<()> {
        Self::check("PUT", self.request("PUT", k, &[], data, ctype)?).map(|_| ())
    }

    fn get(&self, k: &str) -> Result<Option<Bytes>> {
        match self.request("GET", k, &[], &[], "")? {
            (404, _) => Ok(None),
            r => Self::check("GET", r).map(|b| Some(b.into())),
        }
    }

    fn head(&self, k: &str) -> bool {
        matches!(self.request("HEAD", k, &[], &[], ""), Ok((200, _)))
    }

    fn delete(&self, k: &str) -> Result<()> {
        match self.request("DELETE", k, &[], &[], "")? {
            (404, _) => Ok(()),
            r => Self::check("DELETE", r).map(|_| ()),
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<Key>(.*?)</Key>").unwrap());
        static NEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<NextContinuationToken>(.*?)</NextContinuationToken>").unwrap());
        let mut keys = vec![];
        let mut token = String::new();
        loop {
            let mut q = vec![("list-type", "2".to_string())];
            let p = format!("{}{prefix}", self.cfg.prefix);
            if !p.is_empty() {
                q.push(("prefix", p));
            }
            if !token.is_empty() {
                q.push(("continuation-token", token.clone()));
            }
            let body = String::from_utf8_lossy(&Self::check("LIST", self.request("GET", "", &q, &[], "")?)?).into_owned();
            keys.extend(KEY.captures_iter(&body).map(|c| xml_unescape(&c[1]).trim_start_matches(&self.cfg.prefix).to_string()));
            match NEXT.captures(&body) {
                Some(c) if body.contains("<IsTruncated>true</IsTruncated>") => token = xml_unescape(&c[1]),
                _ => return Ok(keys),
            }
        }
    }
}
