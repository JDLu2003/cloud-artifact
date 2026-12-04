package store

type AuditEntry struct {
	ID       int64  `json:"id"`
	TS       int64  `json:"ts"`
	UserID   *int64 `json:"user_id"`
	UserName string `json:"user_name"`
	KeyID    *int64 `json:"key_id"`
	IP       string `json:"ip"`
	Action   string `json:"action"`
	Target   string `json:"target"`
	Detail   string `json:"detail"`
}

type AuditQuery struct {
	UserID int64
	Action string
	Target string
	Limit  int
	Offset int
}

// AuditStore 记录和查询审计日志。
type AuditStore interface {
	// Audit 追加一条记录；失败不影响调用方。
	Audit(userID, keyID *int64, ip, action, target, detail string)
	ListAudit(q AuditQuery) ([]AuditEntry, int64, error)
	// TrimAudit 只保留最新 keep 条。
	TrimAudit(keep int64)
}
