package runtime

import (
	"context"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"vps-artifact/internal/blob"
	"vps-artifact/internal/decl"
	"vps-artifact/internal/store"
)

type fixture struct {
	rt    *Runtime
	art   *store.Artifact
	owner *store.User
	alice *store.User
}

// newFixture 建一个带声明文件的 artifact（直接写库，绕开发布流程）。
func newFixture(t *testing.T, declaration string) *fixture {
	t.Helper()
	dir := t.TempDir()
	st, err := store.Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { st.Close() })
	bl, _ := blob.New(filepath.Join(dir, "blobs"))
	bl.SetLocator(st.BlobLocation)
	owner, _ := st.CreateUser(store.NewUser{Name: "lin", DisplayName: "林"})
	alice, _ := st.CreateUser(store.NewUser{Name: "alice"})
	art := &store.Artifact{ID: "A1", OwnerID: owner.ID, Title: "t", Kind: "html", Entry: "index.html", Visibility: "unlisted", CreatedAt: 1, UpdatedAt: 1}
	sha := blob.Sum([]byte(declaration))
	if err := bl.PutAt(blob.Loc{ArtifactID: "A1", Version: 1, Path: decl.File}, []byte(declaration)); err != nil {
		t.Fatal(err)
	}
	err = st.Tx(context.Background(), func(tx *store.Tx) error {
		if err := store.InsertArtifact(tx, art); err != nil {
			return err
		}
		return store.InsertVersion(tx, &store.Version{ArtifactID: "A1", Number: 1, Entry: "index.html", CreatedAt: 1},
			[]store.VersionFile{{Path: decl.File, SHA256: sha, Size: int64(len(declaration)), Mime: "application/json"}})
	})
	if err != nil {
		t.Fatal(err)
	}
	st.Exec(`UPDATE artifacts SET current_version=1 WHERE id='A1'`)
	art, _ = st.ArtifactByID("A1")
	r := New(st, bl)
	st.OnApply(r.Hub.Changed)
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	r.Hub.Start(ctx)
	return &fixture{rt: r, art: art, owner: owner, alice: alice}
}

func (f *fixture) do(t *testing.T, w Who, conn, action string, args map[string]any) (*Result, error) {
	t.Helper()
	return f.rt.Do(context.Background(), f.art, w, conn, action, args, "")
}

func mustErr(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("got %v, want error containing %q", err, want)
	}
}

func TestStoreActionsAndRoles(t *testing.T) {
	f := newFixture(t, `{"connections":{"tasks":"store","wall":{"use":"store","do":{"add":"guest","update":"author","remove":"author"}}}}`)
	ctx := context.Background()
	owner := f.rt.UserWho(f.art, f.owner, "page")
	if owner.Role != decl.Owner {
		t.Fatalf("owner role %q", owner.Role)
	}
	reader := f.rt.UserWho(f.art, f.alice, "page")
	if reader.Role != decl.Reader || reader.PID != "" {
		t.Fatalf("alice should be a reader before joining: %+v", reader)
	}
	_, err := f.do(t, reader, "tasks", "add", map[string]any{"title": "x"})
	mustErr(t, err, "还没有加入")

	res, err := f.do(t, owner, "tasks", "add", map[string]any{"title": "校对", "done": false})
	if err != nil {
		t.Fatal(err)
	}
	item := res.Result["item"].(map[string]any)
	if item["id"].(int64) != 1 || res.Seq != 1 || item["title"] != "校对" {
		t.Fatalf("add result %+v", res)
	}
	_, err = f.do(t, owner, "tasks", "update", map[string]any{"id": float64(1), "done": true})
	if err != nil {
		t.Fatal(err)
	}
	_, err = f.do(t, owner, "tasks", "ad", map[string]any{})
	mustErr(t, err, "最接近的是 add")
	_, err = f.do(t, owner, "tasks", "add", map[string]any{"_by": "x"})
	mustErr(t, err, "由 cloud-artifact 维护")
	_, err = f.do(t, owner, "taks", "add", map[string]any{})
	mustErr(t, err, "最接近的是 tasks")

	// 访客：凭邀请加入，只能改自己的记录
	inv, err := f.rt.CreateInvite(ctx, f.art, owner, "")
	if err != nil {
		t.Fatal(err)
	}
	guest, tok, err := f.rt.Join(ctx, f.art, inv, nil, "小王")
	if err != nil || tok == "" || guest.Role != decl.Guest {
		t.Fatalf("join: %+v %v", guest, err)
	}
	if _, err := f.do(t, guest, "tasks", "add", map[string]any{"title": "x"}); err == nil {
		t.Fatal("guest should not add to tasks (member by default)")
	}
	r1, err := f.do(t, guest, "wall", "add", map[string]any{"text": "访客留言"})
	if err != nil {
		t.Fatal(err)
	}
	r2, _ := f.do(t, owner, "wall", "add", map[string]any{"text": "所有者留言"})
	id1 := r1.Result["item"].(map[string]any)["id"].(int64)
	id2 := r2.Result["item"].(map[string]any)["id"].(int64)
	if _, err := f.do(t, guest, "wall", "update", map[string]any{"id": float64(id1), "text": "改过"}); err != nil {
		t.Fatal(err)
	}
	_, err = f.do(t, guest, "wall", "remove", map[string]any{"id": float64(id2)})
	mustErr(t, err, "只有这条记录的创建者")
	if _, err := f.do(t, owner, "wall", "remove", map[string]any{"id": float64(id1)}); err != nil {
		t.Fatal(err)
	}

	st, err := f.rt.State(f.art, guest, "wall")
	if err != nil {
		t.Fatal(err)
	}
	if items := st["items"].([]map[string]any); len(items) != 1 || items[0]["text"] != "所有者留言" {
		t.Fatalf("wall state %+v", st)
	}

	// 事件按序号续读
	evs, _ := f.rt.Store.EventsSince(f.art.ID, 0, 100)
	if len(evs) < 6 || evs[0].Seq != 1 || evs[len(evs)-1].Seq != int64(len(evs)) {
		t.Fatalf("events %d", len(evs))
	}
}

