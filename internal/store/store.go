// Package store 定义 cloud-artifact 的存储接口和领域类型，不含任何具体数据库的代码。
//
// 数据分两类，各自一个接口，可以放在不同的后端：
//
//   - Store：控制元数据（账号、Key、会话、artifact 与版本、参与者与邀请、设置、审计）。
//     量小、要求一致，多机时随集群复制到每台机器。
//   - Data：运行数据（连接里的记录和事件）。写得频繁，放在写节点本机，按独立的策略备份。
//
// 业务代码只依赖这里的接口。SQLite 实现在 store/sqlite；契约测试在 store/storetest，
// 新的实现跑通契约测试即可替换。
package store

import "errors"

var (
	// ErrNotFound 表示要找的对象不存在。
	ErrNotFound = errors.New("not found")
	// ErrConflict 表示写入与并发的修改冲突，可以重试。
	ErrConflict = errors.New("数据已被并发修改，请重试")
	// ErrInviteUsed 表示邀请已经用过（指定了名字的邀请只能用一次）或已作废。
	ErrInviteUsed = errors.New("邀请已失效")
)

// Store 是控制元数据的存储。
type Store interface {
	ArtifactStore
	UserStore
	KeyStore
	SessionStore
	ParticipantStore
	SettingStore
	AuditStore
}
