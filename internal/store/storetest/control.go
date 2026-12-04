// Package storetest 是 store 接口的契约测试。每个实现都要通过，换后端时用它验收：
//
//	func TestContract(t *testing.T) {
//		storetest.Control(t, func(t *testing.T) store.Store { return openEmpty(t) })
//		storetest.Data(t, func(t *testing.T) store.Data { return openEmptyData(t) })
//	}
//
// 测试只经过接口读写，不假设 ID 的具体取值，只检查接口注释里承诺的行为。
package storetest

import (
	"context"
	"errors"
	"testing"

	"vps-artifact/internal/store"
)

// Control 检查控制元数据的实现。open 每次返回一个空的存储。
func Control(t *testing.T, open func(t *testing.T) store.Store) {
	t.Run("users", func(t *testing.T) { testUsers(t, open(t)) })
	t.Run("keys_sessions", func(t *testing.T) { testKeysSessions(t, open(t)) })
	t.Run("settings_kv", func(t *testing.T) { testSettings(t, open(t)) })
	t.Run("artifacts", func(t *testing.T) { testArtifacts(t, open(t)) })
	t.Run("participants", func(t *testing.T) { testParticipants(t, open(t)) })
	t.Run("audit", func(t *testing.T) { testAudit(t, open(t)) })
}

