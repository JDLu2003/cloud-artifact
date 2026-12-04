package store

import "strconv"

// Participant 是 artifact 的成员或访客。PID 为 u:<用户 ID>（账号）或 g:<随机串>（访客）。
type Participant struct {
	ArtifactID string `json:"-"`
	PID        string `json:"id"`
	Role       string `json:"role"`
	Name       string `json:"name"`
	Invite     string `json:"invite,omitempty"` // 凭哪个邀请加入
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

// UserPID 是账号对应的参与者 ID。
func UserPID(userID int64) string { return "u:" + strconv.FormatInt(userID, 10) }

// ParticipantStore 管理 artifact 的参与者和邀请。它们决定谁能访问，属于控制元数据。
type ParticipantStore interface {
	Participants(artifactID string) ([]Participant, error)
	Participant(artifactID, pid string) (*Participant, error)
	// ParticipantByToken 按访客令牌的哈希查找。
	ParticipantByToken(artifactID, tokenHash string) (*Participant, error)
	IsParticipant(artifactID string, userID int64) bool
	// PutParticipant 添加参与者；已经存在时只更新角色。
	PutParticipant(p Participant) error
	// RemoveParticipant 不存在时返回 ErrNotFound。
	RemoveParticipant(artifactID, pid string) error

	Invites(artifactID string) ([]Invite, error)
	InviteByID(artifactID, id string) (*Invite, error)
	CreateInvite(inv Invite, createdBy int64) error
	// RevokeInvite 不存在时返回 ErrNotFound。已经加入的访客不受影响。
	RevokeInvite(artifactID, id string) error
	// JoinByInvite 凭邀请 p.Invite 加入：原子地记一次使用并添加参与者（已经是参与者时不变）。
	// tokenHash 是访客令牌的哈希，账号加入时为空。邀请已作废，或指定了名字的邀请已经用过时返回 ErrInviteUsed。
	JoinByInvite(p Participant, tokenHash string) error
}
