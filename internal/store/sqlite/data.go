package sqlite

// 运行数据（store.Data）的 SQLite 实现：单独的数据库文件 runtime.db，只写在本机。
//
// 运行数据写得频繁，不经集群复制：多机时只有写节点使用它（相关请求都转给写节点），
// 按独立的策略备份；换写节点时，新的写节点在备份比本机新时从备份恢复（见 cmd/artifactd）。
// 新旧比较用库里记录的最后写入时间（meta 表的 written_at）。

import (
	"cmp"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"vps-artifact/internal/store"

	sqlite "modernc.org/sqlite"
)

// execer 是写事务里可用的操作。
type execer interface {
	Exec(q string, args ...any) (sql.Result, error)
	QueryRow(q string, args ...any) *sql.Row
	Query(q string, args ...any) (*sql.Rows, error)
}

// Data 是 store.Data 的实现。
type Data struct {
	db      *sql.DB
	path    string
	mu      sync.Mutex   // 串行化写事务和恢复
	written atomic.Int64 // 最后一次写入的时间（UnixNano），与 meta 表一致
}

var _ store.Data = (*Data)(nil)

var dataMigrations = []string{
	`
CREATE TABLE records(
  artifact_id TEXT NOT NULL,
  conn TEXT NOT NULL,
  id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  key TEXT,
  data TEXT NOT NULL,
  by_id TEXT NOT NULL,
  by_name TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(artifact_id, conn, id)
);
CREATE UNIQUE INDEX records_key ON records(artifact_id, conn, key) WHERE key IS NOT NULL;
CREATE INDEX records_kind ON records(kind, artifact_id);
CREATE TABLE events(
  id INTEGER PRIMARY KEY,
  artifact_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  conn TEXT NOT NULL,
  kind TEXT NOT NULL,
  action TEXT NOT NULL,
  args TEXT NOT NULL,
  result TEXT NOT NULL,
  by_id TEXT NOT NULL,
  by_name TEXT NOT NULL,
  via TEXT NOT NULL DEFAULT '',
  note TEXT NOT NULL DEFAULT '',
  ts INTEGER NOT NULL
);
CREATE UNIQUE INDEX events_seq ON events(artifact_id, seq);
CREATE TABLE counters(
  artifact_id TEXT NOT NULL,
  conn TEXT NOT NULL,
  next INTEGER NOT NULL,
  PRIMARY KEY(artifact_id, conn)
);
CREATE TABLE meta(
  key TEXT PRIMARY KEY,
  value INTEGER NOT NULL
);
`,
}

// OpenData 打开（必要时创建）运行数据库。
func OpenData(path string) (*Data, error) {
	if err := os.MkdirAll(filepath.Dir(path), 0o750); err != nil {
		return nil, err
	}
	db, err := openDB(path)
	if err != nil {
		return nil, err
	}
	if err := migrateDB(db, dataMigrations); err != nil {
		db.Close()
		return nil, fmt.Errorf("运行数据库迁移失败：%w", err)
	}
	d := &Data{db: db, path: path}
	d.written.Store(readWrittenAt(db))
	return d, nil
}

func readWrittenAt(db *sql.DB) int64 {
	var n int64
	db.QueryRow(`SELECT value FROM meta WHERE key='written_at'`).Scan(&n)
	return n
}

// WrittenAt 返回最后一次写入的时间（UnixNano），从未写入时为 0。
func (d *Data) WrittenAt() int64 { return d.written.Load() }

func (d *Data) Close() error { return d.db.Close() }

// BackupTo 把运行数据库在线导出到一个新文件。
func (d *Data) BackupTo(path string) error {
	_, err := d.db.Exec(`VACUUM INTO ?`, path)
	return err
}

