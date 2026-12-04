package store

import (
	"context"
	"encoding/json"
)

// Record 是连接里的一条记录。
type Record struct {
	ArtifactID string
	Conn       string
	ID         int64 // 连接内递增，删除后不复用
	Kind       string
	Key        *string // 用 set 写入时的 key
	Data       json.RawMessage
	ByID       string
	ByName     string
	CreatedAt  int64
	UpdatedAt  int64
}

// Event 是一次动作或参与者变化。
type Event struct {
	// Pos 是事件在整个存储里的位置，只增不减，供推送按顺序读取。换成另一份数据（例如恢复备份）后可能变小。
	Pos        int64
	ArtifactID string
	Seq        int64 // artifact 内递增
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

// Filter 跨 artifact 查找记录。
type Filter struct {
	Artifacts []string // 只在这些 artifact 里找
	Kind      string   // 后端名，如 inbox
	Field     string   // 可选：记录数据里这个顶层字段……
	Equals    string   // ……等于这个字符串
	Limit     int
}

// Data 是运行数据的存储。
type Data interface {
	// Records 返回连接的全部记录，按 ID 排序。
	Records(artifactID, conn string) ([]Record, error)
	// LastSeq 返回 artifact 最新事件的序号，没有事件时为 0。
	LastSeq(artifactID string) (int64, error)
	// EventsSince 返回 artifact 中序号大于 seq 的事件，按序号排序，最多 limit 条。
	EventsSince(artifactID string, seq int64, limit int) ([]Event, error)
	// EventsAfter 返回位置大于 pos 的事件（跨 artifact），按位置排序，最多 limit 条。
	EventsAfter(pos int64, limit int) ([]Event, error)
	// LastPos 返回最新事件的位置，没有事件时为 0。
	LastPos() (int64, error)
	// Find 按创建时间返回符合条件的记录。
	Find(f Filter) ([]Record, error)
	// ArtifactIDs 返回有运行数据的 artifact。
	ArtifactIDs() ([]string, error)
	// Update 在一个事务里对 artifact 执行 fn：fn 返回错误时不留下任何修改。同一 artifact 的 Update 依次执行。
	Update(ctx context.Context, artifactID string, fn func(DataTx) error) error
	// Purge 删除 artifact 的全部运行数据。
	Purge(artifactID string) error
}

// DataTx 是 Data.Update 中对一个 artifact 的读写。
type DataTx interface {
	// Get 和 GetByKey 不存在时返回 ErrNotFound。
	Get(conn string, id int64) (*Record, error)
	GetByKey(conn, key string) (*Record, error)
	// Count 返回连接里的记录数。
	Count(conn string) (int64, error)
	// Bytes 返回 artifact 全部记录数据的字节数。
	Bytes() (int64, error)
	// Insert 写入新记录并分配 rec.ID；rec.Key 非空时，同一连接里已有该 key 会失败。
	Insert(rec *Record) error
	// Save 用 rec.Data 和 rec.UpdatedAt 覆盖已有记录。
	Save(rec *Record) error
	Delete(conn string, id int64) error
	// Clear 删除连接里的全部记录，返回删除的条数。
	Clear(conn string) (int64, error)
	// Append 追加事件并分配 e.Seq 和 e.Pos。
	Append(e *Event) error
	// TrimEvents 删除序号不大于 seq 的事件。
	TrimEvents(seq int64) error
}
