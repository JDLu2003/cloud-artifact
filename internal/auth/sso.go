package auth

import (
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"errors"
	"strings"
	"time"
)

// PanelTicket 是 VPS 管理器签发的登录凭据：JWT（JWS Compact），alg 为 EdDSA。
// 面板管理员经它进入后台，sub 固定为 PanelSubject。签发方在 vps-manager 仓库，格式由 sso_test.go 的测试向量约定。
type PanelTicket struct {
	Issuer   string `json:"iss"`
	Audience string `json:"aud"`
	Subject  string `json:"sub"`
	IssuedAt int64  `json:"iat"`
	Expires  int64  `json:"exp"`
	ID       string `json:"jti"`
}

const (
	PanelIssuer  = "vps-manager"
	PanelSubject = "admin"
	// 凭据最长有效期与允许的时钟偏差
	panelMaxTTL = 120
	panelSkew   = 30
)

var ErrBadTicket = errors.New("登录凭据无效或已过期")

// VerifyPanelTicket 校验签名、签发方、受众和有效期，返回凭据内容。
func VerifyPanelTicket(pub ed25519.PublicKey, tok, audience string, now time.Time) (*PanelTicket, error) {
	if len(pub) != ed25519.PublicKeySize || len(tok) > 2048 {
		return nil, ErrBadTicket
	}
	parts := strings.Split(tok, ".")
	if len(parts) != 3 {
		return nil, ErrBadTicket
	}
	var hdr struct {
		Alg string `json:"alg"`
		Typ string `json:"typ"`
	}
	if err := decodeSegment(parts[0], &hdr); err != nil || hdr.Alg != "EdDSA" {
		return nil, ErrBadTicket
	}
	sig, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil || !ed25519.Verify(pub, []byte(parts[0]+"."+parts[1]), sig) {
		return nil, ErrBadTicket
	}
	var t PanelTicket
	if err := decodeSegment(parts[1], &t); err != nil {
		return nil, ErrBadTicket
	}
	n := now.Unix()
	switch {
	case t.Issuer != PanelIssuer, t.Audience != audience, t.Subject != PanelSubject, t.ID == "", len(t.ID) > 64:
		return nil, ErrBadTicket
	case t.IssuedAt > n+panelSkew, t.Expires+panelSkew < n, t.Expires-t.IssuedAt > panelMaxTTL, t.Expires <= t.IssuedAt:
		return nil, ErrBadTicket
	}
	return &t, nil
}

func decodeSegment(seg string, v any) error {
	b, err := base64.RawURLEncoding.DecodeString(seg)
	if err != nil {
		return err
	}
	return json.Unmarshal(b, v)
}