// write 在本机的一个事务里执行 fn。
func (d *Data) write(ctx context.Context, fn func(execer) error) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	tx, err := d.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	if err := fn(tx); err != nil {
		tx.Rollback()
		return err
	}
	at := max(time.Now().UnixNano(), d.written.Load()+1)
	if _, err := tx.Exec(`INSERT INTO meta(key,value) VALUES('written_at',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value`, at); err != nil {
		tx.Rollback()
		return err
	}
	if err := tx.Commit(); err != nil {
		return err
	}
	d.written.Store(at)
	return nil
}

// Snapshot 写出整个运行数据库（供备份使用）。
func (d *Data) Snapshot(w io.Writer) error {
	tmp := filepath.Join(filepath.Dir(d.path), fmt.Sprintf(".runtime-snapshot-%d.db", time.Now().UnixNano()))
	defer os.Remove(tmp)
	if err := d.BackupTo(tmp); err != nil {
		return err
	}
	f, err := os.Open(tmp)
	if err != nil {
		return err
	}
	defer f.Close()
	_, err = io.Copy(w, f)
	return err
}

// RestoreIfNewer 在快照比本机数据新时用它替换本机数据，返回是否替换了。
func (d *Data) RestoreIfNewer(r io.Reader) (bool, error) {
	f, err := os.CreateTemp(filepath.Dir(d.path), ".runtime-restore-*.db")
	if err != nil {
		return false, err
	}
	defer os.Remove(f.Name())
	if _, err := io.Copy(f, r); err != nil {
		f.Close()
		return false, err
	}
	if err := f.Close(); err != nil {
		return false, err
	}
	snap, err := sql.Open("sqlite", "file:"+f.Name()+"?mode=ro")
	if err != nil {
		return false, err
	}
	at := readWrittenAt(snap)
	snap.Close()
	d.mu.Lock()
	defer d.mu.Unlock()
	if at <= d.written.Load() {
		return false, nil
	}
	conn, err := d.db.Conn(context.Background())
	if err != nil {
		return false, err
	}
	defer conn.Close()
	err = conn.Raw(func(dc any) error {
		rc, ok := dc.(interface {
			NewRestore(string) (*sqlite.Backup, error)
		})
		if !ok {
			return fmt.Errorf("SQLite 驱动不支持在线恢复")
		}
		b, err := rc.NewRestore(f.Name())
		if err != nil {
			return err
		}
		if _, err := b.Step(-1); err != nil {
			b.Finish()
			return err
		}
		return b.Finish()
	})
	if err != nil {
		return false, fmt.Errorf("恢复运行数据: %w", err)
	}
	if err := migrateDB(d.db, dataMigrations); err != nil {
		return true, err
	}
	d.written.Store(readWrittenAt(d.db))
	return true, nil
}

const recordCols = `artifact_id, conn, id, kind, key, data, by_id, by_name, created_at, updated_at`

func scanRecord(r scanner) (*store.Record, error) {
	var x store.Record
	var key sql.NullString
	var data string
	if err := r.Scan(&x.ArtifactID, &x.Conn, &x.ID, &x.Kind, &key, &data, &x.ByID, &x.ByName, &x.CreatedAt, &x.UpdatedAt); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, store.ErrNotFound
		}
		return nil, err
	}
	if key.Valid {
		k := key.String
		x.Key = &k
	}
	x.Data = json.RawMessage(data)
	return &x, nil
}

func scanRecords(rows *sql.Rows, err error) ([]store.Record, error) {
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []store.Record{}
	for rows.Next() {
		r, err := scanRecord(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *r)
	}
	return out, rows.Err()
}

func (d *Data) Records(artifactID, conn string) ([]store.Record, error) {
	return scanRecords(d.db.Query(`SELECT `+recordCols+` FROM records WHERE artifact_id=? AND conn=? ORDER BY id`, artifactID, conn))
}

const eventCols = `id, artifact_id, seq, conn, kind, action, args, result, by_id, by_name, via, note, ts`

