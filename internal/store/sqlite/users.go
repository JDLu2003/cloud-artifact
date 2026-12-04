package sqlite

import (
	"database/sql"
	"errors"
	"strings"
	"vps-artifact/internal/store"
)

const userCols = `id,name,display_name,password_hash,role,disabled,quota_storage_mb,quota_artifacts,quota_file_mb,quota_req_per_min,note,created_at`

type scanner interface{ Scan(...any) error }

func scanUser(r scanner) (*store.User, error) {
	u := &store.User{}
	var qs, qa, qf, qr sql.NullInt64
	var disabled int
	if err := r.Scan(&u.ID, &u.Name, &u.DisplayName, &u.PasswordHash, &u.Role, &disabled, &qs, &qa, &qf, &qr, &u.Note, &u.CreatedAt); err != nil {
		return nil, err
	}
	u.Disabled = disabled != 0
	u.HasPassword = u.PasswordHash != ""
	if qs.Valid {
		u.QuotaStorageMB = &qs.Int64
	}
	if qa.Valid {
		u.QuotaArtifacts = &qa.Int64
	}
	if qf.Valid {
		u.QuotaFileMB = &qf.Int64
	}
	if qr.Valid {
		u.QuotaReqPerMin = &qr.Int64
	}
	return u, nil
}

func (s *Store) UserByID(id int64) (*store.User, error) {
	u, err := scanUser(s.DB.QueryRow(`SELECT `+userCols+` FROM users WHERE id=?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, store.ErrNotFound
	}
	return u, err
}

func (s *Store) UserByName(name string) (*store.User, error) {
	u, err := scanUser(s.DB.QueryRow(`SELECT `+userCols+` FROM users WHERE name=?`, strings.TrimSpace(name)))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, store.ErrNotFound
	}
	return u, err
}

func (s *Store) CountUsers() (int64, error) {
	var n int64
	err := s.DB.QueryRow(`SELECT COUNT(*) FROM users`).Scan(&n)
	return n, err
}

func (s *Store) ListUsers() ([]store.UserRow, error) {
	rows, err := s.DB.Query(`SELECT ` + userCols + ` FROM users ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []store.UserRow
	for rows.Next() {
		u, err := scanUser(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, store.UserRow{User: *u})
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	for i := range out {
		id := out[i].ID
		s.DB.QueryRow(`SELECT COUNT(*) FROM artifacts WHERE owner_id=? AND deleted_at IS NULL`, id).Scan(&out[i].ArtifactCount)
		out[i].StorageBytes, _ = s.UserStorage(id)
		s.DB.QueryRow(`SELECT COUNT(*), COALESCE(MAX(last_used_at),0) FROM api_keys WHERE user_id=? AND revoked_at IS NULL`, id).Scan(&out[i].KeyCount, &out[i].LastActiveAt)
	}
	return out, nil
}

func (s *Store) CreateUser(n store.NewUser) (*store.User, error) {
	if n.Role == "" {
		n.Role = "user"
	}
	res, err := s.Exec(`INSERT INTO users(name,display_name,password_hash,role,note,created_at) VALUES(?,?,?,?,?,?)`,
		strings.TrimSpace(n.Name), n.DisplayName, n.PasswordHash, n.Role, n.Note, now())
	if err != nil {
		if strings.Contains(err.Error(), "UNIQUE") {
			return nil, errors.New("用户名已存在")
		}
		return nil, err
	}
	id, _ := res.LastInsertId()
	return s.UserByID(id)
}

func (s *Store) UpdateUser(id int64, p store.UserPatch) error {
	sets := []string{}
	args := []any{}
	add := func(col string, v any) {
		sets = append(sets, col+"=?")
		args = append(args, v)
	}
	if p.DisplayName != nil {
		add("display_name", *p.DisplayName)
	}
	if p.Role != nil {
		if *p.Role != "admin" && *p.Role != "user" {
			return errors.New("角色必须是 admin 或 user")
		}
		add("role", *p.Role)
	}
	if p.Disabled != nil {
		add("disabled", boolInt(*p.Disabled))
	}
	if p.Note != nil {
		add("note", *p.Note)
	}
	for col, v := range map[string]*int64{"quota_storage_mb": p.QuotaStorageMB, "quota_artifacts": p.QuotaArtifacts, "quota_file_mb": p.QuotaFileMB, "quota_req_per_min": p.QuotaReqPerMin} {
		if v != nil {
			if *v <= 0 {
				return errors.New("限额必须大于 0")
			}
			add(col, *v)
		}
	}
	for _, c := range p.ClearQuotas {
		switch c {
		case "quota_storage_mb", "quota_artifacts", "quota_file_mb", "quota_req_per_min":
			sets = append(sets, c+"=NULL")
		}
	}
	if len(sets) == 0 {
		return nil
	}
	args = append(args, id)
	_, err := s.Exec(`UPDATE users SET `+strings.Join(sets, ",")+` WHERE id=?`, args...)
	return err
}

func (s *Store) SetPassword(id int64, hash string) error {
	_, err := s.Exec(`UPDATE users SET password_hash=? WHERE id=?`, hash, id)
	if err == nil {
		// 改密码后让所有旧会话失效
		_, err = s.Exec(`DELETE FROM sessions WHERE user_id=?`, id)
	}
	return err
}

func (s *Store) CountAdmins() (int64, error) {
	var n int64
	err := s.DB.QueryRow(`SELECT COUNT(*) FROM users WHERE role='admin' AND disabled=0`).Scan(&n)
	return n, err
}

// DeleteUser 删除用户及其密钥、会话。调用方需先清理该用户的 artifact。
func (s *Store) DeleteUser(id int64) error {
	_, err := s.Exec(`DELETE FROM users WHERE id=?`, id)
	return err
}

func boolInt(b bool) int {
	if b {
		return 1
	}
	return 0
}

// UserStorage 计算用户占用的存储（同一用户内按内容去重）。
func (s *Store) UserStorage(userID int64) (int64, error) {
	var n int64
	err := s.DB.QueryRow(`SELECT COALESCE(SUM(size),0) FROM (
		SELECT DISTINCT vf.sha256, vf.size FROM version_files vf
		JOIN artifacts a ON a.id = vf.artifact_id WHERE a.owner_id=?)`, userID).Scan(&n)
	return n, err
}

// UserHasBlob 判断用户是否已经引用过某个 blob（用于计算新增占用）。
func (s *Store) UserBlobSet(userID int64) (map[string]bool, error) {
	rows, err := s.DB.Query(`SELECT DISTINCT vf.sha256 FROM version_files vf JOIN artifacts a ON a.id=vf.artifact_id WHERE a.owner_id=?`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	m := map[string]bool{}
	for rows.Next() {
		var sha string
		if err := rows.Scan(&sha); err != nil {
			return nil, err
		}
		m[sha] = true
	}
	return m, rows.Err()
}
