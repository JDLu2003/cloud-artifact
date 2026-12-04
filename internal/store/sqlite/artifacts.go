package sqlite

import (
	"context"
	"database/sql"
	"errors"
	"strings"
	"unicode/utf8"
	"vps-artifact/internal/blob"
	"vps-artifact/internal/store"
)

const artCols = `a.id,a.owner_id,u.name,a.title,a.description,a.kind,a.entry,a.visibility,a.current_version,a.views,a.size_bytes,a.created_at,a.updated_at,a.deleted_at`

func scanArtifact(r scanner) (*store.Artifact, error) {
	a := &store.Artifact{}
	var del sql.NullInt64
	if err := r.Scan(&a.ID, &a.OwnerID, &a.OwnerName, &a.Title, &a.Description, &a.Kind, &a.Entry, &a.Visibility, &a.CurrentVersion, &a.Views, &a.SizeBytes, &a.CreatedAt, &a.UpdatedAt, &del); err != nil {
		return nil, err
	}
	if del.Valid {
		a.DeletedAt = &del.Int64
	}
	return a, nil
}

func (s *Store) ArtifactByID(id string) (*store.Artifact, error) {
	a, err := scanArtifact(s.DB.QueryRow(`SELECT `+artCols+` FROM artifacts a JOIN users u ON u.id=a.owner_id WHERE a.id=?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, store.ErrNotFound
	}
	return a, err
}

func (s *Store) ArtifactExists(id string) bool {
	var n int
	s.DB.QueryRow(`SELECT COUNT(*) FROM artifacts WHERE id=?`, id).Scan(&n)
	return n > 0
}

func (s *Store) CountArtifacts(ownerID int64) int64 {
	var n int64
	s.DB.QueryRow(`SELECT COUNT(*) FROM artifacts WHERE owner_id=? AND deleted_at IS NULL`, ownerID).Scan(&n)
	return n
}

func (s *Store) ListArtifacts(q store.ListQuery) (*store.ListResult, error) {
	where := []string{}
	args := []any{}
	if q.Deleted {
		where = append(where, "a.deleted_at IS NOT NULL")
	} else {
		where = append(where, "a.deleted_at IS NULL")
	}
	if q.OwnerID > 0 {
		where = append(where, "a.owner_id=?")
		args = append(args, q.OwnerID)
	}
	if q.Visibility != "" {
		where = append(where, "a.visibility=?")
		args = append(args, q.Visibility)
	}
	if q.Kind != "" {
		where = append(where, "a.kind=?")
		args = append(args, q.Kind)
	}
	if t := strings.TrimSpace(q.Query); t != "" {
		if utf8.RuneCountInString(t) >= 3 {
			where = append(where, "a.id IN (SELECT id FROM artifacts_fts WHERE artifacts_fts MATCH ?)")
			args = append(args, ftsQuote(t))
		} else {
			// trigram 至少需要 3 个字符，短词退回 LIKE
			like := "%" + escapeLike(t) + "%"
			where = append(where, `(a.title LIKE ? ESCAPE '\' OR a.description LIKE ? ESCAPE '\' OR a.id = ? OR a.id IN (SELECT id FROM artifacts_fts WHERE body LIKE ? ESCAPE '\'))`)
			args = append(args, like, like, t, like)
		}
	}
	w := " WHERE " + strings.Join(where, " AND ")
	order := " ORDER BY a.updated_at DESC"
	switch q.Sort {
	case "created":
		order = " ORDER BY a.created_at DESC"
	case "views":
		order = " ORDER BY a.views DESC"
	case "size":
		order = " ORDER BY a.size_bytes DESC"
	case "title":
		order = " ORDER BY a.title COLLATE NOCASE"
	}
	if q.Limit <= 0 || q.Limit > 200 {
		q.Limit = 50
	}
	res := &store.ListResult{Items: []store.Artifact{}}
	if err := s.DB.QueryRow(`SELECT COUNT(*) FROM artifacts a`+w, args...).Scan(&res.Total); err != nil {
		return nil, err
	}
	rows, err := s.DB.Query(`SELECT `+artCols+` FROM artifacts a JOIN users u ON u.id=a.owner_id`+w+order+` LIMIT ? OFFSET ?`, append(args, q.Limit, q.Offset)...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		a, err := scanArtifact(rows)
		if err != nil {
			return nil, err
		}
		res.Items = append(res.Items, *a)
	}
	return res, rows.Err()
}

func ftsQuote(s string) string {
	// 作为短语整体匹配，避免用户输入被解释成 FTS 语法
	return `"` + strings.ReplaceAll(s, `"`, `""`) + `"`
}

func escapeLike(s string) string {
	r := strings.NewReplacer(`\`, `\\`, `%`, `\%`, `_`, `\_`)
	return r.Replace(s)
}

// ---- 写入 ----

// CommitVersion 在一个复制批次里提交发布。
func (s *Store) CommitVersion(ctx context.Context, c store.NewVersion) error {
	a := c.Artifact
	err := s.Tx(ctx, func(tx *Tx) error {
		if c.Create {
			if _, err := tx.Exec(`INSERT INTO artifacts(id,owner_id,title,description,kind,entry,visibility,current_version,size_bytes,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)`,
				a.ID, a.OwnerID, a.Title, a.Description, a.Kind, a.Entry, a.Visibility, c.Prev, 0, a.CreatedAt, a.UpdatedAt); err != nil {
				return err
			}
		}
		if err := insertVersion(tx, &c.Version, c.Files); err != nil {
			if strings.Contains(err.Error(), "UNIQUE") || strings.Contains(err.Error(), "PRIMARY") {
				return store.ErrConflict
			}
			return err
		}
		r, err := tx.Exec(`UPDATE artifacts SET title=?,description=?,kind=?,entry=?,visibility=?,current_version=?,size_bytes=?,updated_at=? WHERE id=? AND current_version=?`,
			a.Title, a.Description, a.Kind, a.Entry, a.Visibility, c.Version.Number, a.SizeBytes, a.UpdatedAt, a.ID, c.Prev)
		if err != nil {
			return err
		}
		if n, _ := r.RowsAffected(); n != 1 {
			return store.ErrConflict
		}
		if _, err := tx.Exec(`DELETE FROM artifacts_fts WHERE id=?`, a.ID); err != nil {
			return err
		}
		if _, err := tx.Exec(`INSERT INTO artifacts_fts(id,title,description,body) VALUES(?,?,?,?)`, a.ID, a.Title, a.Description, c.SearchText); err != nil {
			return err
		}
		if c.KeepVersions > 0 {
			if _, err := tx.Exec(`DELETE FROM versions WHERE artifact_id=? AND number NOT IN (SELECT number FROM versions WHERE artifact_id=? ORDER BY number DESC LIMIT ?)`, a.ID, a.ID, c.KeepVersions); err != nil {
				return err
			}
		}
		return nil
	})
	return err
}

func insertVersion(tx *Tx, v *store.Version, files []store.VersionFile) error {
	if _, err := tx.Exec(`INSERT INTO versions(artifact_id,number,message,source,entry,author_user_id,author_key_id,total_size,file_count,warnings,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)`,
		v.ArtifactID, v.Number, v.Message, v.Source, v.Entry, v.AuthorUserID, v.AuthorKeyID, v.TotalSize, v.FileCount, v.Warnings, v.CreatedAt); err != nil {
		return err
	}
	for _, f := range files {
		if _, err := tx.Exec(`INSERT INTO version_files(artifact_id,version,path,sha256,size,mime) VALUES(?,?,?,?,?,?)`, v.ArtifactID, v.Number, f.Path, f.SHA256, f.Size, f.Mime); err != nil {
			return err
		}
		if _, err := tx.Exec(`INSERT OR IGNORE INTO blobs(sha256,size,created_at) VALUES(?,?,?)`, f.SHA256, f.Size, now()); err != nil {
			return err
		}
	}
	return nil
}

func (s *Store) UpdateMeta(id string, title, desc, visibility *string, ownerID *int64) error {
	sets := []string{}
	args := []any{}
	if title != nil {
		sets = append(sets, "title=?")
		args = append(args, *title)
	}
	if desc != nil {
		sets = append(sets, "description=?")
		args = append(args, *desc)
	}
	if visibility != nil {
		sets = append(sets, "visibility=?")
		args = append(args, *visibility)
	}
	if ownerID != nil {
		sets = append(sets, "owner_id=?")
		args = append(args, *ownerID)
	}
	if len(sets) == 0 {
		return nil
	}
	sets = append(sets, "updated_at=?")
	args = append(args, now(), id)
	if _, err := s.Exec(`UPDATE artifacts SET `+strings.Join(sets, ",")+` WHERE id=?`, args...); err != nil {
		return err
	}
	if title != nil || desc != nil {
		s.Exec(`UPDATE artifacts_fts SET title=(SELECT title FROM artifacts WHERE id=?), description=(SELECT description FROM artifacts WHERE id=?) WHERE id=?`, id, id, id)
	}
	return nil
}

func (s *Store) SoftDelete(id string) error {
	_, err := s.Exec(`UPDATE artifacts SET deleted_at=? WHERE id=? AND deleted_at IS NULL`, now(), id)
	return err
}

func (s *Store) Undelete(id string) error {
	_, err := s.Exec(`UPDATE artifacts SET deleted_at=NULL, updated_at=? WHERE id=?`, now(), id)
	return err
}

// Purge 彻底删除 artifact、版本记录、参与者和邀请（blob 文件留给 GC，运行数据由 Data 清理）。
func (s *Store) Purge(id string) error {
	return s.Tx(nil, func(tx *Tx) error {
		if _, err := tx.Exec(`DELETE FROM artifacts_fts WHERE id=?`, id); err != nil {
			return err
		}
		if _, err := tx.Exec(`DELETE FROM version_files WHERE artifact_id=?`, id); err != nil {
			return err
		}
		if _, err := tx.Exec(`DELETE FROM versions WHERE artifact_id=?`, id); err != nil {
			return err
		}
		for _, t := range []string{"rt_participants", "rt_invites"} {
			if _, err := tx.Exec(`DELETE FROM `+t+` WHERE artifact_id=?`, id); err != nil {
				return err
			}
		}
		_, err := tx.Exec(`DELETE FROM artifacts WHERE id=?`, id)
		return err
	})
}

func (s *Store) ExpiredTrash(days int64) []string {
	if days <= 0 {
		return nil
	}
	rows, err := s.DB.Query(`SELECT id FROM artifacts WHERE deleted_at IS NOT NULL AND deleted_at < ?`, now()-days*86400)
	if err != nil {
		return nil
	}
	defer rows.Close()
	var ids []string
	for rows.Next() {
		var id string
		rows.Scan(&id)
		ids = append(ids, id)
	}
	return ids
}

func (s *Store) ArtifactIDsByOwner(ownerID int64) []string {
	rows, err := s.DB.Query(`SELECT id FROM artifacts WHERE owner_id=?`, ownerID)
	if err != nil {
		return nil
	}
	defer rows.Close()
	var ids []string
	for rows.Next() {
		var id string
		rows.Scan(&id)
		ids = append(ids, id)
	}
	return ids
}

// ---- 版本 ----

func (s *Store) Versions(artifactID string) ([]store.Version, error) {
	rows, err := s.DB.Query(`SELECT v.number,v.message,v.source,v.entry,v.author_user_id,COALESCE(u.name,''),v.author_key_id,v.total_size,v.file_count,v.warnings,v.created_at
		FROM versions v LEFT JOIN users u ON u.id=v.author_user_id WHERE v.artifact_id=? ORDER BY v.number DESC`, artifactID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []store.Version{}
	for rows.Next() {
		v := store.Version{ArtifactID: artifactID}
		var au, ak sql.NullInt64
		if err := rows.Scan(&v.Number, &v.Message, &v.Source, &v.Entry, &au, &v.AuthorName, &ak, &v.TotalSize, &v.FileCount, &v.Warnings, &v.CreatedAt); err != nil {
			return nil, err
		}
		if au.Valid {
			v.AuthorUserID = &au.Int64
		}
		if ak.Valid {
			v.AuthorKeyID = &ak.Int64
		}
		out = append(out, v)
	}
	return out, rows.Err()
}

func (s *Store) VersionByNumber(artifactID string, n int) (*store.Version, error) {
	v := &store.Version{ArtifactID: artifactID}
	var au, ak sql.NullInt64
	err := s.DB.QueryRow(`SELECT v.number,v.message,v.source,v.entry,v.author_user_id,COALESCE(u.name,''),v.author_key_id,v.total_size,v.file_count,v.warnings,v.created_at
		FROM versions v LEFT JOIN users u ON u.id=v.author_user_id WHERE v.artifact_id=? AND v.number=?`, artifactID, n).
		Scan(&v.Number, &v.Message, &v.Source, &v.Entry, &au, &v.AuthorName, &ak, &v.TotalSize, &v.FileCount, &v.Warnings, &v.CreatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, store.ErrNotFound
	}
	if au.Valid {
		v.AuthorUserID = &au.Int64
	}
	if ak.Valid {
		v.AuthorKeyID = &ak.Int64
	}
	return v, err
}

func (s *Store) VersionFiles(artifactID string, n int) ([]store.VersionFile, error) {
	rows, err := s.DB.Query(`SELECT path,sha256,size,mime FROM version_files WHERE artifact_id=? AND version=? ORDER BY path`, artifactID, n)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []store.VersionFile{}
	for rows.Next() {
		var f store.VersionFile
		if err := rows.Scan(&f.Path, &f.SHA256, &f.Size, &f.Mime); err != nil {
			return nil, err
		}
		out = append(out, f)
	}
	return out, rows.Err()
}

func (s *Store) VersionFile(artifactID string, n int, path string) (*store.VersionFile, error) {
	f := &store.VersionFile{}
	err := s.DB.QueryRow(`SELECT path,sha256,size,mime FROM version_files WHERE artifact_id=? AND version=? AND path=?`, artifactID, n, path).Scan(&f.Path, &f.SHA256, &f.Size, &f.Mime)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, store.ErrNotFound
	}
	return f, err
}

// ---- blob 与统计 ----

// BlobLocation 返回某个内容（按 sha256）当前存放的一处位置。
func (s *Store) BlobLocation(sha string) (blob.Loc, bool) {
	var l blob.Loc
	err := s.DB.QueryRow(`SELECT artifact_id,version,path FROM version_files WHERE sha256=? ORDER BY version DESC LIMIT 1`, sha).Scan(&l.ArtifactID, &l.Version, &l.Path)
	return l, err == nil
}

// LiveFileKeys 返回数据库中所有仍被引用的对象键。
func (s *Store) LiveFileKeys() (map[string]bool, error) {
	rows, err := s.DB.Query(`SELECT artifact_id,version,path FROM version_files`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	m := map[string]bool{}
	for rows.Next() {
		var l blob.Loc
		if err := rows.Scan(&l.ArtifactID, &l.Version, &l.Path); err != nil {
			return nil, err
		}
		m[l.Key()] = true
	}
	return m, rows.Err()
}

// UnreferencedBlobs 返回没有任何版本引用的 blob。
func (s *Store) UnreferencedBlobs() ([]store.VersionFile, error) {
	rows, err := s.DB.Query(`SELECT b.sha256, b.size FROM blobs b WHERE NOT EXISTS (SELECT 1 FROM version_files vf WHERE vf.sha256=b.sha256)`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []store.VersionFile
	for rows.Next() {
		var f store.VersionFile
		rows.Scan(&f.SHA256, &f.Size)
		out = append(out, f)
	}
	return out, rows.Err()
}

func (s *Store) DeleteBlobRow(sha string) error {
	_, err := s.Exec(`DELETE FROM blobs WHERE sha256=?`, sha)
	return err
}

func (s *Store) Counts() store.Counts {
	var c store.Counts
	s.DB.QueryRow(`SELECT COUNT(*) FROM users`).Scan(&c.Users)
	c.ActiveKeys = s.CountActiveKeys()
	s.DB.QueryRow(`SELECT COUNT(*), COALESCE(SUM(views),0) FROM artifacts WHERE deleted_at IS NULL`).Scan(&c.Artifacts, &c.TotalViews)
	s.DB.QueryRow(`SELECT COUNT(*) FROM artifacts WHERE deleted_at IS NOT NULL`).Scan(&c.Trashed)
	s.DB.QueryRow(`SELECT COUNT(*) FROM versions`).Scan(&c.Versions)
	s.DB.QueryRow(`SELECT COUNT(*), COALESCE(SUM(size),0) FROM blobs`).Scan(&c.Blobs, &c.BlobBytes)
	s.DB.QueryRow(`SELECT COUNT(*) FROM versions WHERE created_at >= ?`, now()-86400).Scan(&c.PublishesToday)
	return c
}

func (s *Store) RecentVersions(ownerID int64, limit int) []store.RecentVersion {
	q := `SELECT v.artifact_id, a.title, v.number, v.source, v.message, COALESCE(u.name,''), v.warnings, v.created_at
		FROM versions v JOIN artifacts a ON a.id=v.artifact_id LEFT JOIN users u ON u.id=v.author_user_id WHERE a.deleted_at IS NULL`
	args := []any{}
	if ownerID > 0 {
		q += ` AND a.owner_id=?`
		args = append(args, ownerID)
	}
	q += ` ORDER BY v.created_at DESC, v.number DESC LIMIT ?`
	args = append(args, limit)
	rows, err := s.DB.Query(q, args...)
	out := []store.RecentVersion{}
	if err != nil {
		return out
	}
	defer rows.Close()
	for rows.Next() {
		var r store.RecentVersion
		rows.Scan(&r.ArtifactID, &r.Title, &r.Number, &r.Source, &r.Message, &r.Author, &r.Warnings, &r.CreatedAt)
		out = append(out, r)
	}
	return out
}

// PublishesPerDay 返回最近 days 天每天的版本数（按 UTC+8 自然日）。
func (s *Store) PublishesPerDay(days int, ownerID int64) []int64 {
	out := make([]int64, days)
	start := (now()+8*3600)/86400*86400 - 8*3600 - int64(days-1)*86400
	q := `SELECT (v.created_at - ?) / 86400, COUNT(*) FROM versions v`
	args := []any{start}
	if ownerID > 0 {
		q += ` JOIN artifacts a ON a.id=v.artifact_id WHERE a.owner_id=? AND v.created_at >= ?`
		args = append(args, ownerID, start)
	} else {
		q += ` WHERE v.created_at >= ?`
		args = append(args, start)
	}
	q += ` GROUP BY 1`
	rows, err := s.DB.Query(q, args...)
	if err != nil {
		return out
	}
	defer rows.Close()
	for rows.Next() {
		var d, n int64
		rows.Scan(&d, &n)
		if d >= 0 && d < int64(days) {
			out[d] = n
		}
	}
	return out
}

// AllArtifactIDs 返回所有 artifact 的 ID（含回收站中的）。
func (s *Store) AllArtifactIDs() ([]string, error) {
	rows, err := s.DB.Query(`SELECT id FROM artifacts ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []string
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		out = append(out, id)
	}
	return out, rows.Err()
}

// FileRef 是版本里一个文件的位置和内容哈希。
type FileRef struct {
	Loc    blob.Loc
	SHA256 string
}

// FileRefs 返回全部版本文件（迁移旧版本地文件布局时用）。
func (s *Store) FileRefs() ([]FileRef, error) {
	rows, err := s.DB.Query(`SELECT artifact_id,version,path,sha256 FROM version_files ORDER BY artifact_id,version,path`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []FileRef
	for rows.Next() {
		var f FileRef
		if err := rows.Scan(&f.Loc.ArtifactID, &f.Loc.Version, &f.Loc.Path, &f.SHA256); err != nil {
			return nil, err
		}
		out = append(out, f)
	}
	return out, rows.Err()
}