func scanEvents(rows *sql.Rows, err error) ([]store.Event, error) {
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []store.Event{}
	for rows.Next() {
		var e store.Event
		var args, res string
		if err := rows.Scan(&e.Pos, &e.ArtifactID, &e.Seq, &e.Conn, &e.Kind, &e.Action, &args, &res, &e.ByID, &e.ByName, &e.Via, &e.Note, &e.TS); err != nil {
			return nil, err
		}
		e.Args, e.Result = json.RawMessage(args), json.RawMessage(res)
		out = append(out, e)
	}
	return out, rows.Err()
}

func (d *Data) LastSeq(artifactID string) (int64, error) {
	var n sql.NullInt64
	err := d.db.QueryRow(`SELECT MAX(seq) FROM events WHERE artifact_id=?`, artifactID).Scan(&n)
	return n.Int64, err
}

func (d *Data) EventsSince(artifactID string, seq int64, limit int) ([]store.Event, error) {
	return scanEvents(d.db.Query(`SELECT `+eventCols+` FROM events WHERE artifact_id=? AND seq>? ORDER BY seq LIMIT ?`, artifactID, seq, limit))
}

func (d *Data) EventsAfter(pos int64, limit int) ([]store.Event, error) {
	return scanEvents(d.db.Query(`SELECT `+eventCols+` FROM events WHERE id>? ORDER BY id LIMIT ?`, pos, limit))
}

func (d *Data) LastPos() (int64, error) {
	var n sql.NullInt64
	err := d.db.QueryRow(`SELECT MAX(id) FROM events`).Scan(&n)
	return n.Int64, err
}

func (d *Data) Find(f store.Filter) ([]store.Record, error) {
	if f.Limit <= 0 {
		f.Limit = 100
	}
	out := []store.Record{}
	// 分批查询，避免 IN 列表过长
	for len(f.Artifacts) > 0 {
		n := min(len(f.Artifacts), 500)
		ids := f.Artifacts[:n]
		f.Artifacts = f.Artifacts[n:]
		q := `SELECT ` + recordCols + ` FROM records WHERE kind=? AND artifact_id IN (?` + strings.Repeat(",?", n-1) + `)`
		args := []any{f.Kind}
		for _, id := range ids {
			args = append(args, id)
		}
		if f.Field != "" {
			q += ` AND json_extract(data, ?)=?`
			args = append(args, `$."`+strings.ReplaceAll(f.Field, `"`, `\"`)+`"`, f.Equals)
		}
		q += ` ORDER BY created_at, artifact_id, id LIMIT ?`
		recs, err := scanRecords(d.db.Query(q, append(args, f.Limit)...))
		if err != nil {
			return nil, err
		}
		out = append(out, recs...)
	}
	slices.SortFunc(out, func(a, b store.Record) int {
		return cmp.Or(cmp.Compare(a.CreatedAt, b.CreatedAt), strings.Compare(a.ArtifactID, b.ArtifactID), cmp.Compare(a.ID, b.ID))
	})
	if len(out) > f.Limit {
		out = out[:f.Limit]
	}
	return out, nil
}

