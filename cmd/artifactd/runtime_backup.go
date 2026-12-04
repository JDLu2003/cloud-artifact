package main

import (
	"context"
	"log/slog"
	"net/http"
	"sync"
	"sync/atomic"
	"time"

	"github.com/JDLu2003/vps-cluster/backup"
	"github.com/JDLu2003/vps-cluster/s3"

	"vps-artifact/internal/httpapi"
	"vps-artifact/internal/store/sqlite"
)

// runtimeBackup 按 ARTIFACT_RUNTIME_BACKUP_* 把运行数据（runtime.db）备份到 R2。
//
// 运行数据只在写节点本机，不经集群复制。为了少占 R2 的用量，只在写节点上每隔一段时间检查一次，
// 有新写入才上传，正常停机时补一次；本机成为写节点时，若 R2 上的备份比本机新就先恢复，
// 检查完之前不接受运行数据的读写（Ready）。两次备份之间换了写节点（例如写节点宕机），这段时间的运行数据会丢失。
type runtimeBackup struct {
	data     *sqlite.Data
	isWriter func() bool
	every    time.Duration
	run      *backup.Runner
	cfg      func() (s3.Config, bool)
	onChange func()

	mu      sync.Mutex  // 串行化备份和恢复（停机时 Final 可能与后台循环同时进行）
	saved   int64       // 上次备份时的 WrittenAt
	checked atomic.Bool // 成为写节点之后已经检查过备份
}

// Ready 报告运行数据能否读写：本机成为写节点后，要先检查完备份（必要时恢复）。
func (b *runtimeBackup) Ready() bool {
	return b == nil || b.checked.Load() || !b.isWriter()
}

const runtimeBackupService = "artifact-runtime"

// newRuntimeBackup 在关闭备份或没有配置 R2 时返回 nil（各方法对 nil 安全）。
func newRuntimeBackup(a *app, data *sqlite.Data, isWriter func() bool, onChange func()) *runtimeBackup {
	cfg := func() (s3.Config, bool) { return r2Config(a) }
	if _, hasR2 := cfg(); !hasR2 || a.cfg.RuntimeBackupInterval <= 0 {
		slog.Info("运行数据不备份到 R2", "configured_r2", hasR2, "interval", a.cfg.RuntimeBackupInterval.String())
		return nil
	}
	return &runtimeBackup{
		data: data, isWriter: isWriter, every: a.cfg.RuntimeBackupInterval, cfg: cfg, onChange: onChange,
		run:   &backup.Runner{Service: runtimeBackupService, Source: data, Keep: a.cfg.RuntimeBackupKeep, Config: cfg},
		saved: data.WrittenAt(),
	}
}

// Start 在本机是写节点时先检查备份，然后定时备份，并在本机成为写节点时再检查备份。
func (b *runtimeBackup) Start(ctx context.Context) {
	if b == nil {
		return
	}
	b.promote(ctx)
	go func() {
		tick := time.NewTicker(time.Second)
		defer tick.Stop()
		last := time.Now()
		for {
			select {
			case <-ctx.Done():
				return
			case <-tick.C:
			}
			b.promote(ctx)
			if b.isWriter() && time.Since(last) >= b.every {
				last = time.Now()
				b.save(ctx)
			}
		}
	}()
}

// promote 在本机成为写节点后检查一次备份；不再是写节点时清除标记。
func (b *runtimeBackup) promote(ctx context.Context) {
	if !b.isWriter() {
		b.checked.Store(false)
		return
	}
	if !b.checked.Load() {
		b.restore(ctx)
		b.checked.Store(true) // 恢复失败也放行，免得 R2 故障时运行数据一直不可用
	}
}

// save 有新写入时上传一份快照。
func (b *runtimeBackup) save(ctx context.Context) {
	b.mu.Lock()
	defer b.mu.Unlock()
	at := b.data.WrittenAt()
	if at == b.saved {
		return
	}
	key, err := b.run.Now(ctx)
	if err != nil {
		slog.Error("备份运行数据失败", "err", err)
		return
	}
	b.saved = at
	slog.Info("已备份运行数据", "key", key)
}

// Final 在停机前补一次备份。
func (b *runtimeBackup) Final() {
	if b == nil || !b.isWriter() {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	b.save(ctx)
}

// restore 在 R2 上最新的备份比本机新时恢复。
func (b *runtimeBackup) restore(ctx context.Context) {
	b.mu.Lock()
	defer b.mu.Unlock()
	cfg, _ := b.cfg()
	c, err := s3.New(cfg)
	if err != nil {
		slog.Error("恢复运行数据：连接 R2 失败", "err", err)
		return
	}
	keys, err := backup.List(c, runtimeBackupService)
	if err != nil || len(keys) == 0 {
		if err != nil {
			slog.Error("恢复运行数据：列出备份失败", "err", err)
		}
		return
	}
	r, key, err := backup.Fetch(c, runtimeBackupService, keys[len(keys)-1])
	if err != nil {
		slog.Error("恢复运行数据：下载备份失败", "key", key, "err", err)
		return
	}
	restored, err := b.data.RestoreIfNewer(r)
	if err != nil {
		slog.Error("恢复运行数据失败", "key", key, "err", err)
		return
	}
	if restored {
		b.saved = b.data.WrittenAt()
		slog.Info("已从备份恢复运行数据", "key", key)
		if b.onChange != nil {
			b.onChange()
		}
	}
}

// holdRuntimeData 在 ready 为假时让读写运行数据的请求稍后重试。
func holdRuntimeData(h http.Handler, ready func() bool) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if httpapi.RuntimeDataPath(r.URL.Path) && !ready() {
			w.Header().Set("Content-Type", "application/json; charset=utf-8")
			w.Header().Set("Retry-After", "3")
			w.WriteHeader(http.StatusServiceUnavailable)
			w.Write([]byte(`{"error":{"code":"data_restoring","message":"正在恢复运行数据，请几秒后重试"}}`))
			return
		}
		h.ServeHTTP(w, r)
	})
}
