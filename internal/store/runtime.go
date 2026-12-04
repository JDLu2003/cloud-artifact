package store

// 运行数据：连接的记录、事件、参与者和邀请。读取在这里；写入由 internal/runtime 在 s.Tx 里完成。

import (
	"database/sql"
	"encoding/json"
	"errors"
	"strconv"
)

// Record 是连接里的一条记录。
type Record struct {
	ArtifactID string
	Conn       string
	ID         int64
	Kind       string
	Key        *string
	Data       json.RawMessage
	ByID       string
	ByName     string
	CreatedAt  int64
	UpdatedAt  int64
}

// Event 是一次动作或参与者变化的记录。GID 全局递增，Seq 在 artifact 内递增。
type Event struct {
	GID        int64
	ArtifactID string
	Seq        int64
	Conn       string
	Kind       string
	Action     string
	Args       json.RawMessage
	Result     json.RawMessage
	ByID       string
	ByName     string
	Via        string
	Note       string
	TS         int64
}

// Participant 是 artifact 的成员或访客。PID 为 u:<用户 ID> 或 g:<随机串>。
type Participant struct {
	ArtifactID string `json:"-"`
	PID        string `json:"id"`
	Role       string `json:"role"`
	Name       string `json:"name"`
	Invite     string `json:"invite,omitempty"`
	CreatedAt  int64  `json:"created_at"`
}

// Invite 是访客邀请链接。Name 非空时链接只能用一次，加入者就叫这个名字。
type Invite struct {
	ArtifactID string `json:"-"`
	ID         string `json:"id"`
	Role       string `json:"role"`
	Name       string `json:"name"`
	Uses       int64  `json:"uses"`
	CreatedAt  int64  `json:"created_at"`
}

const recordCols = `artifact_id, conn, id, kind, key, data, by_id, by_name, created_at, updated_at`

