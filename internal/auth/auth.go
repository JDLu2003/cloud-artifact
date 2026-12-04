// Package auth 负责密钥、密码、会话令牌、签名链接和限流。
package auth

import (
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"math/big"
	"strconv"
	"strings"
	"sync"
	"time"

	"golang.org/x/crypto/bcrypt"
)

const KeyPrefix = "art_"

const base62 = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"

// RandomString 生成指定长度的 base62 随机串。
func RandomString(n int) string {
	b := make([]byte, n)
	max := big.NewInt(int64(len(base62)))
	for i := range b {
		v, err := rand.Int(rand.Reader, max)
		if err != nil {
			panic(err)
		}
		b[i] = base62[v.Int64()]
	}
	return string(b)
}

// NewAPIKey 返回明文密钥、展示用前缀和存储用哈希。
func NewAPIKey() (plain, prefix, hash string) {
	plain = KeyPrefix + RandomString(36)
	prefix = plain[:len(KeyPrefix)+6]
	return plain, prefix, HashToken(plain)
}

func LooksLikeKey(s string) bool {
	return strings.HasPrefix(s, KeyPrefix) && len(s) >= len(KeyPrefix)+20 && len(s) <= 100
}

// HashToken 对高熵令牌做 sha256，无需加盐。
func HashToken(t string) string {
	h := sha256.Sum256([]byte(t))
	return hex.EncodeToString(h[:])
}

func NewSessionToken() string {
	b := make([]byte, 32)
	if _, err := rand.Read(b); err != nil {
		panic(err)
	}
	return base64.RawURLEncoding.EncodeToString(b)
}

func HashPassword(pw string) (string, error) {
	if err := ValidatePassword(pw); err != nil {
		return "", err
	}
	h, err := bcrypt.GenerateFromPassword([]byte(pw), 11)
	return string(h), err
}

func ValidatePassword(pw string) error {
	if len(pw) < 8 {
		return errors.New("密码至少 8 位")
	}
	if len(pw) > 72 {
		return errors.New("密码不能超过 72 字节")
	}
	return nil
}

var (
	dummyOnce sync.Once
	dummy     []byte
)

func dummyHash() []byte {
	dummyOnce.Do(func() { dummy, _ = bcrypt.GenerateFromPassword([]byte("not-a-real-password"), 11) })
	return dummy
}

func CheckPassword(hash, pw string) bool {
	if hash == "" {
		// 仍然做一次比较，避免通过耗时判断用户是否存在
		bcrypt.CompareHashAndPassword(dummyHash(), []byte(pw))
		return false
	}
	return bcrypt.CompareHashAndPassword([]byte(hash), []byte(pw)) == nil
}

// Signer 生成和校验内容访问令牌，令牌放在 URL 路径里，相对路径资源会自动带上。
type Signer struct {
	key []byte
	// contentKey 由主密钥派生，只用于内容令牌。它交给 Cloudflare Worker 校验令牌，
	// 即使泄露也不能伪造会话或 CSRF 令牌。
	contentKey []byte
}

func NewSigner(secret string) *Signer {
	m := hmac.New(sha256.New, []byte(secret))
	m.Write([]byte("content-token-key"))
	return &Signer{key: []byte(secret), contentKey: m.Sum(nil)}
}

// ContentKey 返回内容令牌的签名密钥（base64url），用于配置 Worker。
func (s *Signer) ContentKey() string { return base64.RawURLEncoding.EncodeToString(s.contentKey) }

func macWith(key []byte, parts ...string) string {
	m := hmac.New(sha256.New, key)
	m.Write([]byte(strings.Join(parts, "|")))
	return base64.RawURLEncoding.EncodeToString(m.Sum(nil)[:15])
}

func (s *Signer) mac(parts ...string) string { return macWith(s.key, parts...) }

// ContentToken 生成访问 artifact 某个版本的令牌，形如 <过期时间>.<签名>。
func (s *Signer) ContentToken(id string, version int, ttl time.Duration) string {
	exp := strconv.FormatInt(time.Now().Add(ttl).Unix(), 36)
	return exp + "." + macWith(s.contentKey, "c", id, strconv.Itoa(version), exp)
}

func (s *Signer) VerifyContentToken(tok, id string, version int) bool {
	exp, sig, ok := strings.Cut(tok, ".")
	if !ok {
		return false
	}
	t, err := strconv.ParseInt(exp, 36, 64)
	if err != nil || time.Now().Unix() > t {
		return false
	}
	want := macWith(s.contentKey, "c", id, strconv.Itoa(version), exp)
	return subtle.ConstantTimeCompare([]byte(sig), []byte(want)) == 1
}

// CSRFToken 由会话令牌派生，供后台写操作校验。
func (s *Signer) CSRFToken(sessionToken string) string {
	return s.mac("csrf", sessionToken)
}

func (s *Signer) VerifyCSRF(sessionToken, tok string) bool {
	return subtle.ConstantTimeCompare([]byte(tok), []byte(s.CSRFToken(sessionToken))) == 1
}

// InviteToken 生成访客邀请链接里的令牌，形如 <邀请 ID>.<签名>。由密钥派生，不需要保存。
func (s *Signer) InviteToken(artifactID, inviteID string) string {
	return inviteID + "." + s.mac("invite", artifactID, inviteID)
}

// VerifyInvite 校验邀请令牌，返回邀请 ID。
func (s *Signer) VerifyInvite(artifactID, tok string) (string, bool) {
	id, _, ok := strings.Cut(tok, ".")
	if !ok || id == "" {
		return "", false
	}
	return id, subtle.ConstantTimeCompare([]byte(tok), []byte(s.InviteToken(artifactID, id))) == 1
}

func FormatBytes(n int64) string {
	switch {
	case n >= 1<<30:
		return fmt.Sprintf("%.1f GB", float64(n)/(1<<30))
	case n >= 1<<20:
		return fmt.Sprintf("%.1f MB", float64(n)/(1<<20))
	case n >= 1<<10:
		return fmt.Sprintf("%.1f KB", float64(n)/(1<<10))
	}
	return fmt.Sprintf("%d B", n)
}
