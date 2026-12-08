//! 领域类型。字段名和 JSON 形状与 Go 版的对外接口一致。

use crate::row_struct;
use serde::{Deserialize, Serialize};

const MB: i64 = 1 << 20;

#[derive(Serialize, Default, Clone, Debug)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub display_name: String,
    #[serde(skip)]
    pub password_hash: String,
    pub role: String,
    pub disabled: bool,
    pub quota_storage_mb: Option<i64>,
    pub quota_artifacts: Option<i64>,
    pub quota_file_mb: Option<i64>,
    pub quota_req_per_min: Option<i64>,
    pub note: String,
    pub created_at: i64,
    pub has_password: bool,
}
row_struct!(User { id, name, display_name, password_hash, role, disabled, quota_storage_mb, quota_artifacts, quota_file_mb, quota_req_per_min, note, created_at });
pub const USER_COLS: &str = "id,name,display_name,password_hash,role,disabled,quota_storage_mb,quota_artifacts,quota_file_mb,quota_req_per_min,note,created_at";

impl User {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    /// 实际限额：个人覆盖值优先，否则取全局设置。
    pub fn quota(&self, st: &Settings) -> Quota {
        let mut q = Quota {
            storage_bytes: st.quota_storage_mb * MB,
            artifacts: st.quota_artifacts,
            file_bytes: st.quota_file_mb * MB,
            version_bytes: st.quota_version_mb * MB,
            files: st.quota_files,
            req_per_min: st.quota_req_per_min,
            publish_per_min: st.quota_publish_per_min,
        };
        if let Some(v) = self.quota_storage_mb {
            q.storage_bytes = v * MB;
        }
        if let Some(v) = self.quota_artifacts {
            q.artifacts = v;
        }
        if let Some(v) = self.quota_file_mb {
            q.file_bytes = v * MB;
            q.version_bytes = q.version_bytes.max(q.file_bytes);
        }
        if let Some(v) = self.quota_req_per_min {
            q.req_per_min = v;
        }
        q
    }

    pub fn public(&self) -> serde_json::Value {
        serde_json::json!({"id": self.id, "name": self.name, "display_name": self.display_name, "role": self.role})
    }
}

#[derive(Serialize, Default, Clone, Debug)]
pub struct Quota {
    pub storage_bytes: i64,
    pub artifacts: i64,
    pub file_bytes: i64,
    pub version_bytes: i64,
    pub files: i64,
    pub req_per_min: i64,
    pub publish_per_min: i64,
}

#[derive(Serialize, Default, Clone, Debug)]
pub struct Key {
    pub id: i64,
    pub user_id: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user_name: String,
    pub name: String,
    pub prefix: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub last_ip: String,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
}
row_struct!(Key { id, user_id, user_name, name, prefix, created_at, last_used_at, last_ip, expires_at, revoked_at });
pub const KEY_SELECT: &str = "SELECT k.id,k.user_id,u.name,k.name,k.prefix,k.created_at,k.last_used_at,k.last_ip,k.expires_at,k.revoked_at FROM api_keys k JOIN users u ON u.id=k.user_id";

impl Key {
    pub fn active(&self, at: i64) -> bool {
        self.revoked_at.is_none() && self.expires_at.is_none_or(|e| e > at)
    }
}

#[derive(Serialize, Default, Clone, Debug)]
pub struct Artifact {
    pub id: String,
    pub owner_id: i64,
    pub owner_name: String,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub entry: String,
    pub visibility: String,
    pub current_version: i64,
    pub views: i64,
    pub size_bytes: i64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<i64>,
}
row_struct!(Artifact { id, owner_id, owner_name, title, description, kind, entry, visibility, current_version, views, size_bytes, created_at, updated_at, deleted_at });
pub const ART_SELECT: &str = "SELECT a.id,a.owner_id,u.name,a.title,a.description,a.kind,a.entry,a.visibility,a.current_version,a.views,a.size_bytes,a.created_at,a.updated_at,a.deleted_at FROM artifacts a JOIN users u ON u.id=a.owner_id";

impl Artifact {
    pub fn trashed(&self) -> bool {
        self.deleted_at.is_some()
    }
}