// ScanRecord 读取一行记录（供 internal/runtime 在事务里使用）。
func ScanRecord(r scanner) (*Record, error) {
	var x Record
	var key sql.NullString
	var data string
	if err := r.Scan(&x.ArtifactID, &x.Conn, &x.ID, &x.Kind, &key, &data, &x.ByID, &x.ByName, &x.CreatedAt, &x.UpdatedAt); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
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

// RecordCols 是 ScanRecord 需要的列。
const RecordCols = recordCols

// Records 返回连接的全部记录，按编号排序。
func (s *Store) Records(artifactID, conn string) ([]Record, error) {
	rows, err := s.DB.Query(`SELECT `+recordCols+` FROM rt_records WHERE artifact_id=? AND conn=? ORDER BY id`, artifactID, conn)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Record{}
	for rows.Next() {
		r, err := ScanRecord(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *r)
	}
	return out, rows.Err()
}

const eventCols = `id, artifact_id, seq, conn, kind, action, args, result, by_id, by_name, via, note, ts`

func scanEvents(rows *sql.Rows) ([]Event, error) {
	defer rows.Close()
	out := []Event{}
	for rows.Next() {
		var e Event
		var args, res string
		if err := rows.Scan(&e.GID, &e.ArtifactID, &e.Seq, &e.Conn, &e.Kind, &e.Action, &args, &res, &e.ByID, &e.ByName, &e.Via, &e.Note, &e.TS); err != nil {
			return nil, err
		}
		e.Args, e.Result = json.RawMessage(args), json.RawMessage(res)
		out = append(out, e)
	}
	return out, rows.Err()
}

// EventsSince 返回 artifact 中序号大于 since 的事件（最多 limit 条）。
func (s *Store) EventsSince(artifactID string, since int64, limit int) ([]Event, error) {
	rows, err := s.DB.Query(`SELECT `+eventCols+` FROM rt_events WHERE artifact_id=? AND seq>? ORDER BY seq LIMIT ?`, artifactID, since, limit)
	if err != nil {
		return nil, err
	}
	return scanEvents(rows)
}

// EventsAfterGID 返回全局编号大于 gid 的事件，供推送使用。
func (s *Store) EventsAfterGID(gid int64, limit int) ([]Event, error) {
	rows, err := s.DB.Query(`SELECT `+eventCols+` FROM rt_events WHERE id>? ORDER BY id LIMIT ?`, gid, limit)
	if err != nil {
		return nil, err
	}
	return scanEvents(rows)
}

// MaxEventGID 返回最大的事件全局编号。
func (s *Store) MaxEventGID() int64 {
	var n sql.NullInt64
	s.DB.QueryRow(`SELECT MAX(id) FROM rt_events`).Scan(&n)
	return n.Int64
}

// LastSeq 返回 artifact 最新的事件序号。
func (s *Store) LastSeq(artifactID string) int64 {
	var n sql.NullInt64
	s.DB.QueryRow(`SELECT MAX(seq) FROM rt_events WHERE artifact_id=?`, artifactID).Scan(&n)
	return n.Int64
}

const partCols = `artifact_id, pid, role, name, invite, created_at`

func scanPart(r scanner) (*Participant, error) {
	var p Participant
	if err := r.Scan(&p.ArtifactID, &p.PID, &p.Role, &p.Name, &p.Invite, &p.CreatedAt); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	return &p, nil
}

// Participants 返回 artifact 的全部参与者。
func (s *Store) Participants(artifactID string) ([]Participant, error) {
	rows, err := s.DB.Query(`SELECT `+partCols+` FROM rt_participants WHERE artifact_id=? ORDER BY created_at, pid`, artifactID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Participant{}
	for rows.Next() {
		p, err := scanPart(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *p)
	}
	return out, rows.Err()
}

// Participant 按参与者 ID 查找。
func (s *Store) Participant(artifactID, pid string) (*Participant, error) {
	return scanPart(s.DB.QueryRow(`SELECT `+partCols+` FROM rt_participants WHERE artifact_id=? AND pid=?`, artifactID, pid))
}

// ParticipantByToken 按访客令牌的哈希查找。
func (s *Store) ParticipantByToken(artifactID, hash string) (*Participant, error) {
	return scanPart(s.DB.QueryRow(`SELECT `+partCols+` FROM rt_participants WHERE artifact_id=? AND token_hash=?`, artifactID, hash))
}

// IsParticipant 判断用户是不是 artifact 的参与者。
func (s *Store) IsParticipant(artifactID string, userID int64) bool {
	var n int
	s.DB.QueryRow(`SELECT 1 FROM rt_participants WHERE artifact_id=? AND pid=?`, artifactID, UserPID(userID)).Scan(&n)
	return n == 1
}

// UserPID 是账号对应的参与者 ID。
func UserPID(userID int64) string { return "u:" + itoa(userID) }

func itoa(n int64) string { return strconv.FormatInt(n, 10) }

const inviteCols = `artifact_id, id, role, name, uses, created_at`

func scanInvite(r scanner) (*Invite, error) {
	var x Invite
	if err := r.Scan(&x.ArtifactID, &x.ID, &x.Role, &x.Name, &x.Uses, &x.CreatedAt); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	return &x, nil
}

// Invites 返回 artifact 的全部邀请链接。
func (s *Store) Invites(artifactID string) ([]Invite, error) {
	rows, err := s.DB.Query(`SELECT `+inviteCols+` FROM rt_invites WHERE artifact_id=? ORDER BY created_at, id`, artifactID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Invite{}
	for rows.Next() {
		x, err := scanInvite(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *x)
	}
	return out, rows.Err()
}

// InviteByID 查找一个邀请。
func (s *Store) InviteByID(artifactID, id string) (*Invite, error) {
	return scanInvite(s.DB.QueryRow(`SELECT `+inviteCols+` FROM rt_invites WHERE artifact_id=? AND id=?`, artifactID, id))
}

// InboxItem 是跨 artifact 汇总的收件箱事项。
type InboxItem struct {
	Record
	Title string
}

// OpenInbox 返回用户名下所有 artifact 里尚未完成的收件箱事项（不含回收站）。
func (s *Store) OpenInbox(ownerID int64, limit int) ([]InboxItem, error) {
	rows, err := s.DB.Query(`SELECT r.artifact_id, r.conn, r.id, r.kind, r.key, r.data, r.by_id, r.by_name, r.created_at, r.updated_at, a.title
		FROM rt_records r JOIN artifacts a ON a.id=r.artifact_id
		WHERE r.kind='inbox' AND a.owner_id=? AND a.deleted_at IS NULL AND json_extract(r.data,'$.status')='open'
		ORDER BY r.created_at, r.artifact_id, r.id LIMIT ?`, ownerID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []InboxItem{}
	for rows.Next() {
		var it InboxItem
		var key sql.NullString
		var data string
		if err := rows.Scan(&it.ArtifactID, &it.Conn, &it.ID, &it.Kind, &key, &data, &it.ByID, &it.ByName, &it.CreatedAt, &it.UpdatedAt, &it.Title); err != nil {
			return nil, err
		}
		if key.Valid {
			k := key.String
			it.Key = &k
		}
		it.Data = json.RawMessage(data)
		out = append(out, it)
	}
	return out, rows.Err()
}
