// Package sqlite 是 store 接口的 SQLite 实现。
//
// 控制元数据（Store）存在 artifact.db，写入经 replicate.go 的语句批次随集群复制；
// 运行数据（Data）存在单独的 runtime.db，只写在本机（data.go）。
package sqlite

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sync"
	"time"
	"vps-artifact/internal/store"

	_ "modernc.org/sqlite"
)

// Store 是 store.Store 的实现，同时实现 cluster.FSM（见 replicate.go）。
type Store struct {
	DB   *sql.DB
	Path string

	settingsMu    sync.RWMutex
	settingsCache *store.Settings

	rep    replication
	cancel context.CancelFunc
}

var _ store.Store = (*Store)(nil)

func now() int64 { return time.Now().Unix() }

// Open 打开（必要时创建）数据库并执行迁移。
func Open(dataDir string) (*Store, error) {
	if err := os.MkdirAll(dataDir, 0o750); err != nil {
		return nil, err
	}
	path := filepath.Join(dataDir, "artifact.db")
	db, err := openDB(path)
	if err != nil {
		return nil, err
	}
	s := &Store{DB: db, Path: path}
	if err := s.migrate(); err != nil {
		db.Close()
		return nil, fmt.Errorf("数据库迁移失败：%w", err)
	}
	if err := s.loadApplied(); err != nil {
		db.Close()
		return nil, err
	}
	ctx, cancel := context.WithCancel(context.Background())
	s.cancel = cancel
	go s.flushLoop(ctx)
	return s, nil
}

func (s *Store) Close() error {
	s.cancel()
	fctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	s.FlushPending(fctx)
	cancel()
	return s.DB.Close()
}

var migrations = []string{
	// v1
	`
CREATE TABLE users(
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  display_name TEXT NOT NULL DEFAULT '',
  password_hash TEXT NOT NULL DEFAULT '',
  role TEXT NOT NULL DEFAULT 'user',
  disabled INTEGER NOT NULL DEFAULT 0,
  quota_storage_mb INTEGER,
  quota_artifacts INTEGER,
  quota_file_mb INTEGER,
  quota_req_per_min INTEGER,
  note TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL
);
CREATE TABLE api_keys(
  id INTEGER PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL DEFAULT '',
  prefix TEXT NOT NULL,
  hash TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL,
  last_used_at INTEGER,
  last_ip TEXT NOT NULL DEFAULT '',
  expires_at INTEGER,
  revoked_at INTEGER
);
CREATE INDEX api_keys_user ON api_keys(user_id);
CREATE TABLE sessions(
  hash TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  ip TEXT NOT NULL DEFAULT '',
  ua TEXT NOT NULL DEFAULT ''
);
CREATE TABLE artifacts(
  id TEXT PRIMARY KEY,
  owner_id INTEGER NOT NULL REFERENCES users(id),
  title TEXT NOT NULL DEFAULT '',
  description TEXT NOT NULL DEFAULT '',
  kind TEXT NOT NULL DEFAULT 'html',
  entry TEXT NOT NULL DEFAULT 'index.html',
  visibility TEXT NOT NULL DEFAULT 'unlisted',
  current_version INTEGER NOT NULL DEFAULT 0,
  views INTEGER NOT NULL DEFAULT 0,
  size_bytes INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  deleted_at INTEGER
);
CREATE INDEX artifacts_owner ON artifacts(owner_id, updated_at);
CREATE INDEX artifacts_updated ON artifacts(updated_at);
CREATE TABLE versions(
  artifact_id TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
  number INTEGER NOT NULL,
  message TEXT NOT NULL DEFAULT '',
  source TEXT NOT NULL DEFAULT 'publish',
  entry TEXT NOT NULL,
  author_user_id INTEGER,
  author_key_id INTEGER,
  total_size INTEGER NOT NULL DEFAULT 0,
  file_count INTEGER NOT NULL DEFAULT 0,
  warnings INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  PRIMARY KEY(artifact_id, number)
);
CREATE TABLE version_files(
  artifact_id TEXT NOT NULL,
  version INTEGER NOT NULL,
  path TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  size INTEGER NOT NULL,
  mime TEXT NOT NULL,
  PRIMARY KEY(artifact_id, version, path),
  FOREIGN KEY(artifact_id, version) REFERENCES versions(artifact_id, number) ON DELETE CASCADE
);
CREATE INDEX version_files_sha ON version_files(sha256);
CREATE TABLE blobs(
  sha256 TEXT PRIMARY KEY,
  size INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE VIRTUAL TABLE artifacts_fts USING fts5(id UNINDEXED, title, description, body, tokenize='trigram');
CREATE TABLE audit_log(
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  user_id INTEGER,
  key_id INTEGER,
  ip TEXT NOT NULL DEFAULT '',
  action TEXT NOT NULL,
  target TEXT NOT NULL DEFAULT '',
  detail TEXT NOT NULL DEFAULT ''
);
CREATE INDEX audit_ts ON audit_log(ts);
CREATE INDEX audit_user ON audit_log(user_id, ts);
CREATE TABLE kv(
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
`,
	// v2：artifact 的参与者和邀请（决定谁能访问，属于控制元数据；连接的记录和事件在 runtime.db）
	`
CREATE TABLE participants(
  artifact_id TEXT NOT NULL,
  pid TEXT NOT NULL,
  role TEXT NOT NULL,
  name TEXT NOT NULL,
  token_hash TEXT,
  invite TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  PRIMARY KEY(artifact_id, pid)
);
CREATE UNIQUE INDEX participants_token ON participants(token_hash) WHERE token_hash IS NOT NULL;
CREATE TABLE invites(
  artifact_id TEXT NOT NULL,
  id TEXT NOT NULL,
  role TEXT NOT NULL,
  name TEXT NOT NULL DEFAULT '',
  uses INTEGER NOT NULL DEFAULT 0,
  created_by INTEGER,
  created_at INTEGER NOT NULL,
  PRIMARY KEY(artifact_id, id)
);
`,
	// v3：一次性登录凭据（VPS 管理器单点登录）用过的编号，防止重放
	`
CREATE TABLE used_nonces(
  id TEXT PRIMARY KEY,
  expires_at INTEGER NOT NULL
);
`,
}

