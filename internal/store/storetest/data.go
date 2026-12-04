package storetest

import (
	"context"
	"encoding/json"
	"errors"
	"sync"
	"testing"

	"vps-artifact/internal/store"
)

// Data 检查运行数据的实现。open 每次返回一个空的存储。
func Data(t *testing.T, open func(t *testing.T) store.Data) {
	t.Run("records", func(t *testing.T) { testRecords(t, open(t)) })
	t.Run("events", func(t *testing.T) { testEvents(t, open(t)) })
	t.Run("rollback", func(t *testing.T) { testRollback(t, open(t)) })
	t.Run("find_purge", func(t *testing.T) { testFindPurge(t, open(t)) })
	t.Run("serial", func(t *testing.T) { testSerial(t, open(t)) })
}

func update(t *testing.T, d store.Data, aid string, fn func(tx store.DataTx) error) {
	t.Helper()
	must(t, d.Update(context.Background(), aid, fn))
}

func rec(conn, data string) *store.Record {
	return &store.Record{Conn: conn, Kind: "store", Data: json.RawMessage(data), ByID: "u:1", ByName: "林", CreatedAt: 1, UpdatedAt: 1}
}

func testRecords(t *testing.T, d store.Data) {
	var first, second *store.Record
	update(t, d, "A1", func(tx store.DataTx) error {
		first, second = rec("tasks", `{"title":"校对"}`), rec("tasks", `{"title":"排版"}`)
		must(t, tx.Insert(first))
		must(t, tx.Insert(second))
		return nil
	})
	if first.ID == 0 || second.ID <= first.ID || first.ArtifactID != "A1" {
		t.Fatalf("Insert 应当分配递增的 ID：%d %d %q", first.ID, second.ID, first.ArtifactID)
	}
	// 删除最大的一条后再插入，ID 不复用
	var third *store.Record
	update(t, d, "A1", func(tx store.DataTx) error {
		must(t, tx.Delete("tasks", second.ID))
		third = rec("tasks", `{"title":"发布"}`)
		return tx.Insert(third)
	})
	if third.ID <= second.ID {
		t.Fatalf("删除后 ID 被复用：%d <= %d", third.ID, second.ID)
	}
	// 按 key 写入，同一连接里 key 唯一
	key := "u:1"
	update(t, d, "A1", func(tx store.DataTx) error {
		r := rec("votes", `{"choice":"A"}`)
		r.Key = &key
		return tx.Insert(r)
	})
	err := d.Update(context.Background(), "A1", func(tx store.DataTx) error {
		r := rec("votes", `{"choice":"B"}`)
		r.Key = &key
		return tx.Insert(r)
	})
	if err == nil {
		t.Fatal("重复的 key 应当失败")
	}
	update(t, d, "A1", func(tx store.DataTx) error {
		r, err := tx.GetByKey("votes", key)
		must(t, err)
		r.Data, r.UpdatedAt = json.RawMessage(`{"choice":"C"}`), 9
		must(t, tx.Save(r))
		_, err = tx.GetByKey("votes", "u:2")
		wantErr(t, err, store.ErrNotFound, "不存在的 key")
		_, err = tx.Get("tasks", second.ID)
		wantErr(t, err, store.ErrNotFound, "删除的记录")
		if n, _ := tx.Count("tasks"); n != 2 {
			t.Fatalf("Count = %d", n)
		}
		if b, _ := tx.Bytes(); b != int64(len(`{"title":"校对"}`)+len(`{"title":"发布"}`)+len(`{"choice":"C"}`)) {
			t.Fatalf("Bytes = %d", b)
		}
		return nil
	})
	recs, err := d.Records("A1", "votes")
	must(t, err)
	if len(recs) != 1 || string(recs[0].Data) != `{"choice":"C"}` || recs[0].UpdatedAt != 9 || recs[0].Key == nil || *recs[0].Key != key {
		t.Fatalf("Save 后：%+v", recs)
	}
	recs, _ = d.Records("A1", "tasks")
	if len(recs) != 2 || recs[0].ID != first.ID || recs[1].ID != third.ID || recs[0].ByName != "林" {
		t.Fatalf("Records 应当按 ID 排序：%+v", recs)
	}
	update(t, d, "A1", func(tx store.DataTx) error {
		n, err := tx.Clear("tasks")
		if n != 2 {
			t.Fatalf("Clear = %d", n)
		}
		return err
	})
	if recs, _ := d.Records("A1", "tasks"); len(recs) != 0 {
		t.Fatal("Clear 后仍有记录")
	}
}

func appendN(t *testing.T, d store.Data, aid string, n int) []store.Event {
	t.Helper()
	var out []store.Event
	update(t, d, aid, func(tx store.DataTx) error {
		for i := 0; i < n; i++ {
			e := &store.Event{Conn: "tasks", Kind: "store", Action: "add", Args: json.RawMessage(`{}`), Result: json.RawMessage(`{}`), ByID: "u:1", ByName: "林", Via: "page", TS: 1}
			must(t, tx.Append(e))
			out = append(out, *e)
		}
		return nil
	})
	return out
}

