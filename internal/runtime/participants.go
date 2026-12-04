package runtime

import (
	"context"
	"strings"
	"unicode/utf8"

	"vps-artifact/internal/auth"
	"vps-artifact/internal/decl"
	"vps-artifact/internal/store"
)

// 参与者：成员（所有者邀请的账号）和访客（凭邀请链接加入，没有账号）。
// 每次变化都生成连接名为 "_" 的事件，打开着的页面据此刷新身份。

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
	err := r.Store.Tx(ctx, func(tx *store.Tx) error {
		if _, err := tx.Exec(`INSERT INTO rt_participants(artifact_id,pid,role,name,created_at) VALUES(?,?,?,?,?)
			ON CONFLICT(artifact_id,pid) DO UPDATE SET role=excluded.role`, p.ArtifactID, p.PID, p.Role, p.Name, p.CreatedAt); err != nil {
			return err
		}
		_, err := r.event(tx, art.ID, "_", "_", "join", map[string]any{"id": p.PID, "name": p.Name, "role": role}, map[string]any{}, by, "")
		return err
	})
	if err != nil {
		return nil, err
	}
	return p, nil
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
	var uid any
	if by.UserID != 0 {
		uid = by.UserID
	}
	_, err := r.Store.Exec(`INSERT INTO rt_invites(artifact_id,id,role,name,uses,created_by,created_at) VALUES(?,?,?,?,0,?,?)`,
		inv.ArtifactID, inv.ID, inv.Role, inv.Name, uid, inv.CreatedAt)
	if err != nil {
		return nil, err
	}
	return inv, nil
}

// RevokeInvite 作废邀请链接；已经加入的访客不受影响。
func (r *Runtime) RevokeInvite(ctx context.Context, art *store.Artifact, by Who, id string) error {
	if err := r.requireOwner(art, by); err != nil {
		return err
	}
	res, err := r.Store.Exec(`DELETE FROM rt_invites WHERE artifact_id=? AND id=?`, art.ID, id)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return errf(404, "no_invite", "没有邀请 %s", id)
	}
	return nil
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
	return r.Store.Tx(ctx, func(tx *store.Tx) error {
		if _, err := tx.Exec(`DELETE FROM rt_participants WHERE artifact_id=? AND pid=?`, art.ID, pid); err != nil {
			return err
		}
		_, err := r.event(tx, art.ID, "_", "_", "remove", map[string]any{"id": pid, "name": p.Name, "role": p.Role}, map[string]any{}, by, "")
		return err
	})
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
	return r.Store.Tx(ctx, func(tx *store.Tx) error {
		var th any
		if tokenHash != "" {
			th = tokenHash
		}
		if _, err := tx.Exec(`INSERT INTO rt_participants(artifact_id,pid,role,name,token_hash,invite,created_at) VALUES(?,?,?,?,?,?,?)
			ON CONFLICT(artifact_id,pid) DO NOTHING`, art.ID, w.PID, w.Role, w.Name, th, inv.ID, r.Now().Unix()); err != nil {
			return err
		}
		res, err := tx.Exec(`UPDATE rt_invites SET uses=uses+1 WHERE artifact_id=? AND id=? AND (name='' OR uses=0)`, art.ID, inv.ID)
		if err != nil {
			return err
		}
		if n, _ := res.RowsAffected(); n == 0 {
			return errf(410, "invite_used", "这个邀请链接已经失效，请所有者重新发一个")
		}
		_, err = r.event(tx, art.ID, "_", "_", "join", map[string]any{"id": w.PID, "name": w.Name, "role": w.Role}, map[string]any{}, w, "")
		return err
	})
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
