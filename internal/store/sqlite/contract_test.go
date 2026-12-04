package sqlite

import (
	"bytes"
	"context"
	"encoding/json"
	"path/filepath"
	"testing"

	"vps-artifact/internal/store"
	"vps-artifact/internal/store/storetest"
)

func TestContract(t *testing.T) {
	storetest.Control(t, func(t *testing.T) store.Store { return openTest(t) })
	storetest.Data(t, func(t *testing.T) store.Data { return openTestData(t) })
}

func openTestData(t *testing.T) *Data {
	t.Helper()
	d, err := OpenData(filepath.Join(t.TempDir(), "runtime.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { d.Close() })
	return d
}

// 换写节点时的恢复：只有快照比本机新才替换。
func TestDataRestoreIfNewer(t *testing.T) {
	ctx := context.Background()
	src, dst := openTestData(t), openTestData(t)
	add := func(d *Data, title string) {
		t.Helper()
		err := d.Update(ctx, "A1", func(tx store.DataTx) error {
			return tx.Insert(&store.Record{Conn: "tasks", Kind: "store", Data: json.RawMessage(`{"title":"` + title + `"}`)})
		})
		if err != nil {
			t.Fatal(err)
		}
	}
	if dst.WrittenAt() != 0 {
		t.Fatal("空库的 WrittenAt 应当为 0")
	}
	add(src, "校对")
	var snap bytes.Buffer
	if err := src.Snapshot(&snap); err != nil {
		t.Fatal(err)
	}
	old := snap.Bytes()
	if ok, err := dst.RestoreIfNewer(bytes.NewReader(old)); err != nil || !ok {
		t.Fatalf("空库应当从快照恢复：%v %v", ok, err)
	}
	if recs, _ := dst.Records("A1", "tasks"); len(recs) != 1 || dst.WrittenAt() != src.WrittenAt() {
		t.Fatalf("恢复后 %+v，WrittenAt %d/%d", recs, dst.WrittenAt(), src.WrittenAt())
	}
	add(dst, "排版") // 本机有了更新的写入
	if ok, err := dst.RestoreIfNewer(bytes.NewReader(old)); err != nil || ok {
		t.Fatalf("旧快照不应覆盖本机：%v %v", ok, err)
	}
	if recs, _ := dst.Records("A1", "tasks"); len(recs) != 2 {
		t.Fatalf("本机数据被改动：%+v", recs)
	}
	// 重新打开后 WrittenAt 从库里读出
	at := dst.WrittenAt()
	dst.Close()
	again, err := OpenData(dst.path)
	if err != nil {
		t.Fatal(err)
	}
	defer again.Close()
	if again.WrittenAt() != at {
		t.Fatalf("重新打开后 WrittenAt = %d，应为 %d", again.WrittenAt(), at)
	}
}