func must(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

func wantErr(t *testing.T, err, want error, what string) {
	t.Helper()
	if !errors.Is(err, want) {
		t.Fatalf("%s：期望 %v，得到 %v", what, want, err)
	}
}

func newUser(t *testing.T, s store.Store, name string) *store.User {
	t.Helper()
	u, err := s.CreateUser(store.NewUser{Name: name, PasswordHash: "h", Role: "user"})
	must(t, err)
	return u
}

func testUsers(t *testing.T, s store.Store) {
	a, err := s.CreateUser(store.NewUser{Name: "alice", DisplayName: "爱丽丝", PasswordHash: "h1", Role: "admin"})
	must(t, err)
	if a.ID == 0 || a.Name != "alice" || a.DisplayName != "爱丽丝" || !a.IsAdmin() {
		t.Fatalf("CreateUser 返回 %+v", a)
	}
	if _, err := s.CreateUser(store.NewUser{Name: "alice"}); err == nil {
		t.Fatal("重名用户应当失败")
	}
	b := newUser(t, s, "bob")
	if u, err := s.UserByName("bob"); err != nil || u.ID != b.ID {
		t.Fatalf("UserByName: %+v %v", u, err)
	}
	_, err = s.UserByID(b.ID + a.ID + 100)
	wantErr(t, err, store.ErrNotFound, "不存在的用户")
	if n, _ := s.CountUsers(); n != 2 {
		t.Fatalf("CountUsers = %d", n)
	}
	if n, _ := s.CountAdmins(); n != 1 {
		t.Fatalf("CountAdmins = %d", n)
	}
	note, quota := "备注", int64(5)
	must(t, s.UpdateUser(b.ID, store.UserPatch{Note: &note, QuotaArtifacts: &quota}))
	u, _ := s.UserByID(b.ID)
	if u.Note != note || u.QuotaArtifacts == nil || *u.QuotaArtifacts != 5 || u.Quota(store.DefaultSettings()).Artifacts != 5 {
		t.Fatalf("UpdateUser 未生效：%+v", u)
	}
	must(t, s.UpdateUser(b.ID, store.UserPatch{ClearQuotas: []string{"quota_artifacts"}}))
	if u, _ := s.UserByID(b.ID); u.QuotaArtifacts != nil {
		t.Fatal("ClearQuotas 未恢复默认值")
	}
	rows, err := s.ListUsers()
	must(t, err)
	if len(rows) != 2 {
		t.Fatalf("ListUsers = %d 行", len(rows))
	}
	must(t, s.CreateSession("sess-b", b.ID, 1<<40, "", ""))
	must(t, s.SetPassword(b.ID, "h2"))
	if u, _ := s.UserByID(b.ID); u.PasswordHash != "h2" {
		t.Fatal("SetPassword 未生效")
	}
	_, err = s.SessionByHash("sess-b")
	wantErr(t, err, store.ErrNotFound, "改密码后的旧会话")
	must(t, s.DeleteUser(b.ID))
	_, err = s.UserByName("bob")
	wantErr(t, err, store.ErrNotFound, "删除后的用户")
}

func testKeysSessions(t *testing.T, s store.Store) {
	u := newUser(t, s, "alice")
	k, err := s.CreateKey(u.ID, "笔记本", "art_abcd", "hash-1", nil)
	must(t, err)
	if !k.Active(1) {
		t.Fatal("新 Key 应当有效")
	}
	if got, err := s.KeyByHash("hash-1"); err != nil || got.ID != k.ID || got.UserID != u.ID {
		t.Fatalf("KeyByHash: %+v %v", got, err)
	}
	_, err = s.KeyByHash("nope")
	wantErr(t, err, store.ErrNotFound, "不存在的 Key")
	if n := s.CountActiveKeys(); n != 1 {
		t.Fatalf("CountActiveKeys = %d", n)
	}
	s.TouchKey(k.ID, "10.0.0.1") // 可以延迟写入，这里只要求不出错
	must(t, s.RevokeKey(k.ID))
	if got, _ := s.KeyByID(k.ID); got.Active(1) {
		t.Fatal("吊销后仍然有效")
	}
	if keys, _ := s.ListKeys(u.ID); len(keys) != 1 {
		t.Fatalf("ListKeys = %d", len(keys))
	}

	must(t, s.CreateSession("s1", u.ID, 1<<40, "10.0.0.1", "ua"))
	must(t, s.CreateSession("s2", u.ID, 1<<40, "10.0.0.1", "ua"))
	if ss, err := s.SessionByHash("s1"); err != nil || ss.UserID != u.ID {
		t.Fatalf("SessionByHash: %+v %v", ss, err)
	}
	must(t, s.DeleteSession("s1"))
	_, err = s.SessionByHash("s1")
	wantErr(t, err, store.ErrNotFound, "删除后的会话")
	must(t, s.DeleteUserSessions(u.ID))
	_, err = s.SessionByHash("s2")
	wantErr(t, err, store.ErrNotFound, "DeleteUserSessions 之后")
	must(t, s.CreateSession("old", u.ID, 1, "", ""))
	s.PurgeExpiredSessions()
	_, err = s.SessionByHash("old")
	wantErr(t, err, store.ErrNotFound, "过期会话")

	if ok, err := s.UseNonce("n1", 1<<40); err != nil || !ok {
		t.Fatalf("第一次 UseNonce = %v %v", ok, err)
	}
	if ok, err := s.UseNonce("n1", 1<<40); err != nil || ok {
		t.Fatalf("重复 UseNonce = %v %v", ok, err)
	}
	if ok, _ := s.UseNonce("n2", 1); !ok {
		t.Fatal("新编号应可用")
	}
	s.PurgeExpiredSessions()
	if ok, _ := s.UseNonce("n2", 1<<40); !ok {
		t.Fatal("过期编号清理后应可再次记录")
	}
	if ok, _ := s.UseNonce("n1", 1<<40); ok {
		t.Fatal("未过期的编号不应被清理")
	}
}

func testSettings(t *testing.T, s store.Store) {
	if got := s.Settings(); got.DefaultVisibility != store.DefaultSettings().DefaultVisibility {
		t.Fatalf("初始设置不是默认值：%+v", got)
	}
	st := s.Settings()
	st.MaxVersions, st.CDNAllowlist = 7, []string{"https://example.com"}
	must(t, s.SaveSettings(st))
	if got := s.Settings(); got.MaxVersions != 7 || len(got.CDNAllowlist) != 1 {
		t.Fatalf("SaveSettings 未生效：%+v", got)
	}
	st.QuotaFiles = 0
	if err := s.SaveSettings(st); err == nil {
		t.Fatal("非法设置应当被拒绝")
	}
	_, err := s.GetKV("missing")
	wantErr(t, err, store.ErrNotFound, "不存在的键")
	must(t, s.SetKV("k", "v1"))
	must(t, s.SetKV("k", "v2"))
	if v, _ := s.GetKV("k"); v != "v2" {
		t.Fatalf("GetKV = %q", v)
	}
}

// publish 提交一个版本，files 为路径到 sha 的映射。
func publish(t *testing.T, s store.Store, owner int64, id string, prev int, title, body string, files map[string]string) error {
	t.Helper()
	a := store.Artifact{ID: id, OwnerID: owner, Title: title, Kind: "html", Entry: "index.html", Visibility: "unlisted",
		CreatedAt: 100, UpdatedAt: int64(100 + prev)}
	var vf []store.VersionFile
	var total int64
	for p, sha := range files {
		vf = append(vf, store.VersionFile{Path: p, SHA256: sha, Size: 10, Mime: "text/html"})
		total += 10
	}
	a.SizeBytes = total
	return s.CommitVersion(context.Background(), store.NewVersion{Artifact: a, Create: prev == 0, Prev: prev,
		Version: store.Version{ArtifactID: id, Number: prev + 1, Message: "v", Source: "publish", Entry: "index.html",
			TotalSize: total, FileCount: len(vf), CreatedAt: int64(100 + prev)},
		Files: vf, SearchText: body, KeepVersions: 3})
}

func testArtifacts(t *testing.T, s store.Store) {
	u := newUser(t, s, "alice")
	other := newUser(t, s, "bob")
	must(t, publish(t, s, u.ID, "A1", 0, "部署手册", "滚动发布的步骤", map[string]string{"index.html": "sha1"}))
	a, err := s.ArtifactByID("A1")
	must(t, err)
	if a.OwnerID != u.ID || a.OwnerName != "alice" || a.CurrentVersion != 1 || a.Title != "部署手册" || a.SizeBytes != 10 {
		t.Fatalf("新建后 %+v", a)
	}
	if !s.ArtifactExists("A1") || s.ArtifactExists("A9") {
		t.Fatal("ArtifactExists 不对")
	}
	_, err = s.ArtifactByID("A9")
	wantErr(t, err, store.ErrNotFound, "不存在的 artifact")
	// 同一个 Prev 再提交一次：冲突，且不留下任何修改
	must(t, publish(t, s, u.ID, "A1", 1, "部署手册 v2", "", map[string]string{"index.html": "sha2", "a.css": "sha3"}))
	err = publish(t, s, u.ID, "A1", 1, "冲突", "", map[string]string{"index.html": "sha9"})
	wantErr(t, err, store.ErrConflict, "过期的 Prev")
	a, _ = s.ArtifactByID("A1")
	if a.CurrentVersion != 2 || a.Title != "部署手册 v2" {
		t.Fatalf("冲突后被改动：%+v", a)
	}
	for prev := 2; prev < 5; prev++ {
		must(t, publish(t, s, u.ID, "A1", prev, "部署手册", "", map[string]string{"index.html": "sha2"}))
	}
	vs, err := s.Versions("A1")
	must(t, err)
	if len(vs) != 3 || vs[0].Number != 5 || vs[2].Number != 3 {
		t.Fatalf("KeepVersions=3 后的版本：%+v", vs)
	}
	_, err = s.VersionByNumber("A1", 1)
	wantErr(t, err, store.ErrNotFound, "清理掉的版本")
	if v, err := s.VersionByNumber("A1", 5); err != nil || v.Number != 5 || v.Source != "publish" {
		t.Fatalf("VersionByNumber: %+v %v", v, err)
	}
	if fs, _ := s.VersionFiles("A1", 5); len(fs) != 1 || fs[0].SHA256 != "sha2" {
		t.Fatalf("VersionFiles: %+v", fs)
	}
	_, err = s.VersionFile("A1", 5, "missing.css")
	wantErr(t, err, store.ErrNotFound, "不存在的文件")
	live, err := s.LiveFileKeys()
	must(t, err)
	if len(live) != 3 {
		t.Fatalf("LiveFileKeys = %v", live)
	}
	if n, _ := s.UserStorage(u.ID); n != 10 {
		t.Fatalf("UserStorage = %d（同一内容只算一次）", n)
	}
	if set, _ := s.UserBlobSet(u.ID); !set["sha2"] || len(set) != 1 {
		t.Fatalf("UserBlobSet = %v", set)
	}
	un, err := s.UnreferencedBlobs()
	must(t, err)
	if len(un) != 2 {
		t.Fatalf("UnreferencedBlobs = %+v（sha1、sha3 已无版本引用）", un)
	}
	must(t, s.DeleteBlobRow(un[0].SHA256))

	must(t, publish(t, s, other.ID, "B1", 0, "周报", "本周没有事故", map[string]string{"index.html": "sha5"}))
	if n := s.CountArtifacts(u.ID); n != 1 {
		t.Fatalf("CountArtifacts = %d", n)
	}
	res, err := s.ListArtifacts(store.ListQuery{Query: "没有事故"})
	must(t, err)
	if res.Total != 1 || res.Items[0].ID != "B1" {
		t.Fatalf("按当前版本的正文检索：%+v", res)
	}
	if res, _ := s.ListArtifacts(store.ListQuery{Query: "滚动发布"}); res.Total != 0 {
		t.Fatal("检索应当只针对当前版本的正文")
	}
	res, _ = s.ListArtifacts(store.ListQuery{OwnerID: other.ID})
	if res.Total != 1 || res.Items[0].ID != "B1" {
		t.Fatalf("按所有者：%+v", res)
	}
	title, vis := "运维手册", "private"
	must(t, s.UpdateMeta("A1", &title, nil, &vis, nil))
	if a, _ := s.ArtifactByID("A1"); a.Title != title || a.Visibility != vis {
		t.Fatalf("UpdateMeta：%+v", a)
	}
	if res, _ := s.ListArtifacts(store.ListQuery{Query: "运维"}); res.Total != 1 {
		t.Fatal("改标题后检索不到")
	}
	s.IncViews("A1") // 可以延迟写入

	must(t, s.SoftDelete("A1"))
	if a, _ := s.ArtifactByID("A1"); a.DeletedAt == nil {
		t.Fatal("SoftDelete 未生效")
	}
	if res, _ := s.ListArtifacts(store.ListQuery{Deleted: true}); res.Total != 1 {
		t.Fatal("回收站里没有")
	}
	if len(s.ExpiredTrash(0)) != 0 {
		t.Fatal("ExpiredTrash(0) 应当为空")
	}
	must(t, s.Undelete("A1"))
	if ids := s.ArtifactIDsByOwner(u.ID); len(ids) != 1 || ids[0] != "A1" {
		t.Fatalf("ArtifactIDsByOwner = %v", ids)
	}
	must(t, s.PutParticipant(store.Participant{ArtifactID: "A1", PID: store.UserPID(other.ID), Role: "member", Name: "bob", CreatedAt: 1}))
	must(t, s.Purge("A1"))
	if s.ArtifactExists("A1") || s.IsParticipant("A1", other.ID) {
		t.Fatal("Purge 后仍有 artifact 或参与者")
	}
	if _, err := s.Versions("A1"); err != nil {
		t.Fatal(err)
	}
	if ids, _ := s.AllArtifactIDs(); len(ids) != 1 || ids[0] != "B1" {
		t.Fatalf("AllArtifactIDs = %v", ids)
	}
	if c := s.Counts(); c.Artifacts != 1 || c.Users != 2 {
		t.Fatalf("Counts = %+v", c)
	}
	if days := s.PublishesPerDay(7, 0); len(days) != 7 {
		t.Fatalf("PublishesPerDay 长度 %d", len(days))
	}
	if rv := s.RecentVersions(other.ID, 10); len(rv) != 1 || rv[0].ArtifactID != "B1" {
		t.Fatalf("RecentVersions = %+v", rv)
	}
}

func testParticipants(t *testing.T, s store.Store) {
	u := newUser(t, s, "lin")
	bob := newUser(t, s, "bob")
	must(t, publish(t, s, u.ID, "A1", 0, "报名", "", map[string]string{"index.html": "sha1"}))
	p := store.Participant{ArtifactID: "A1", PID: store.UserPID(bob.ID), Role: "guest", Name: "bob", CreatedAt: 1}
	must(t, s.PutParticipant(p))
	p.Role = "member"
	must(t, s.PutParticipant(p))
	got, err := s.Participant("A1", p.PID)
	must(t, err)
	if got.Role != "member" || got.Name != "bob" || !s.IsParticipant("A1", bob.ID) || s.IsParticipant("A1", u.ID) {
		t.Fatalf("PutParticipant 应当只更新角色：%+v", got)
	}

	must(t, s.CreateInvite(store.Invite{ArtifactID: "A1", ID: "open", Role: "guest", CreatedAt: 2}, u.ID))
	must(t, s.CreateInvite(store.Invite{ArtifactID: "A1", ID: "once", Role: "guest", Name: "小王", CreatedAt: 3}, 0))
	if invs, _ := s.Invites("A1"); len(invs) != 2 {
		t.Fatalf("Invites = %+v", invs)
	}
	must(t, s.JoinByInvite(store.Participant{ArtifactID: "A1", PID: "g:1", Role: "guest", Name: "甲", Invite: "open", CreatedAt: 4}, "tok-1"))
	must(t, s.JoinByInvite(store.Participant{ArtifactID: "A1", PID: "g:2", Role: "guest", Name: "乙", Invite: "open", CreatedAt: 5}, "tok-2"))
	if inv, _ := s.InviteByID("A1", "open"); inv.Uses != 2 {
		t.Fatalf("不限人数的邀请 Uses = %d", inv.Uses)
	}
	if g, err := s.ParticipantByToken("A1", "tok-2"); err != nil || g.Name != "乙" || g.Invite != "open" {
		t.Fatalf("ParticipantByToken: %+v %v", g, err)
	}
	must(t, s.JoinByInvite(store.Participant{ArtifactID: "A1", PID: "g:3", Role: "guest", Name: "小王", Invite: "once", CreatedAt: 6}, "tok-3"))
	err = s.JoinByInvite(store.Participant{ArtifactID: "A1", PID: "g:4", Role: "guest", Name: "小王", Invite: "once", CreatedAt: 7}, "tok-4")
	wantErr(t, err, store.ErrInviteUsed, "指定名字的邀请第二次使用")
	_, err = s.ParticipantByToken("A1", "tok-4")
	wantErr(t, err, store.ErrNotFound, "失败的加入不应留下参与者")
	err = s.JoinByInvite(store.Participant{ArtifactID: "A1", PID: "g:5", Role: "guest", Name: "丙", Invite: "nope", CreatedAt: 8}, "tok-5")
	wantErr(t, err, store.ErrInviteUsed, "不存在的邀请")

	must(t, s.RevokeInvite("A1", "open"))
	wantErr(t, s.RevokeInvite("A1", "open"), store.ErrNotFound, "重复作废")
	if _, err := s.ParticipantByToken("A1", "tok-1"); err != nil {
		t.Fatal("作废邀请不影响已加入的访客")
	}
	must(t, s.RemoveParticipant("A1", "g:1"))
	wantErr(t, s.RemoveParticipant("A1", "g:1"), store.ErrNotFound, "重复移除")
	ps, _ := s.Participants("A1")
	if len(ps) != 3 {
		t.Fatalf("Participants = %+v", ps)
	}
}

func testAudit(t *testing.T, s store.Store) {
	u := newUser(t, s, "alice")
	for _, act := range []string{"user.login", "artifact.create", "artifact.publish"} {
		s.Audit(&u.ID, nil, "10.0.0.1", act, "A1", "")
	}
	es, total, err := s.ListAudit(store.AuditQuery{Limit: 10})
	must(t, err)
	if total != 3 || len(es) != 3 || es[0].Action != "artifact.publish" || es[0].UserName != "alice" {
		t.Fatalf("ListAudit 应当从新到旧：%d %+v", total, es)
	}
	if es, _, _ := s.ListAudit(store.AuditQuery{Action: "user.login", Limit: 10}); len(es) != 1 {
		t.Fatalf("按动作过滤：%+v", es)
	}
	s.TrimAudit(1)
	if _, total, _ := s.ListAudit(store.AuditQuery{Limit: 10}); total != 1 {
		t.Fatalf("TrimAudit(1) 后还有 %d 条", total)
	}
}