#[derive(Serialize, Default, Clone, Debug)]
pub struct Version {
    pub number: i64,
    pub message: String,
    pub source: String,
    pub entry: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_user_id: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_key_id: Option<i64>,
    pub total_size: i64,
    pub file_count: i64,
    pub warnings: i64,
    pub created_at: i64,
}
row_struct!(Version { number, message, source, entry, author_user_id, author_name, author_key_id, total_size, file_count, warnings, created_at });
pub const VERSION_SELECT: &str = "SELECT v.number,v.message,v.source,v.entry,v.author_user_id,COALESCE(u.name,''),v.author_key_id,v.total_size,v.file_count,v.warnings,v.created_at FROM versions v LEFT JOIN users u ON u.id=v.author_user_id";

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct VersionFile {
    pub path: String,
    pub sha256: String,
    pub size: i64,
    pub mime: String,
}
row_struct!(VersionFile { path, sha256, size, mime });

#[derive(Serialize, Default, Clone, Debug)]
pub struct Participant {
    #[serde(rename = "id")]
    pub pid: String,
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub invite: String,
    pub created_at: i64,
}
row_struct!(Participant { pid, role, name, invite, created_at });

#[derive(Serialize, Default, Clone, Debug)]
pub struct Invite {
    pub id: String,
    pub role: String,
    pub name: String,
    pub uses: i64,
    pub created_at: i64,
}
row_struct!(Invite { id, role, name, uses, created_at });

#[derive(Serialize, Default, Clone, Debug)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: i64,
    pub user_id: Option<i64>,
    pub user_name: String,
    pub key_id: Option<i64>,
    pub ip: String,
    pub action: String,
    pub target: String,
    pub detail: String,
}
row_struct!(AuditEntry { id, ts, user_id, user_name, key_id, ip, action, target, detail });

/// 全局设置：运营方的全部策略。代码只执行限制，数值都在这里，后台可改，缺省取默认值。
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub default_visibility: String,
    pub quota_storage_mb: i64,
    pub quota_artifacts: i64,
    pub quota_file_mb: i64,
    pub quota_version_mb: i64,
    pub quota_files: i64,
    pub quota_req_per_min: i64,
    pub quota_publish_per_min: i64,
    pub max_versions: i64,
    pub trash_days: i64,
    pub cdn_allowlist: Vec<String>,
    pub allow_self_keys: bool,
    // 以下原先写死在 Go 代码里
    pub login_per_min: i64,
    pub bad_key_per_min: i64,
    pub join_per_min: i64,
    pub runtime_req_per_min: i64,
    pub session_days: i64,
    pub guest_days: i64,
    pub content_token_hours: i64,
    pub runtime_quota_mb: i64,
    pub runtime_record_kb: i64,
    pub runtime_events_keep: i64,
    pub connection_limit: i64,
    pub connection_limit_max: i64,
    pub audit_keep: i64,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            default_visibility: "unlisted".into(),
            quota_storage_mb: 200,
            quota_artifacts: 300,
            quota_file_mb: 10,
            quota_version_mb: 30,
            quota_files: 300,
            quota_req_per_min: 180,
            quota_publish_per_min: 20,
            max_versions: 0,
            trash_days: 30,
            cdn_allowlist: ["https://cdnjs.cloudflare.com", "https://cdn.jsdelivr.net", "https://unpkg.com", "https://fonts.googleapis.com", "https://fonts.gstatic.com"]
                .map(String::from)
                .to_vec(),
            allow_self_keys: true,
            login_per_min: 10,
            bad_key_per_min: 30,
            join_per_min: 30,
            runtime_req_per_min: 240,
            session_days: 14,
            guest_days: 180,
            content_token_hours: 12,
            runtime_quota_mb: 8,
            runtime_record_kb: 16,
            runtime_events_keep: 5000,
            connection_limit: 1000,
            connection_limit_max: 5000,
            audit_keep: 50_000,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if !["private", "unlisted", "public"].contains(&self.default_visibility.as_str()) {
            return Err("默认可见性必须是 private、unlisted 或 public".into());
        }
        let positive = [
            self.quota_storage_mb, self.quota_artifacts, self.quota_file_mb, self.quota_version_mb, self.quota_files,
            self.quota_req_per_min, self.quota_publish_per_min, self.login_per_min, self.bad_key_per_min, self.join_per_min,
            self.runtime_req_per_min, self.session_days, self.guest_days, self.content_token_hours, self.runtime_quota_mb,
            self.runtime_record_kb, self.runtime_events_keep, self.connection_limit, self.connection_limit_max, self.audit_keep,
        ];
        if positive.iter().any(|v| *v <= 0) {
            return Err("各项限额必须大于 0".into());
        }
        if self.max_versions < 0 || self.trash_days < 0 {
            return Err("版本保留数和回收站天数不能为负数".into());
        }
        if self.connection_limit > self.connection_limit_max {
            return Err("连接的默认记录数上限不能超过声明里允许的最大值".into());
        }
        Ok(())
    }
}
