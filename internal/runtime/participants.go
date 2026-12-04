package runtime

import (
	"context"
	"errors"
	"strings"
	"unicode/utf8"

	"vps-artifact/internal/auth"
	"vps-artifact/internal/decl"
	"vps-artifact/internal/store"
)

// 参与者：成员（所有者邀请的账号）和访客（凭邀请链接加入，没有账号）。
// 参与者和邀请存在控制元数据里；每次变化再往运行数据追加一个连接名为 "_" 的事件，打开着的页面据此刷新身份。

func (r *Runtime) requireOwner(art *store.Artifact, by Who) error {
	if by.Role != decl.Owner {
		return errf(403, "forbidden", "只有所有者可以管理参与者")
	}
	if art.DeletedAt != nil {
		return errf(410, "deleted", "artifact %s 在回收站里", art.ID)
	}
	return nil
}

func validRole(role string) bool { return role == decl.Member || role == decl.Guest }

// AddUser 把账号加为成员或访客；已经是参与者时更新角色。
func (r *Runtime) AddUser(ctx context.Context, art *store.Artifact, by Who, u *store.User, role string) (*store.Participant, error) {
	if err := r.requireOwner(art, by); err != nil {
		return nil, err
	}
	if !validRole(role) {
		return nil, errf(400, "bad_role", "角色只能是 member 或 guest")
	}
	if u.ID == art.OwnerID {
		return nil, errf(400, "is_owner", "%s 是所有者", u.Name)
	}
	name := u.DisplayName
	if name == "" {
		name = u.Name
	}
	p := &store.Participant{ArtifactID: art.ID, PID: store.UserPID(u.ID), Role: role, Name: name, CreatedAt: r.Now().Unix()}
	if err := r.Store.PutParticipant(*p); err != nil {
		return nil, err
	}
	return p, r.changed(ctx, art.ID, "join", p.PID, p.Name, role, by)
}

// CreateInvite 生成访客邀请链接。name 非空时链接只能用一次，加入者就叫这个名字；
// 为空时可多人使用，每人加入时填写自己的名字。
func (r *Runtime) CreateInvite(ctx context.Context, art *store.Artifact, by Who, name string) (*store.Invite, error) {
	if err := r.requireOwner(art, by); err != nil {
		return nil, err
	}
	name = strings.TrimSpace(name)
	if err := checkName(name, true); err != nil {
		return nil, err
	}
	inv := &store.Invite{ArtifactID: art.ID, ID: auth.RandomString(8), Role: decl.Guest, Name: name, CreatedAt: r.Now().Unix()}
	if err := r.Store.CreateInvite(*inv, by.UserID); err != nil {
		return nil, err
	}
	return inv, nil
}

// RevokeInvite 作废邀请链接；已经加入的访客不受影响。
func (r *Runtime) RevokeInvite(ctx context.Context, art *store.Artifact, by Who, id string) error {
	if err := r.requireOwner(art, by); err != nil {
		return err
	}
	err := r.Store.RevokeInvite(art.ID, id)
	if errors.Is(err, store.ErrNotFound) {
		return errf(404, "no_invite", "没有邀请 %s", id)
	}
	return err
}

// Remove 移除参与者。访客的令牌随之失效。
func (r *Runtime) Remove(ctx context.Context, art *store.Artifact, by Who, pid string) error {
	if err := r.requireOwner(art, by); err != nil {
		return err
	}
	p, err := r.Store.Participant(art.ID, pid)
	if err != nil {
		return errf(404, "no_participant", "没有参与者 %s", pid)
	}
	err = r.Store.RemoveParticipant(art.ID, pid)
	if errors.Is(err, store.ErrNotFound) {
		return errf(404, "no_participant", "没有参与者 %s", pid)
	}
	if err != nil {
		return err
	}
	return r.changed(ctx, art.ID, "remove", pid, p.Name, p.Role, by)
}

// Join 用邀请加入。u 非空时以账号加入；否则创建访客，返回访客令牌（写进 cookie）。
func (r *Runtime) Join(ctx context.Context, art *store.Artifact, inv *store.Invite, u *store.User, name string) (Who, string, error) {
	if art.DeletedAt != nil {
		return Who{}, "", errf(410, "deleted", "artifact %s 在回收站里", art.ID)
	}
	if inv.Name != "" && inv.Uses > 0 {
		return Who{}, "", errf(410, "invite_used", "这个邀请链接已经用过了，请所有者重新发一个")
	}
	if u != nil {
		w := r.UserWho(art, u, "page")
		if w.PID != "" && w.Role != decl.Reader {
			return w, "", nil // 已经是所有者或参与者
		}
		pname := u.DisplayName
		if pname == "" {
			pname = u.Name
		}
		w = Who{PID: store.UserPID(u.ID), Name: pname, Role: inv.Role, Via: "page", UserID: u.ID}
		return w, "", r.join(ctx, art, inv, w, "")
	}
	if inv.Name != "" {
		name = inv.Name
	}
	name = strings.TrimSpace(name)
	if name == "" {
		return Who{}, "", errf(400, "need_name", "请填写你的名字")
	}
	if err := checkName(name, false); err != nil {
		return Who{}, "", err
	}
	tok := auth.RandomString(32)
	w := Who{PID: "g:" + auth.RandomString(10), Name: name, Role: inv.Role, Via: "page"}
	return w, tok, r.join(ctx, art, inv, w, auth.HashToken(tok))
}

func (r *Runtime) join(ctx context.Context, art *store.Artifact, inv *store.Invite, w Who, tokenHash string) error {
	p := store.Participant{ArtifactID: art.ID, PID: w.PID, Role: w.Role, Name: w.Name, Invite: inv.ID, CreatedAt: r.Now().Unix()}
	err := r.Store.JoinByInvite(p, tokenHash)
	if errors.Is(err, store.ErrInviteUsed) {
		return errf(410, "invite_used", "这个邀请链接已经失效，请所有者重新发一个")
	}
	if err != nil {
		return err
	}
	return r.changed(ctx, art.ID, "join", w.PID, w.Name, w.Role, w)
}

// changed 记录参与者的变化并通知订阅者。
func (r *Runtime) changed(ctx context.Context, artifactID, action, pid, name, role string, by Who) error {
	err := r.Data.Update(ctx, artifactID, func(tx store.DataTx) error {
		_, err := r.event(tx, "_", "_", action, map[string]any{"id": pid, "name": name, "role": role}, map[string]any{}, by, "")
		return err
	})
	if err == nil {
		r.Hub.Changed()
	}
	return err
}

func checkName(name string, allowEmpty bool) error {
	if name == "" && allowEmpty {
		return nil
	}
	if n := utf8.RuneCountInString(name); n < 1 || n > 24 || strings.ContainsAny(name, "\x00\n\r\t<>") {
		return errf(400, "bad_name", "名字要 1 到 24 个字，不含换行和尖括号")
	}
	return nil
}
