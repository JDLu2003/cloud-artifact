// Package config 读取服务的启动参数。所有参数都来自环境变量，便于在 Docker 中配置。
package config

import (
	"crypto/ed25519"
	"encoding/base64"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

type Config struct {
	Addr          string // 监听地址，如 :8790
	PublicURL     string // 对外访问地址，不带结尾斜杠，如 http://64.83.26.230:8790
	ContentOrigin string // 可选：artifact 内容使用的独立源，如 http://64.83.26.230:8791
	DataDir       string
	AdminUser     string
	// PanelSSOKey 是 VPS 管理器签发登录凭据所用的 Ed25519 公钥；配置后面板管理员可直接进入后台（以 AdminUser 登录）。
	PanelSSOKey   ed25519.PublicKey
	SkillRepo     string // 技能所在的 GitHub 仓库（owner/name）
	SkillRef      string // 技能所在的分支
	AdminPassword string
	Secret        string // HMAC 密钥；为空时自动生成并保存在数据库里
	MinFreeDiskMB int64  // 磁盘剩余低于该值时拒绝写入
	TrustProxy    bool   // 是否信任 X-Forwarded-For / X-Forwarded-Proto
	MaxBodyMB     int64  // 单个请求体上限
	LintRulesDir  string // 部署方自己的检查规则目录，叠加在内置规则上（见 docs/lint-rules.md）

	// 对象存储（S3 兼容，如 Cloudflare R2）。S3Bucket 非空时文件内容存放到对象存储，否则存本地 DataDir/blobs。
	S3Endpoint  string
	S3Bucket    string
	S3AccessKey string
	S3SecretKey string
	S3Region    string
	S3Prefix    string

	// 备份到对象存储（配置了 S3 时）。控制元数据有写入后等 BackupDelay 再备份（另外每 6 小时兜底一次），保留 BackupKeep 份。
	// 运行数据每隔 RuntimeBackupInterval 检查一次，有新写入才备份，保留 RuntimeBackupKeep 份；间隔为 0 表示不备份。
	BackupDelay           time.Duration
	BackupKeep            int
	RuntimeBackupInterval time.Duration
	RuntimeBackupKeep     int
}

// S3Enabled 表示文件内容是否存放在对象存储。
func (c *Config) S3Enabled() bool { return c.S3Bucket != "" }

func env(key, def string) string {
	if v, ok := os.LookupEnv(key); ok && strings.TrimSpace(v) != "" {
		return strings.TrimSpace(v)
	}
	return def
}

func envInt(key string, def int64) int64 {
	v := env(key, "")
	if v == "" {
		return def
	}
	n, err := strconv.ParseInt(v, 10, 64)
	if err != nil {
		return def
	}
	return n
}

// envDuration 读取时长，如 30m、24h；off 或 0 为 0。
func envDuration(key string, def time.Duration) (time.Duration, error) {
	v := strings.ToLower(env(key, ""))
	switch v {
	case "":
		return def, nil
	case "off", "0", "false", "no":
		return 0, nil
	}
	d, err := time.ParseDuration(v)
	if err != nil || d < 0 {
		return 0, fmt.Errorf("%s 应当是时长（如 30m、24h）或 off，得到 %q", key, v)
	}
	return d, nil
}

func envBool(key string, def bool) bool {
	v := strings.ToLower(env(key, ""))
	switch v {
	case "1", "true", "yes", "on":
		return true
	case "0", "false", "no", "off":
		return false
	}
	return def
}

// Load 从环境变量构造配置并做基本校验。
func Load() (*Config, error) {
	port := env("ARTIFACT_PORT", "8790")
	c := &Config{
		Addr:              env("ARTIFACT_ADDR", ":"+port),
		PublicURL:         strings.TrimRight(env("ARTIFACT_PUBLIC_URL", "http://localhost:"+port), "/"),
		ContentOrigin:     strings.TrimRight(env("ARTIFACT_CONTENT_ORIGIN", ""), "/"),
		DataDir:           env("ARTIFACT_DATA_DIR", "./data"),
		AdminUser:         env("ARTIFACT_ADMIN_USER", "admin"),
		SkillRepo:         env("ARTIFACT_SKILL_REPO", "JDLu2003/cloud-artifact"),
		SkillRef:          env("ARTIFACT_SKILL_REF", "main"),
		AdminPassword:     env("ARTIFACT_ADMIN_PASSWORD", ""),
		Secret:            env("ARTIFACT_SECRET", ""),
		MinFreeDiskMB:     envInt("ARTIFACT_MIN_FREE_DISK_MB", 300),
		TrustProxy:        envBool("ARTIFACT_TRUST_PROXY", false),
		MaxBodyMB:         envInt("ARTIFACT_MAX_BODY_MB", 64),
		LintRulesDir:      env("ARTIFACT_LINT_RULES", ""),
		S3Endpoint:        strings.TrimRight(env("ARTIFACT_S3_ENDPOINT", ""), "/"),
		S3Bucket:          env("ARTIFACT_S3_BUCKET", ""),
		S3AccessKey:       env("ARTIFACT_S3_ACCESS_KEY", ""),
		S3SecretKey:       env("ARTIFACT_S3_SECRET_KEY", ""),
		S3Region:          env("ARTIFACT_S3_REGION", "auto"),
		S3Prefix:          env("ARTIFACT_S3_PREFIX", ""),
		BackupKeep:        int(envInt("ARTIFACT_BACKUP_KEEP", 48)),
		RuntimeBackupKeep: int(envInt("ARTIFACT_RUNTIME_BACKUP_KEEP", 3)),
	}
	var err error
	if c.BackupDelay, err = envDuration("ARTIFACT_BACKUP_DELAY", time.Minute); err != nil {
		return nil, err
	}
	if c.RuntimeBackupInterval, err = envDuration("ARTIFACT_RUNTIME_BACKUP_INTERVAL", 24*time.Hour); err != nil {
		return nil, err
	}
	if c.RuntimeBackupInterval > 0 && c.RuntimeBackupInterval < time.Minute {
		return nil, fmt.Errorf("ARTIFACT_RUNTIME_BACKUP_INTERVAL 至少 1m")
	}
	if c.BackupKeep < 1 || c.RuntimeBackupKeep < 1 {
		return nil, fmt.Errorf("ARTIFACT_BACKUP_KEEP 和 ARTIFACT_RUNTIME_BACKUP_KEEP 至少为 1")
	}
	if k := env("ARTIFACT_PANEL_SSO_KEY", ""); k != "" {
		b, err := base64.RawURLEncoding.DecodeString(strings.TrimRight(k, "="))
		if err != nil || len(b) != ed25519.PublicKeySize {
			return nil, fmt.Errorf("ARTIFACT_PANEL_SSO_KEY 应为 base64url 编码的 Ed25519 公钥")
		}
		c.PanelSSOKey = ed25519.PublicKey(b)
	}
	if _, err := url.ParseRequestURI(c.PublicURL); err != nil {
		return nil, fmt.Errorf("ARTIFACT_PUBLIC_URL 无效：%w", err)
	}
	if c.ContentOrigin != "" {
		if _, err := url.ParseRequestURI(c.ContentOrigin); err != nil {
			return nil, fmt.Errorf("ARTIFACT_CONTENT_ORIGIN 无效：%w", err)
		}
	}
	abs, err := filepath.Abs(c.DataDir)
	if err != nil {
		return nil, err
	}
	c.DataDir = abs
	return c, nil
}

// Origin 返回 PublicURL 的 scheme://host[:port] 部分。
func (c *Config) Origin() string {
	u, err := url.Parse(c.PublicURL)
	if err != nil {
		return c.PublicURL
	}
	return u.Scheme + "://" + u.Host
}

// ContentBase 返回 artifact 内容使用的源；未单独配置时与 PublicURL 同源。
func (c *Config) ContentBase() string {
	if c.ContentOrigin != "" {
		return c.ContentOrigin
	}
	return c.Origin()
}
