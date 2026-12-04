package store

type User struct {
	ID             int64  `json:"id"`
	Name           string `json:"name"`
	DisplayName    string `json:"display_name"`
	PasswordHash   string `json:"-"`
	Role           string `json:"role"`
	Disabled       bool   `json:"disabled"`
	QuotaStorageMB *int64 `json:"quota_storage_mb"`
	QuotaArtifacts *int64 `json:"quota_artifacts"`
	QuotaFileMB    *int64 `json:"quota_file_mb"`
	QuotaReqPerMin *int64 `json:"quota_req_per_min"`
	Note           string `json:"note"`
	CreatedAt      int64  `json:"created_at"`
	HasPassword    bool   `json:"has_password"`
}

func (u *User) IsAdmin() bool { return u != nil && u.Role == "admin" }

// Quota 是某个用户的实际限额（个人覆盖值优先，否则取全局默认值）。
type Quota struct {
	StorageBytes  int64 `json:"storage_bytes"`
	Artifacts     int64 `json:"artifacts"`
	FileBytes     int64 `json:"file_bytes"`
	VersionBytes  int64 `json:"version_bytes"`
	Files         int64 `json:"files"`
	ReqPerMin     int64 `json:"req_per_min"`
	PublishPerMin int64 `json:"publish_per_min"`
}

const mb = 1 << 20

func (u *User) Quota(st Settings) Quota {
	q := Quota{
		StorageBytes:  st.QuotaStorageMB * mb,
		Artifacts:     st.QuotaArtifacts,
		FileBytes:     st.QuotaFileMB * mb,
		VersionBytes:  st.QuotaVersionMB * mb,
		Files:         st.QuotaFiles,
		ReqPerMin:     st.QuotaReqPerMin,
		PublishPerMin: st.QuotaPublishPerMin,
	}
	if u.QuotaStorageMB != nil {
		q.StorageBytes = *u.QuotaStorageMB * mb
	}
	if u.QuotaArtifacts != nil {
		q.Artifacts = *u.QuotaArtifacts
	}
	if u.QuotaFileMB != nil {
		q.FileBytes = *u.QuotaFileMB * mb
		if q.FileBytes > q.VersionBytes {
			q.VersionBytes = q.FileBytes
		}
	}
	if u.QuotaReqPerMin != nil {
		q.ReqPerMin = *u.QuotaReqPerMin
	}
	return q
}

// UserRow 是用户列表中附带用量统计的一行。
type UserRow struct {
	User
	ArtifactCount int64 `json:"artifact_count"`
	StorageBytes  int64 `json:"storage_bytes"`
	KeyCount      int64 `json:"key_count"`
	LastActiveAt  int64 `json:"last_active_at"`
}

type NewUser struct {
	Name         string
	DisplayName  string
	PasswordHash string
	Role         string
	Note         string
}

// UserPatch 中为 nil 的字段不修改；Clear* 为 true 时把对应限额恢复为默认值。
type UserPatch struct {
	DisplayName    *string  `json:"display_name"`
	Role           *string  `json:"role"`
	Disabled       *bool    `json:"disabled"`
	Note           *string  `json:"note"`
	QuotaStorageMB *int64   `json:"quota_storage_mb"`
	QuotaArtifacts *int64   `json:"quota_artifacts"`
	QuotaFileMB    *int64   `json:"quota_file_mb"`
	QuotaReqPerMin *int64   `json:"quota_req_per_min"`
	ClearQuotas    []string `json:"clear_quotas"`
}

type APIKey struct {
	ID         int64  `json:"id"`
	UserID     int64  `json:"user_id"`
	UserName   string `json:"user_name,omitempty"`
	Name       string `json:"name"`
	Prefix     string `json:"prefix"`
	CreatedAt  int64  `json:"created_at"`
	LastUsedAt *int64 `json:"last_used_at"`
	LastIP     string `json:"last_ip"`
	ExpiresAt  *int64 `json:"expires_at"`
	RevokedAt  *int64 `json:"revoked_at"`
}

func (k *APIKey) Active(at int64) bool {
	if k.RevokedAt != nil {
		return false
	}
	if k.ExpiresAt != nil && *k.ExpiresAt <= at {
		return false
	}
	return true
}

type Session struct {
	UserID    int64
	ExpiresAt int64
}

// UserStore 管理账号。
type UserStore interface {
	UserByID(id int64) (*User, error)
	UserByName(name string) (*User, error)
	CountUsers() (int64, error)
	CountAdmins() (int64, error)
	ListUsers() ([]UserRow, error)
	// CreateUser 用户名已存在时返回错误“用户名已存在”。
	CreateUser(n NewUser) (*User, error)
	UpdateUser(id int64, p UserPatch) error
	// SetPassword 修改密码哈希，并让该用户的全部会话失效。
	SetPassword(id int64, hash string) error
	DeleteUser(id int64) error
}

// KeyStore 管理 API Key（只保存哈希）。
type KeyStore interface {
	CreateKey(userID int64, name, prefix, hash string, expiresAt *int64) (*APIKey, error)
	KeyByID(id int64) (*APIKey, error)
	KeyByHash(hash string) (*APIKey, error)
	ListKeys(userID int64) ([]APIKey, error)
	RevokeKey(id int64) error
	CountActiveKeys() int64
	// TouchKey 记录最近使用的时间和 IP，实现可以合并后延迟写入。
	TouchKey(id int64, ip string)
}

// SessionStore 管理后台登录会话（只保存哈希）。
type SessionStore interface {
	CreateSession(hash string, userID int64, expiresAt int64, ip, ua string) error
	SessionByHash(hash string) (*Session, error)
	DeleteSession(hash string) error
	// DeleteUserSessions 让用户的全部会话失效（停用账号时）。
	DeleteUserSessions(userID int64) error
	// UseNonce 记下一次性凭据的编号：第一次返回 true，之后返回 false。记录保留到 expiresAt，
	// 由 PurgeExpiredSessions 清理。
	UseNonce(id string, expiresAt int64) (bool, error)
	// PurgeExpiredSessions 清理过期的会话和凭据编号。
	PurgeExpiredSessions()
}