func (s *Store) migrate() error { return migrateDB(s.DB, migrations) }

// openDB 打开一个 SQLite 文件：WAL、写事务立即加锁、外键约束。
func openDB(path string) (*sql.DB, error) {
	dsn := fmt.Sprintf("file:%s?_pragma=journal_mode(WAL)&_pragma=busy_timeout(8000)&_pragma=foreign_keys(1)&_pragma=synchronous(NORMAL)&_txlock=immediate", path)
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(4)
	db.SetMaxIdleConns(4)
	db.SetConnMaxIdleTime(5 * time.Minute)
	return db, nil
}

// migrateDB 按 PRAGMA user_version 依次执行尚未执行的迁移。
func migrateDB(db *sql.DB, steps []string) error {
	var ver int
	if err := db.QueryRow(`PRAGMA user_version`).Scan(&ver); err != nil {
		return err
	}
	for i := ver; i < len(steps); i++ {
		tx, err := db.Begin()
		if err != nil {
			return err
		}
		if _, err := tx.Exec(steps[i]); err != nil {
			tx.Rollback()
			return fmt.Errorf("migration %d: %w", i+1, err)
		}
		if _, err := tx.Exec(fmt.Sprintf(`PRAGMA user_version = %d`, i+1)); err != nil {
			tx.Rollback()
			return err
		}
		if err := tx.Commit(); err != nil {
			return err
		}
	}
	return nil
}

// KV 读写简单键值（服务密钥、设置等）。
func (s *Store) GetKV(key string) (string, error) {
	var v string
	err := s.DB.QueryRow(`SELECT value FROM kv WHERE key=?`, key).Scan(&v)
	if errors.Is(err, sql.ErrNoRows) {
		return "", store.ErrNotFound
	}
	return v, err
}

func (s *Store) SetKV(key, value string) error {
	_, err := s.Exec(`INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value`, key, value)
	return err
}

// DBSize 返回数据库文件（含 WAL）占用的字节数。
func (s *Store) DBSize() int64 {
	var total int64
	for _, suffix := range []string{"", "-wal", "-shm"} {
		if fi, err := os.Stat(s.Path + suffix); err == nil {
			total += fi.Size()
		}
	}
	return total
}

// BackupTo 把数据库在线导出到一个新文件。
func (s *Store) BackupTo(path string) error {
	_, err := s.DB.Exec(`VACUUM INTO ?`, path)
	return err
}
