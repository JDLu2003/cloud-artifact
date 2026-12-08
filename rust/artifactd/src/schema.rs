//! 表结构：与 Go 版逐字相同，版本号记在 PRAGMA user_version。

pub const CONTROL: &[&str] = &[
    r#"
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
"#,
    r#"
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
"#,
    r#"
CREATE TABLE used_nonces(
  id TEXT PRIMARY KEY,
  expires_at INTEGER NOT NULL
);
"#,
];

pub const RUNTIME: &[&str] = &[
    r#"
CREATE TABLE records(
  artifact_id TEXT NOT NULL,
  conn TEXT NOT NULL,
  id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  key TEXT,
  data TEXT NOT NULL,
  by_id TEXT NOT NULL,
  by_name TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(artifact_id, conn, id)
);
CREATE UNIQUE INDEX records_key ON records(artifact_id, conn, key) WHERE key IS NOT NULL;
CREATE INDEX records_kind ON records(kind, artifact_id);
CREATE TABLE events(
  id INTEGER PRIMARY KEY,
  artifact_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  conn TEXT NOT NULL,
  kind TEXT NOT NULL,
  action TEXT NOT NULL,
  args TEXT NOT NULL,
  result TEXT NOT NULL,
  by_id TEXT NOT NULL,
  by_name TEXT NOT NULL,
  via TEXT NOT NULL DEFAULT '',
  note TEXT NOT NULL DEFAULT '',
  ts INTEGER NOT NULL
);
CREATE UNIQUE INDEX events_seq ON events(artifact_id, seq);
CREATE TABLE counters(
  artifact_id TEXT NOT NULL,
  conn TEXT NOT NULL,
  next INTEGER NOT NULL,
  PRIMARY KEY(artifact_id, conn)
);
CREATE TABLE meta(
  key TEXT PRIMARY KEY,
  value INTEGER NOT NULL
);
"#,
];