func testEvents(t *testing.T, d store.Data) {
	if n, _ := d.LastSeq("A1"); n != 0 {
		t.Fatalf("空存储 LastSeq = %d", n)
	}
	if p, _ := d.LastPos(); p != 0 {
		t.Fatalf("空存储 LastPos = %d", p)
	}
	a := appendN(t, d, "A1", 3)
	b := appendN(t, d, "B1", 2)
	if a[0].Seq != 1 || a[2].Seq != 3 || b[0].Seq != 1 || a[0].ArtifactID != "A1" {
		t.Fatalf("Seq 应当在 artifact 内从 1 递增：%+v %+v", a, b)
	}
	if !(a[0].Pos < a[1].Pos && a[2].Pos < b[0].Pos) {
		t.Fatal("Pos 应当全局递增")
	}
	if n, _ := d.LastSeq("A1"); n != 3 {
		t.Fatalf("LastSeq = %d", n)
	}
	if p, _ := d.LastPos(); p != b[1].Pos {
		t.Fatalf("LastPos = %d", p)
	}
	evs, err := d.EventsSince("A1", 1, 10)
	must(t, err)
	if len(evs) != 2 || evs[0].Seq != 2 || evs[0].ByName != "林" || evs[0].Via != "page" {
		t.Fatalf("EventsSince: %+v", evs)
	}
	evs, _ = d.EventsAfter(a[2].Pos, 10)
	if len(evs) != 2 || evs[0].ArtifactID != "B1" {
		t.Fatalf("EventsAfter: %+v", evs)
	}
	if evs, _ := d.EventsAfter(0, 2); len(evs) != 2 {
		t.Fatal("EventsAfter 没有按 limit 截断")
	}
	update(t, d, "A1", func(tx store.DataTx) error { return tx.TrimEvents(2) })
	if evs, _ := d.EventsSince("A1", 0, 10); len(evs) != 1 || evs[0].Seq != 3 {
		t.Fatalf("TrimEvents(2) 后：%+v", evs)
	}
	if more := appendN(t, d, "A1", 1); more[0].Seq != 4 {
		t.Fatalf("清理后的序号应当继续递增，得到 %d", more[0].Seq)
	}
}

func testRollback(t *testing.T, d store.Data) {
	boom := errors.New("boom")
	err := d.Update(context.Background(), "A1", func(tx store.DataTx) error {
		must(t, tx.Insert(rec("tasks", `{"title":"x"}`)))
		must(t, tx.Append(&store.Event{Conn: "tasks", Kind: "store", Action: "add", TS: 1}))
		return boom
	})
	if !errors.Is(err, boom) {
		t.Fatalf("Update 应当原样返回 fn 的错误，得到 %v", err)
	}
	if recs, _ := d.Records("A1", "tasks"); len(recs) != 0 {
		t.Fatal("fn 出错后记录没有回滚")
	}
	if n, _ := d.LastSeq("A1"); n != 0 {
		t.Fatal("fn 出错后事件没有回滚")
	}
}

func testFindPurge(t *testing.T, d store.Data) {
	for _, aid := range []string{"A1", "B1", "C1"} {
		update(t, d, aid, func(tx store.DataTx) error {
			open := &store.Record{Conn: "inbox", Kind: "inbox", Data: json.RawMessage(`{"status":"open","text":"改标题"}`), CreatedAt: 5}
			done := &store.Record{Conn: "inbox", Kind: "inbox", Data: json.RawMessage(`{"status":"done"}`), CreatedAt: 1}
			other := &store.Record{Conn: "notes", Kind: "store", Data: json.RawMessage(`{"status":"open"}`), CreatedAt: 1}
			must(t, tx.Insert(open))
			must(t, tx.Insert(done))
			return tx.Insert(other)
		})
	}
	got, err := d.Find(store.Filter{Artifacts: []string{"A1", "B1"}, Kind: "inbox", Field: "status", Equals: "open", Limit: 10})
	must(t, err)
	if len(got) != 2 || got[0].ArtifactID != "A1" || got[1].ArtifactID != "B1" {
		t.Fatalf("Find: %+v", got)
	}
	if got, _ := d.Find(store.Filter{Artifacts: []string{"A1", "B1", "C1"}, Kind: "inbox", Limit: 2}); len(got) != 2 {
		t.Fatalf("Find 没有按 limit 截断：%d", len(got))
	}
	appendN(t, d, "B1", 1)
	ids, err := d.ArtifactIDs()
	must(t, err)
	if len(ids) != 3 {
		t.Fatalf("ArtifactIDs = %v", ids)
	}
	must(t, d.Purge("B1"))
	if recs, _ := d.Records("B1", "inbox"); len(recs) != 0 {
		t.Fatal("Purge 后仍有记录")
	}
	if n, _ := d.LastSeq("B1"); n != 0 {
		t.Fatal("Purge 后仍有事件")
	}
	if ids, _ := d.ArtifactIDs(); len(ids) != 2 {
		t.Fatalf("Purge 后 ArtifactIDs = %v", ids)
	}
}

// testSerial 并发更新同一 artifact：每次读到的计数都包含之前的写入（依次执行）。
func testSerial(t *testing.T, d store.Data) {
	var wg sync.WaitGroup
	errs := make(chan error, 20)
	for i := 0; i < 20; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			errs <- d.Update(context.Background(), "A1", func(tx store.DataTx) error {
				n, err := tx.Count("tasks")
				if err != nil {
					return err
				}
				r := rec("tasks", `{"n":`+json.Number(itoa(n)).String()+`}`)
				if err := tx.Insert(r); err != nil {
					return err
				}
				return tx.Append(&store.Event{Conn: "tasks", Kind: "store", Action: "add", TS: 1})
			})
		}()
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		must(t, err)
	}
	recs, _ := d.Records("A1", "tasks")
	seen := map[string]bool{}
	for _, r := range recs {
		seen[string(r.Data)] = true
	}
	if len(recs) != 20 || len(seen) != 20 {
		t.Fatalf("并发更新没有依次执行：%d 条记录，%d 个不同的计数", len(recs), len(seen))
	}
	if n, _ := d.LastSeq("A1"); n != 20 {
		t.Fatalf("LastSeq = %d", n)
	}
}

func itoa(n int64) string {
	b, _ := json.Marshal(n)
	return string(b)
}