func TestSetMineAndLimits(t *testing.T) {
	f := newFixture(t, `{"connections":{"votes":{"use":"store","do":{"set":"guest"},"limit":2}}}`)
	ctx := context.Background()
	owner := f.rt.UserWho(f.art, f.owner, "page")
	if _, err := f.rt.AddUser(ctx, f.art, owner, f.alice, decl.Member); err != nil {
		t.Fatal(err)
	}
	alice := f.rt.UserWho(f.art, f.alice, "page")
	if alice.Role != decl.Member {
		t.Fatalf("alice role %q", alice.Role)
	}
	for i := 0; i < 2; i++ {
		if _, err := f.do(t, alice, "votes", "set", map[string]any{"key": "me", "choice": "B"}); err != nil {
			t.Fatal(err)
		}
	}
	st, _ := f.rt.State(f.art, alice, "votes")
	items := st["items"].([]map[string]any)
	if len(items) != 1 || items[0]["_key"] != alice.PID {
		t.Fatalf("set me should upsert one record: %+v", items)
	}
	f.do(t, owner, "votes", "set", map[string]any{"key": "me", "choice": "A"})
	_, err := f.do(t, owner, "votes", "add", map[string]any{"x": 1})
	mustErr(t, err, "达到上限")
}

func TestInboxAndHub(t *testing.T) {
	f := newFixture(t, `{"connections":{"notes":"store","inbox":"inbox"}}`)
	owner := f.rt.UserWho(f.art, f.owner, "page")
	sub := f.rt.Hub.Subscribe(f.art.ID)
	defer f.rt.Hub.Unsubscribe(sub)
	if _, err := f.do(t, owner, "inbox", "deliver", map[string]any{"text": "按意见修改"}); err != nil {
		t.Fatal(err)
	}
	select {
	case e := <-sub.C:
		if e.Conn != "inbox" || e.Action != "deliver" || e.Seq != 1 {
			t.Fatalf("event %+v", e)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("no event pushed")
	}
	items, err := f.rt.Store.OpenInbox(f.owner.ID, 10)
	if err != nil || len(items) != 1 {
		t.Fatalf("open inbox %v %v", items, err)
	}
	agent := f.rt.UserWho(f.art, f.owner, "agent")
	if _, err := f.do(t, agent, "inbox", "done", map[string]any{"id": float64(1), "reply": "已改"}); err != nil {
		t.Fatal(err)
	}
	if items, _ := f.rt.Store.OpenInbox(f.owner.ID, 10); len(items) != 0 {
		t.Fatal("item should be done")
	}
	// 读者读不到收件箱
	anon := AnonWho(f.art, "page")
	_, err = f.rt.State(f.art, anon, "inbox")
	mustErr(t, err, "需要所有者")
}

func TestPrivateArtifact(t *testing.T) {
	f := newFixture(t, `{"connections":{"tasks":"store"}}`)
	f.rt.Store.Exec(`UPDATE artifacts SET visibility='private' WHERE id='A1'`)
	f.art, _ = f.rt.Store.ArtifactByID("A1")
	if CanView(AnonWho(f.art, "page")) || CanView(f.rt.UserWho(f.art, f.alice, "page")) {
		t.Fatal("private artifact visible to outsiders")
	}
	owner := f.rt.UserWho(f.art, f.owner, "page")
	f.rt.AddUser(context.Background(), f.art, owner, f.alice, decl.Guest)
	if w := f.rt.UserWho(f.art, f.alice, "page"); w.Role != decl.Guest {
		t.Fatalf("participant should see private artifact: %+v", w)
	}
}
