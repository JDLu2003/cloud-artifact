package main

import (
	"context"
	"encoding/json"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/JDLu2003/vps-cluster/s3/s3test"

	"vps-artifact/internal/config"
	"vps-artifact/internal/store"
	"vps-artifact/internal/store/sqlite"
)

func TestRuntimeBackup(t *testing.T) {
	fake, c := s3test.New()
	t.Cleanup(fake.Close)
	cfg := &config.Config{S3Endpoint: c.Endpoint, S3Bucket: c.Bucket, S3AccessKey: c.AccessKey, S3SecretKey: c.SecretKey,
		S3Region: "auto", RuntimeBackupInterval: time.Hour, RuntimeBackupKeep: 2}
	a := &app{cfg: cfg}
	open := func() *sqlite.Data {
		d, err := sqlite.OpenData(filepath.Join(t.TempDir(), "runtime.db"))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { d.Close() })
		return d
	}
	add := func(d *sqlite.Data, title string) {
		err := d.Update(context.Background(), "A1", func(tx store.DataTx) error {
			return tx.Insert(&store.Record{Conn: "tasks", Kind: "store", Data: json.RawMessage(`{"title":"` + title + `"}`)})
		})
		if err != nil {
			t.Fatal(err)
		}
	}
	snaps := func() int {
		n := 0
		for _, k := range fake.Keys() {
			if strings.HasPrefix(k, runtimeBackupService+"/") {
				n++
			}
		}
		return n
	}
	ctx := context.Background()

	// 写节点 A：没有新写入时不上传
	da := open()
	ba := newRuntimeBackup(a, da, func() bool { return true }, nil)
	ba.save(ctx)
	if snaps() != 0 {
		t.Fatal("没有写入也上传了")
	}
	add(da, "校对")
	ba.save(ctx)
	ba.save(ctx)
	if snaps() != 1 {
		t.Fatalf("有写入应当上传一次，R2 上有 %d 份", snaps())
	}

	// B 原来是备节点，成为写节点后从备份恢复
	db := open()
	var writer atomic.Bool
	var changed atomic.Int32
	bb := newRuntimeBackup(a, db, writer.Load, func() { changed.Add(1) })
	runCtx, stop := context.WithCancel(ctx)
	defer stop()
	bb.Start(runCtx)
	if recs, _ := db.Records("A1", "tasks"); len(recs) != 0 {
		t.Fatal("不是写节点时不应恢复")
	}
	if !bb.Ready() {
		t.Fatal("备节点不受限制（请求会转给写节点）")
	}
	writer.Store(true)
	if bb.Ready() && changed.Load() == 0 {
		t.Fatal("刚成为写节点、还没检查备份时不应放行")
	}
	deadline := time.Now().Add(10 * time.Second)
	for {
		if recs, _ := db.Records("A1", "tasks"); len(recs) == 1 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("成为写节点后没有从备份恢复")
		}
		time.Sleep(100 * time.Millisecond)
	}
	for i := 0; i < 50 && !bb.Ready(); i++ {
		time.Sleep(50 * time.Millisecond)
	}
	if !bb.Ready() {
		t.Fatal("检查完备份后应当放行")
	}
	if n := changed.Load(); n != 1 {
		t.Fatalf("恢复后应当通知推送，调用了 %d 次", n)
	}
	// 停机前补一次
	add(db, "排版")
	bb.Final()
	if snaps() != 1 { // 同一小时内的快照覆盖为一份
		t.Fatalf("Final 后 R2 上有 %d 份", snaps())
	}
	// 关闭备份时为 nil，各方法可以照常调用
	cfg.RuntimeBackupInterval = 0
	off := newRuntimeBackup(a, open(), func() bool { return true }, nil)
	off.Start(ctx)
	off.Final()
}
