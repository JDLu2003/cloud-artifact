//! 凭据的格式：API Key、会话、派生令牌（CSRF、内容、邀请）、密码、VPS 管理器单点登录凭据。
//! 全部与 Go 版逐字节兼容。

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64URL};
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::{Digest, Sha256};

pub const KEY_PREFIX: &str = "art_";
const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

pub fn random_string(n: usize) -> String {
    let mut r = rand::rngs::OsRng;
    (0..n).map(|_| BASE62[r.gen_range(0..62)] as char).collect()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 高熵令牌的存储形式：sha256 十六进制，无需加盐。
pub fn hash_token(t: &str) -> String {
    sha256_hex(t.as_bytes())
}

/// 新的 API Key：明文、展示用前缀、存储用哈希。
pub fn new_api_key() -> (String, String, String) {
    let plain = format!("{KEY_PREFIX}{}", random_string(36));
    let prefix = plain[..KEY_PREFIX.len() + 6].to_string();
    let hash = hash_token(&plain);
    (plain, prefix, hash)
}

pub fn looks_like_key(s: &str) -> bool {
    s.starts_with(KEY_PREFIX) && (KEY_PREFIX.len() + 20..=100).contains(&s.len())
}

pub fn new_session_token() -> String {
    let b: [u8; 32] = rand::rngs::OsRng.r#gen();
    B64URL.encode(b)
}

pub fn b64(data: &[u8]) -> String {
    STANDARD.encode(data)
}

pub fn unb64(s: &str) -> Option<Vec<u8>> {
    STANDARD.decode(s).ok()
}

// ---------- 密码 ----------

pub fn validate_password(pw: &str) -> Result<(), String> {
    match pw.len() {
        0..8 => Err("密码至少 8 位".into()),
        73.. => Err("密码不能超过 72 字节".into()),
        _ => Ok(()),
    }
}

pub fn hash_password(pw: &str) -> Result<String, String> {
    validate_password(pw)?;
    let h = bcrypt::hash_with_result(pw, 11).map_err(|e| e.to_string())?;
    Ok(h.format_for_version(bcrypt::Version::TwoA))
}

/// 用户不存在时仍做一次比较，避免通过耗时判断用户是否存在。
pub fn check_password(hash: &str, pw: &str) -> bool {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if hash.is_empty() {
        let _ = bcrypt::verify(pw, DUMMY.get_or_init(|| bcrypt::hash("not-a-real-password", 11).unwrap()));
        return false;
    }
    bcrypt::verify(pw, hash).unwrap_or(false)
}

// ---------- 派生令牌 ----------

fn mac(key: &[u8], parts: &[&str]) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(key).unwrap();
    m.update(parts.join("|").as_bytes());
    B64URL.encode(&m.finalize().into_bytes()[..15])
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// 由主密钥派生各种令牌。内容令牌用单独派生的密钥，交给 Worker 校验，泄露也不能伪造会话。
pub struct Signer {
    key: Vec<u8>,
    content_key: Vec<u8>,
}

impl Signer {
    pub fn new(secret: &str) -> Signer {
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(b"content-token-key");
        Signer { key: secret.as_bytes().to_vec(), content_key: m.finalize().into_bytes().to_vec() }
    }

    /// 内容令牌的签名密钥（base64url），用于配置 Worker。
    pub fn content_key(&self) -> String {
        B64URL.encode(&self.content_key)
    }

    /// 访问某个版本的令牌：`<过期时间 base36>.<签名>`。
    pub fn content_token(&self, id: &str, version: i64, ttl_secs: i64) -> String {
        let exp = base36(crate::now() + ttl_secs);
        let sig = mac(&self.content_key, &["c", id, &version.to_string(), &exp]);
        format!("{exp}.{sig}")
    }

    pub fn verify_content_token(&self, tok: &str, id: &str, version: i64) -> bool {
        let Some((exp, sig)) = tok.split_once('.') else { return false };
        match i64::from_str_radix(exp, 36) {
            Ok(t) if crate::now() <= t => same(sig, &mac(&self.content_key, &["c", id, &version.to_string(), exp])),
            _ => false,
        }
    }

    /// 由会话（或访客）令牌派生的 CSRF 令牌。
    pub fn csrf(&self, secret: &str) -> String {
        mac(&self.key, &["csrf", secret])
    }

    pub fn verify_csrf(&self, secret: &str, tok: &str) -> bool {
        same(tok, &self.csrf(secret))
    }

    /// 邀请链接里的令牌：`<邀请 ID>.<签名>`，由密钥派生，不需要保存。
    pub fn invite_token(&self, artifact: &str, invite: &str) -> String {
        format!("{invite}.{}", mac(&self.key, &["invite", artifact, invite]))
    }

    /// 校验邀请令牌，返回邀请 ID。
    pub fn verify_invite(&self, artifact: &str, tok: &str) -> Option<String> {
        let id = tok.split_once('.')?.0;
        (!id.is_empty() && same(tok, &self.invite_token(artifact, id))).then(|| id.to_string())
    }
}

fn base36(mut n: i64) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = vec![];
    loop {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

// ---------- VPS 管理器单点登录 ----------

#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct PanelTicket {
    iss: String,
    aud: String,
    sub: String,
    iat: i64,
    exp: i64,
    pub jti: String,
}

impl PanelTicket {
    pub fn expires(&self) -> i64 {
        self.exp
    }
}

/// 校验 JWT（EdDSA）的签名、签发方、受众和有效期。
pub fn verify_panel_ticket(pubkey: &[u8; 32], tok: &str, audience: &str) -> Option<PanelTicket> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    if tok.len() > 2048 {
        return None;
    }
    let parts: Vec<&str> = tok.split('.').collect();
    let [h, p, s] = parts[..] else { return None };
    let hdr: serde_json::Value = serde_json::from_slice(&B64URL.decode(h).ok()?).ok()?;
    if hdr["alg"] != "EdDSA" {
        return None;
    }
    let sig = Signature::from_slice(&B64URL.decode(s).ok()?).ok()?;
    VerifyingKey::from_bytes(pubkey).ok()?.verify(format!("{h}.{p}").as_bytes(), &sig).ok()?;
    let t: PanelTicket = serde_json::from_slice(&B64URL.decode(p).ok()?).ok()?;
    let n = crate::now();
    let ok = t.iss == "vps-manager"
        && t.aud == audience
        && t.sub == "admin"
        && !t.jti.is_empty()
        && t.jti.len() <= 64
        && t.iat <= n + 30
        && t.exp + 30 >= n
        && t.exp - t.iat <= 120
        && t.exp > t.iat;
    ok.then_some(t)
}

