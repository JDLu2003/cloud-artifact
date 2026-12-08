//! 启动参数：全部来自环境变量（部署拓扑）。运营策略在数据库的 Settings 里，不在这里。

use base64::Engine;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone)]
pub struct Config {
    pub addr: String,
    pub public_url: String,
    pub content_origin: String,
    pub data_dir: PathBuf,
    pub admin_user: String,
    pub admin_password: String,
    pub panel_sso_key: Option<[u8; 32]>,
    pub secret: String,
    pub min_free_disk_mb: i64,
    pub trust_proxy: bool,
    pub max_body_mb: i64,
    pub lint_rules_dir: String,
    pub s3: Option<S3Config>,
    pub backup_delay: Duration,
    pub backup_keep: i64,
    pub runtime_backup_interval: Duration,
    pub runtime_backup_keep: i64,
}

#[derive(Clone, Debug)]
pub struct S3Config {
    pub endpoint: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
    pub prefix: String,
}

pub fn env(key: &str, def: &str) -> String {
    match std::env::var(key) {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => def.to_string(),
    }
}

fn env_int(key: &str, def: i64) -> i64 {
    env(key, "").parse().unwrap_or(def)
}

fn env_bool(key: &str, def: bool) -> bool {
    match env(key, "").to_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => def,
    }
}

/// 读取时长，如 30m、24h；off 或 0 为 0。
fn env_duration(key: &str, def: Duration) -> Result<Duration, String> {
    let v = env(key, "").to_lowercase();
    match v.as_str() {
        "" => return Ok(def),
        "off" | "0" | "false" | "no" => return Ok(Duration::ZERO),
        _ => {}
    }
    parse_duration(&v).ok_or_else(|| format!("{key} 应当是时长（如 30m、24h）或 off，得到 {v:?}"))
}

/// 解析 Go 风格的时长：1h30m、45s、500ms。
pub fn parse_duration(s: &str) -> Option<Duration> {
    let re = regex::Regex::new(r"(\d+(?:\.\d+)?)(ms|h|m|s)").unwrap();
    let mut total = 0f64;
    let mut consumed = 0;
    for c in re.captures_iter(s) {
        let n: f64 = c[1].parse().ok()?;
        total += n * match &c[2] { "h" => 3600.0, "m" => 60.0, "s" => 1.0, _ => 0.001 };
        consumed += c[0].len();
    }
    (consumed == s.len() && consumed > 0).then(|| Duration::from_secs_f64(total))
}

impl Config {
    pub fn load() -> Result<Config, String> {
        let port = env("ARTIFACT_PORT", "8790");
        let data_dir = std::path::absolute(env("ARTIFACT_DATA_DIR", "./data")).map_err(|e| e.to_string())?;
        let bucket = env("ARTIFACT_S3_BUCKET", "");
        let c = Config {
            addr: env("ARTIFACT_ADDR", &format!(":{port}")),
            public_url: env("ARTIFACT_PUBLIC_URL", &format!("http://localhost:{port}")).trim_end_matches('/').to_string(),
            content_origin: env("ARTIFACT_CONTENT_ORIGIN", "").trim_end_matches('/').to_string(),
            data_dir,
            admin_user: env("ARTIFACT_ADMIN_USER", "admin"),
            admin_password: env("ARTIFACT_ADMIN_PASSWORD", ""),
            panel_sso_key: None,
            secret: env("ARTIFACT_SECRET", ""),
            min_free_disk_mb: env_int("ARTIFACT_MIN_FREE_DISK_MB", 300),
            trust_proxy: env_bool("ARTIFACT_TRUST_PROXY", false),
            max_body_mb: env_int("ARTIFACT_MAX_BODY_MB", 64),
            lint_rules_dir: env("ARTIFACT_LINT_RULES", ""),
            s3: (!bucket.is_empty()).then(|| S3Config {
                endpoint: env("ARTIFACT_S3_ENDPOINT", "").trim_end_matches('/').to_string(),
                bucket,
                access_key: env("ARTIFACT_S3_ACCESS_KEY", ""),
                secret_key: env("ARTIFACT_S3_SECRET_KEY", ""),
                region: env("ARTIFACT_S3_REGION", "auto"),
                prefix: env("ARTIFACT_S3_PREFIX", ""),
            }),
            backup_delay: env_duration("ARTIFACT_BACKUP_DELAY", Duration::from_secs(60))?,
            backup_keep: env_int("ARTIFACT_BACKUP_KEEP", 48),
            runtime_backup_interval: env_duration("ARTIFACT_RUNTIME_BACKUP_INTERVAL", Duration::from_secs(86400))?,
            runtime_backup_keep: env_int("ARTIFACT_RUNTIME_BACKUP_KEEP", 3),
        };
        if !c.runtime_backup_interval.is_zero() && c.runtime_backup_interval < Duration::from_secs(60) {
            return Err("ARTIFACT_RUNTIME_BACKUP_INTERVAL 至少 1m".into());
        }
        if c.backup_keep < 1 || c.runtime_backup_keep < 1 {
            return Err("ARTIFACT_BACKUP_KEEP 和 ARTIFACT_RUNTIME_BACKUP_KEEP 至少为 1".into());
        }
        let mut c = c;
        let k = env("ARTIFACT_PANEL_SSO_KEY", "");
        if !k.is_empty() {
            let b = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(k.trim_end_matches('='));
            c.panel_sso_key = Some(
                b.ok().and_then(|b| b.try_into().ok()).ok_or("ARTIFACT_PANEL_SSO_KEY 应为 base64url 编码的 Ed25519 公钥")?,
            );
        }
        if !c.public_url.contains("://") {
            return Err(format!("ARTIFACT_PUBLIC_URL 无效：{}", c.public_url));
        }
        Ok(c)
    }

    /// PublicURL 的 scheme://host[:port] 部分。
    pub fn origin(&self) -> String {
        origin_of(&self.public_url)
    }

    /// artifact 内容使用的源；未单独配置时与 PublicURL 同源。
    pub fn content_base(&self) -> String {
        if self.content_origin.is_empty() { self.origin() } else { self.content_origin.clone() }
    }

    pub fn listen_addr(&self) -> String {
        if self.addr.starts_with(':') { format!("0.0.0.0{}", self.addr) } else { self.addr.clone() }
    }
}

pub fn origin_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}://{}", rest.split('/').next().unwrap_or("")),
        None => url.to_string(),
    }
}
