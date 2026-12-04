package sqlite

// 运行数据（store.Data）的 SQLite 实现：表 rt_records、rt_events、rt_counters。

import (
	"cmp"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"slices"
	"strings"

	"vps-artifact/internal/store"
)

// execer 是写事务里可用的操作，*Tx（经集群复制）和 *sql.Tx（本机）都满足。
type execer interface {
	Exec(q string, args ...any) (sql.Result, error)
	QueryRow(q string, args ...any) *sql.Row
	Query(q string, args ...any) (*sql.Rows, error)
}

// Data 是 store.Data 的实现。
type Data struct {
	db    *sql.DB
	write func(ctx context.Context, fn func(execer) error) error
}

var _ store.Data = (*Data)(nil)

// NewData 把运行数据放在控制元数据的库里，写入随集群复制。
func NewData(s *Store) *Data {
	return &Data{db: s.DB, write: func(ctx context.Context, fn func(execer) error) error {
		for attempt := 0; ; attempt++ {
			err := s.Tx(ctx, func(tx *Tx) error { return fn(tx) })
			if errors.Is(err, store.ErrConflict) && attempt < 3 {
				continue
			}
			return err
		}
	}}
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
	return scanRecords(d.db.Query(`SELECT `+recordCols+` FROM rt_records WHERE artifact_id=? AND conn=? ORDER BY id`, artifactID, conn))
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
	err := d.db.QueryRow(`SELECT MAX(seq) FROM rt_events WHERE artifact_id=?`, artifactID).Scan(&n)
	return n.Int64, err
}

func (d *Data) EventsSince(artifactID string, seq int64, limit int) ([]store.Event, error) {
	return scanEvents(d.db.Query(`SELECT `+eventCols+` FROM rt_events WHERE artifact_id=? AND seq>? ORDER BY seq LIMIT ?`, artifactID, seq, limit))
}

func (d *Data) EventsAfter(pos int64, limit int) ([]store.Event, error) {
	return scanEvents(d.db.Query(`SELECT `+eventCols+` FROM rt_events WHERE id>? ORDER BY id LIMIT ?`, pos, limit))
}

func (d *Data) LastPos() (int64, error) {
	var n sql.NullInt64
	err := d.db.QueryRow(`SELECT MAX(id) FROM rt_events`).Scan(&n)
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
		q := `SELECT ` + recordCols + ` FROM rt_records WHERE kind=? AND artifact_id IN (?` + strings.Repeat(",?", n-1) + `)`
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
	rows, err := d.db.Query(`SELECT artifact_id FROM rt_records UNION SELECT artifact_id FROM rt_events ORDER BY 1`)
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
		for _, t := range []string{"rt_records", "rt_events", "rt_counters"} {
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
	return scanRecord(t.x.QueryRow(`SELECT `+recordCols+` FROM rt_records WHERE artifact_id=? AND conn=? AND id=?`, t.aid, conn, id))
}

func (t *dataTx) GetByKey(conn, key string) (*store.Record, error) {
	return scanRecord(t.x.QueryRow(`SELECT `+recordCols+` FROM rt_records WHERE artifact_id=? AND conn=? AND key=?`, t.aid, conn, key))
}

func (t *dataTx) Count(conn string) (int64, error) {
	var n int64
	err := t.x.QueryRow(`SELECT COUNT(*) FROM rt_records WHERE artifact_id=? AND conn=?`, t.aid, conn).Scan(&n)
	return n, err
}

func (t *dataTx) Bytes() (int64, error) {
	var n int64
	err := t.x.QueryRow(`SELECT COALESCE(SUM(length(CAST(data AS BLOB))),0) FROM rt_records WHERE artifact_id=?`, t.aid).Scan(&n)
	return n, err
}

func (t *dataTx) Insert(rec *store.Record) error {
	if _, err := t.x.Exec(`INSERT INTO rt_counters(artifact_id,conn,next) VALUES(?,?,1)
		ON CONFLICT(artifact_id,conn) DO UPDATE SET next=next+1`, t.aid, rec.Conn); err != nil {
		return err
	}
	var id int64
	if err := t.x.QueryRow(`SELECT next FROM rt_counters WHERE artifact_id=? AND conn=?`, t.aid, rec.Conn).Scan(&id); err != nil {
		return err
	}
	var key any
	if rec.Key != nil {
		key = *rec.Key
	}
	if _, err := t.x.Exec(`INSERT INTO rt_records(artifact_id,conn,id,kind,key,data,by_id,by_name,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)`,
		t.aid, rec.Conn, id, rec.Kind, key, string(rec.Data), rec.ByID, rec.ByName, rec.CreatedAt, rec.UpdatedAt); err != nil {
		return err
	}
	rec.ArtifactID, rec.ID = t.aid, id
	return nil
}

func (t *dataTx) Save(rec *store.Record) error {
	_, err := t.x.Exec(`UPDATE rt_records SET data=?, updated_at=? WHERE artifact_id=? AND conn=? AND id=?`,
		string(rec.Data), rec.UpdatedAt, t.aid, rec.Conn, rec.ID)
	return err
}

func (t *dataTx) Delete(conn string, id int64) error {
	_, err := t.x.Exec(`DELETE FROM rt_records WHERE artifact_id=? AND conn=? AND id=?`, t.aid, conn, id)
	return err
}

func (t *dataTx) Clear(conn string) (int64, error) {
	res, err := t.x.Exec(`DELETE FROM rt_records WHERE artifact_id=? AND conn=?`, t.aid, conn)
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

func (t *dataTx) Append(e *store.Event) error {
	var seq int64
	if err := t.x.QueryRow(`SELECT COALESCE(MAX(seq),0)+1 FROM rt_events WHERE artifact_id=?`, t.aid).Scan(&seq); err != nil {
		return err
	}
	args, res := string(e.Args), string(e.Result)
	if args == "" {
		args = "{}"
	}
	if res == "" {
		res = "{}"
	}
	r, err := t.x.Exec(`INSERT INTO rt_events(artifact_id,seq,conn,kind,action,args,result,by_id,by_name,via,note,ts) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)`,
		t.aid, seq, e.Conn, e.Kind, e.Action, args, res, e.ByID, e.ByName, e.Via, e.Note, e.TS)
	if err != nil {
		return err
	}
	e.ArtifactID, e.Seq = t.aid, seq
	e.Pos, _ = r.LastInsertId()
	return nil
}

func (t *dataTx) TrimEvents(seq int64) error {
	_, err := t.x.Exec(`DELETE FROM rt_events WHERE artifact_id=? AND seq<=?`, t.aid, seq)
	return err
}
