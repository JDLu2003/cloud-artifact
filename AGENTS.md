# AGENTS.md

## 目录

- `cmd/artifactd`：入口与命令行，也是唯一组装具体存储实现的地方；`cluster.go` 是多机接入（集群节点、文件推送/拉取、请求转发、R2 备份）。修改类请求和读写运行数据的请求（`httpapi.RuntimeDataPath`）转给写节点。
- `internal/store`：存储接口和领域类型，不含 SQL。`Store` 是控制元数据（账号、Key、会话、artifact 与版本、参与者与邀请、设置、审计），`Data` 是运行数据（连接的记录和事件）。业务代码（`artifact`、`runtime`、`httpapi`）只依赖这两个接口；需要原子完成的多步写入做成接口上的一个方法（如 `CommitVersion`、`JoinByInvite`），不把事务交给业务层。
- `internal/store/sqlite`：接口的 SQLite 实现，项目里唯一写 SQL 的地方，只有 `cmd/artifactd` 引用它。控制元数据存在 `artifact.db`，**所有写入必须经过 `s.Exec` 或 `s.Tx`**（`replicate.go`），不要直接 `s.DB.Exec`，否则多机时不会同步；SQL 里不要用 `datetime('now')`、`random()` 等非确定性函数，时间和 ID 在 Go 里生成后作为参数传入。运行数据存在单独的 `runtime.db`（`data.go`），只写在本机、不经集群复制。
- `internal/store/storetest`：接口的契约测试。改接口或其注释承诺的行为时同步改这里；新的实现跑通 `storetest.Control` 和 `storetest.Data` 才能替换。
- `internal/blob`：文件按 `<artifact_id>/v<版本>/<路径>` 存放。配置了 R2 时直接存 R2（所有机器共用，集群只复制数据库）；否则存本机，经 `Replicate` 推送给其他机器、缺失时经 fetcher 取回。
- `internal/artifact`：发布、版本、GC。R2 模式下只有写节点清理文件。`edgecontent.go` 在 R2 上维护 Worker 需要的访问控制信息、文件清单和预渲染页面（`_m/`、`_r/` 前缀）。
- `worker/`：Cloudflare Worker，浏览器直接从 R2 读取 artifact 内容。访问规则与安全头必须和 `internal/httpapi/pages.go` 的 `serveContent`、`contentHeaders`、`contentCSP` 保持一致；改其中一边时同步另一边。令牌算法由 `internal/auth/vector_test.go` 与 `worker/test` 共用的测试向量保证一致。
- `internal/decl` 与 `internal/runtime`：连接（页面的共享数据、参与者、交付给 agent 的收件箱）。`decl` 解析版本里的 `artifact.json` 并定义各后端的动作和默认角色；`runtime` 执行动作（在 `Data.Update` 里写记录并追加带序号的事件），`Hub` 按事件位置读取新事件并推送给订阅者。
- 后台登录：所有人用用户名和密码登录；配置了 `ARTIFACT_PANEL_SSO_KEY` 时，VPS 管理器可签发一次性凭据让面板管理员直接进入（`POST /api/admin/sso`，`internal/auth/sso.go`）。凭据格式由 vps-manager 签发，两边的 `sso_test.go` / `artifactsso_test.go` 共用测试向量，改格式时同步改。
- 页面运行库 `web/lib/art.js` 与查看页 `web/viewer/viewer.js` 之间经 MessagePort 通信（请求 `op`、推送 `push`），改协议时两边同步改；`test/art.test.mjs` 覆盖运行库的状态合并。
- 集群复制逻辑在公开库 `github.com/JDLu2003/vps-cluster`。

- 镜像里运行的是 `rust/artifactd`；Go 版服务端只用于验收测试里的新旧版本互通，新功能只加在 Rust 版。后台保存的检查规则（`rust/artifactd/src/rules.rs`）存在控制库 `kv` 表的 `lint_rules`，叠加在默认规则之上；`GET /api/v1/events` 汇总一个用户名下全部 artifact 的事件，阅读进度由技能脚本在本机保存，服务端不记录。

## 规则

- 具体配置（地址、密钥、R2 参数）只放环境变量或管理后台设置，不进代码和 CI。
- CI 只做 `make check` 与镜像构建，不做任何数据操作。
- 新的数据库迁移追加到 `migrations` 末尾，旧快照必须能被新代码启动时自动迁移。

## 本地开发

```bash
make check   # Go 检查 + Worker 和页面运行库的测试（node --test，无需安装依赖）
```

本地多机：每个实例用不同的 `ARTIFACT_DATA_DIR`、`ARTIFACT_PORT`、`CLUSTER_PORT`，共用一个 `CLUSTER_SEED`（`openssl rand -hex 32`），第二台起设置 `CLUSTER_PEERS=127.0.0.1:<第一台集群端口>`，并设置 `NODE_ID`、`PUBLIC_HOST=127.0.0.1`。

## 发布与回滚

合并到 `main` 即发布 `ghcr.io/jdlu2003/cloud-artifact:latest` 与 `:<sha>`。回滚：在 VPS 面板「机器 → artifact 额外配置」里写 `ARTIFACT_TAG=<旧 sha>`（agent 会按面板配置重写各机器的 `.env`，直接改 `.env` 会被覆盖）。