func (d *Data) ArtifactIDs() ([]string, error) {
	rows, err := d.db.Query(`SELECT artifact_id FROM records UNION SELECT artifact_id FROM events ORDER BY 1`)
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

func (d *Data) Update(ctx context.Context, artifactID string, fn func(store.DataTx) error) error {
	if ctx == nil {
		ctx = context.Background()
	}
	return d.write(ctx, func(x execer) error { return fn(&dataTx{x: x, aid: artifactID}) })
}

func (d *Data) Purge(artifactID string) error {
	return d.write(context.Background(), func(x execer) error {
		for _, t := range []string{"records", "events", "counters"} {
			if _, err := x.Exec(`DELETE FROM `+t+` WHERE artifact_id=?`, artifactID); err != nil {
				return err
			}
		}
		return nil
	})
}

// dataTx 是 store.DataTx 的实现，限定在一个 artifact 上。
type dataTx struct {
	x   execer
	aid string
}

func (t *dataTx) Get(conn string, id int64) (*store.Record, error) {
	return scanRecord(t.x.QueryRow(`SELECT `+recordCols+` FROM records WHERE artifact_id=? AND conn=? AND id=?`, t.aid, conn, id))
}

func (t *dataTx) GetByKey(conn, key string) (*store.Record, error) {
	return scanRecord(t.x.QueryRow(`SELECT `+recordCols+` FROM records WHERE artifact_id=? AND conn=? AND key=?`, t.aid, conn, key))
}

func (t *dataTx) Count(conn string) (int64, error) {
	var n int64
	err := t.x.QueryRow(`SELECT COUNT(*) FROM records WHERE artifact_id=? AND conn=?`, t.aid, conn).Scan(&n)
	return n, err
}

func (t *dataTx) Bytes() (int64, error) {
	var n int64
	err := t.x.QueryRow(`SELECT COALESCE(SUM(length(CAST(data AS BLOB))),0) FROM records WHERE artifact_id=?`, t.aid).Scan(&n)
	return n, err
}

func (t *dataTx) Insert(rec *store.Record) error {
	if _, err := t.x.Exec(`INSERT INTO counters(artifact_id,conn,next) VALUES(?,?,1)
		ON CONFLICT(artifact_id,conn) DO UPDATE SET next=next+1`, t.aid, rec.Conn); err != nil {
		return err
	}
	var id int64
	if err := t.x.QueryRow(`SELECT next FROM counters WHERE artifact_id=? AND conn=?`, t.aid, rec.Conn).Scan(&id); err != nil {
		return err
	}
	var key any
	if rec.Key != nil {
		key = *rec.Key
	}
	if _, err := t.x.Exec(`INSERT INTO records(artifact_id,conn,id,kind,key,data,by_id,by_name,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)`,
		t.aid, rec.Conn, id, rec.Kind, key, string(rec.Data), rec.ByID, rec.ByName, rec.CreatedAt, rec.UpdatedAt); err != nil {
		return err
	}
	rec.ArtifactID, rec.ID = t.aid, id
	return nil
}

func (t *dataTx) Save(rec *store.Record) error {
	_, err := t.x.Exec(`UPDATE records SET data=?, updated_at=? WHERE artifact_id=? AND conn=? AND id=?`,
		string(rec.Data), rec.UpdatedAt, t.aid, rec.Conn, rec.ID)
	return err
}

func (t *dataTx) Delete(conn string, id int64) error {
	_, err := t.x.Exec(`DELETE FROM records WHERE artifact_id=? AND conn=? AND id=?`, t.aid, conn, id)
	return err
}

func (t *dataTx) Clear(conn string) (int64, error) {
	res, err := t.x.Exec(`DELETE FROM records WHERE artifact_id=? AND conn=?`, t.aid, conn)
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

func (t *dataTx) Append(e *store.Event) error {
	var seq int64
	if err := t.x.QueryRow(`SELECT COALESCE(MAX(seq),0)+1 FROM events WHERE artifact_id=?`, t.aid).Scan(&seq); err != nil {
		return err
	}
	args, res := string(e.Args), string(e.Result)
	if args == "" {
		args = "{}"
	}
	if res == "" {
		res = "{}"
	}
	r, err := t.x.Exec(`INSERT INTO events(artifact_id,seq,conn,kind,action,args,result,by_id,by_name,via,note,ts) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)`,
		t.aid, seq, e.Conn, e.Kind, e.Action, args, res, e.ByID, e.ByName, e.Via, e.Note, e.TS)
	if err != nil {
		return err
	}
	e.ArtifactID, e.Seq = t.aid, seq
	e.Pos, _ = r.LastInsertId()
	return nil
}

func (t *dataTx) TrimEvents(seq int64) error {
	_, err := t.x.Exec(`DELETE FROM events WHERE artifact_id=? AND seq<=?`, t.aid, seq)
	return err
}