// ---------- 限流 ----------

/// 按键计数的令牌桶：每分钟 `per_min` 次，突发上限等于 `per_min`。
#[derive(Default)]
pub struct Limiter {
    buckets: std::sync::Mutex<std::collections::HashMap<String, (f64, std::time::Instant)>>,
}

impl Limiter {
    /// 能否通过；不能时返回需要等待的秒数。
    pub fn allow(&self, key: &str, per_min: i64) -> Result<(), u64> {
        if per_min <= 0 {
            return Ok(());
        }
        let now = std::time::Instant::now();
        let rate = per_min as f64 / 60.0;
        let mut m = self.buckets.lock().unwrap();
        if m.len() > 100_000 {
            m.retain(|_, b| now.duration_since(b.1).as_secs() < 1800);
        }
        let b = m.entry(key.to_string()).or_insert((per_min as f64, now));
        b.0 = (b.0 + now.duration_since(b.1).as_secs_f64() * rate).min(per_min as f64);
        b.1 = now;
        if b.0 >= 1.0 {
            b.0 -= 1.0;
            Ok(())
        } else {
            Err(((1.0 - b.0) / rate) as u64 + 1)
        }
    }

    /// 令牌是否已经用完（不消耗）。
    pub fn blocked(&self, key: &str, per_min: i64) -> bool {
        let m = self.buckets.lock().unwrap();
        m.get(key).is_some_and(|b| b.0 + b.1.elapsed().as_secs_f64() * per_min as f64 / 60.0 < 1.0)
    }
}
