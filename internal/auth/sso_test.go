package auth

import (
	"crypto/ed25519"
	"encoding/base64"
	"testing"
	"time"
)

// 这组数据同时写在 vps-manager 的 internal/web/artifactsso_test.go 里：面板签发的凭据必须能在这里通过校验。
const (
	ssoVectorPub    = "5TRXuD2uce70rZ2M_7iLAzarZXFVrBzSywTSe_xtzFU"
	ssoVectorAud    = "https://art.example.com"
	ssoVectorIat    = 1700000000
	ssoVectorTicket = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJ2cHMtbWFuYWdlciIsImF1ZCI6Imh0dHBzOi8vYXJ0LmV4YW1wbGUuY29tIiwic3ViIjoiYWRtaW4iLCJpYXQiOjE3MDAwMDAwMDAsImV4cCI6MTcwMDAwMDA2MCwianRpIjoidmVjdG9yLWp0aSJ9.U4ICAG0b-ZIVTFpogVRI4P52_LukOu-cOIkoFFAUWOaHe8dltWP9cugCt7tpBEMVfL-a5wd3WUMHwlsZbcq5Ag"
)

func TestPanelTicketVector(t *testing.T) {
	b, _ := base64.RawURLEncoding.DecodeString(ssoVectorPub)
	pub := ed25519.PublicKey(b)
	at := time.Unix(ssoVectorIat+10, 0)
	tk, err := VerifyPanelTicket(pub, ssoVectorTicket, ssoVectorAud, at)
	if err != nil || tk.ID != "vector-jti" || tk.Expires != ssoVectorIat+60 {
		t.Fatalf("向量校验失败：%+v %v", tk, err)
	}
	bad := []struct {
		name, tok, aud string
		at             time.Time
	}{
		{"受众不符", ssoVectorTicket, "https://other.example.com", at},
		{"已过期", ssoVectorTicket, ssoVectorAud, time.Unix(ssoVectorIat+60+31, 0)},
		{"签发时间在未来", ssoVectorTicket, ssoVectorAud, time.Unix(ssoVectorIat-31, 0)},
		{"签名被改", ssoVectorTicket[:len(ssoVectorTicket)-2] + "AA", ssoVectorAud, at},
		{"段数不对", "a.b", ssoVectorAud, at},
	}
	for _, c := range bad {
		if _, err := VerifyPanelTicket(pub, c.tok, c.aud, c.at); err == nil {
			t.Errorf("%s 应被拒绝", c.name)
		}
	}
	other, _, _ := ed25519.GenerateKey(nil)
	if _, err := VerifyPanelTicket(other, ssoVectorTicket, ssoVectorAud, at); err == nil {
		t.Error("用其他公钥校验应失败")
	}
}
