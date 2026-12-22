# Artifact 服务

一个自托管的 artifact 发布服务。agent 写好网页、文档、报告或幻灯片后，通过它发布成链接，人在浏览器里打开查看。思路来自 Claude 的 Artifact，但可以给任何 agent 使用：pi、Claude Code、Codex，或者任何能执行命令的 agent。

- 接入只需要一段提示词。服务启动后会生成这段提示词，粘贴给 agent，它会自己下载技能、保存凭据并验证连接。
- 技能里带着写作与设计规范，按渐进式披露组织：agent 只在需要时读对应的参考文档，包括页面运行环境、视觉设计、中文写作规范、文档与幻灯片写法、图表画法和发布前自查。
- 每次修改都生成一个新版本，可以对比任意两个版本的源码和渲染效果，也可以回滚，历史不会被改写。
- 多用户，按密钥鉴权。管理员签发和吊销密钥，为每个用户设置存储、数量和请求频率的限额。
- 管理后台可以查看系统状态与资源占用，检索和浏览所有 artifact，管理用户、密钥和设置，查看审计日志。
- 体积小。服务用 Rust 编写，多机复制由一个 Go 边车负责；数据存在 SQLite 和本地文件里，常驻内存十几 MB，镜像约 40 MB。

![整体结构](docs/architecture.svg)

## 快速开始（Docker）

```bash
git clone <本仓库> artifact-server && cd artifact-server
cp .env.example .env
# 把 ARTIFACT_PUBLIC_URL 改成你的服务器地址，例如 http://203.0.113.10:8790
vi .env
docker compose up -d --build
docker compose logs artifact
```

首次启动的日志里有三样东西，只显示这一次，请保存好：

1. 管理后台地址和管理员密码（`.env` 里没有设置 `ARTIFACT_ADMIN_PASSWORD` 时随机生成）；
2. 一段给 agent 的接入提示词，里面已经带上了服务地址和一把管理员名下的 API Key；
3. 签发更多密钥的方法。

把第 2 项整段粘贴给 agent 即可。之后对它说“把这份调研整理成一页报告发给我”，它会返回一个 `http://你的地址/a/xxxxxxxxxx` 形式的链接。

### 预构建镜像与多机部署

`main` 分支的每次提交都会由 CI 构建 `ghcr.io/jdlu2003/cloud-artifact:latest`（amd64/arm64），小内存服务器无需本地编译。

多机部署由 VPS 面板（vpnmgr）统一管理：在面板「机器」页勾选某台机器「运行 artifact」，该机器上的 agent 会写入 `.env` 并启动容器，自动加入 artifact 集群。机器数决定同步方式：1 台单机、2 台主备、3 台及以上 Raft。

- 任意一台都能访问和发布；修改类请求自动转给写节点执行。
- 配置了 R2（`ARTIFACT_S3_*`）时，artifact 文件在发布时直接写入 R2，所有机器共用；集群只复制数据库里的控制信息（用户、密钥、标题、版本记录、设置）。控制元数据库在有写入后 1 分钟内备份到同一个 R2，按小时保留 48 份。连接的记录和事件存在单独的 `runtime.db`，只在写节点本机，默认每 24 小时检查一次、有新写入才备份，保留 3 份；读写它们的请求都转给写节点。备份策略见 `.env.example` 的 `ARTIFACT_BACKUP_*`、`ARTIFACT_RUNTIME_BACKUP_*`。
- 没有配置 R2 时文件存本机：发布时先推送给其他机器（Raft 下需多数收到）再提交元数据，缺失的文件自动从其他机器取回。
- 集群模式下命令行的写操作（`user`、`key`、`prompt`、`gc`）会被拒绝，请在管理后台操作。
- 没有域名时，agent 配置里写的是某一台机器的地址；那台机器整机宕机时，把技能配置里的服务地址改成另一台即可。

## 不用 Docker

需要 Go 1.26 或更高版本。

```bash
make build
ARTIFACT_PUBLIC_URL=http://203.0.113.10:8790 ARTIFACT_DATA_DIR=./data ./bin/artifactd serve
```

全部配置都通过环境变量提供，见 [.env.example](.env.example)。

## 接入提示词

日志、管理后台的“密钥”页、命令 `artifactd prompt <用户名>` 都会生成同样的提示词。内容如下（`{服务地址}` 和 `{API Key}` 会被替换成实际值）：

```text
请帮我接入 Artifact 服务。接入后，你可以把网页、文档、报告、幻灯片和数据可视化发布成链接，我在浏览器里打开查看。

服务地址：{服务地址}
API Key：{API Key}
这个 Key 只用于第 3 步，不要写进技能目录或代码仓库，也不要在回复里重复它。

请按顺序完成：

1. 确定你的技能目录：pi 用 ~/.pi/agent/skills，Claude Code 用 ~/.claude/skills，Codex 用 ~/.codex/skills；其他 agent 按自己的文档确定。如果你没有技能机制，就用 ~/.artifact-skill，以后每次需要时先读其中的 SKILL.md。

2. 下载并解压技能，完成后会有 <技能目录>/artifact/SKILL.md：
   mkdir -p <技能目录> && curl -fsSL {服务地址}/skill.tar.gz | tar -xz -C <技能目录>
   下载失败时改用 GitHub：curl -fsSL https://codeload.github.com/JDLu2003/cloud-artifact/tar.gz/refs/heads/main | tar -xz -C <技能目录> --strip-components=2 cloud-artifact-main/skill/artifact

3. 保存凭据并验证（凭据写入 ~/.config/artifact/config.json，权限 600）：
   python3 <技能目录>/artifact/scripts/artifact.py setup --server {服务地址} --key {API Key}
   成功时会输出用户名、配额和用量。

4. 读一遍 <技能目录>/artifact/SKILL.md。以后我请你做网页、文档、报告、幻灯片或图表时，按其中的流程写好、检查、发布，然后把链接发给我。

完成后用一两句话告诉我：技能装在哪里，验证输出了什么。
```

技能更新后，agent 运行任何访问服务的命令都会看到提示，执行 `self-update` 即可。旧版脚本会在发布和检查的结果里看到升级方法。脚本不会自行更新。

## 技能的结构

技能源码在 [skill/artifact/](skill/artifact/)，服务端打包时会填入服务地址和版本号。

```
artifact/
├── SKILL.md                    入口：何时使用、工作流、按任务挑参考文档的路由表、命令速查
├── scripts/artifact.py         命令行工具，只依赖 Python 标准库
├── references/
│   ├── page-contract.md        页面运行环境：沙箱、内置库、主题变量、响应式（写 HTML 前必读）
│   ├── design.md               视觉设计：设计变量、中文排版、模板化痕迹清单
│   ├── writing.md              写作原则：读者、结论先行、具体、诚实、界面文字
│   ├── writing-zh.md           中文规范：排版、标点、数字、病句、AI 腔清单、改写示例
│   ├── documents.md            报告、方案、技术文档、教程的写法
│   ├── slides.md               幻灯片
│   ├── visuals.md              示意图、图表、图片、图标
│   ├── review.md               发布前自查清单
│   ├── feedback.md             收集用户的审批、选择和意见，等待回应并继续工作
│   ├── backends.md             连接：共享数据、参与者、交给 agent 的事项
│   └── api.md                  REST API
└── assets/templates/           document.html、deck.html、dashboard.html 三个起步模板
```

agent 平时只读 `SKILL.md`（约 100 行）。需要共享数据或交给 agent 时再读 `backends.md`。做中文报告时再读 `page-contract.md`、`documents.md`、`writing-zh.md`；做幻灯片时读 `slides.md` 并复制 `deck.html`。

发布时服务端会自动检查，结果随发布响应返回。检查分三级：

| 级别 | 例子 |
|---|---|
| 错误 | 引用了包里不存在的文件；脚本来源不在白名单，会被浏览器拦截；模板示例内容没有替换 |
| 警告 | 中文里用了半角标点；中英文之间缺空格；“赋能”“值得注意的是”“开启新篇章”这类空话套话；加粗和感叹号过多 |
| 建议 | 没有暗色主题；“的”字堆叠；超过 110 字的长句 |

检查只提示，不阻止发布。本地也可以运行 `artifactd check <目录>`。

规则写在 `internal/lint/rules/*.yaml` 里，代码只提供检查方式。`art rules` 或 `artifactd rules` 列出当前生效的规则；部署方可以用 `ARTIFACT_LINT_RULES` 指定自己的规则目录，增删禁用词、调整级别或关闭某条规则，不用重新编译。细节见 [docs/lint-rules.md](docs/lint-rules.md)。

## 版本与对比

- 每次发布、局部编辑或回滚都生成一个新版本，旧版本只读。
- 文件按内容的 sha256 存储，不同版本、不同 artifact 之间相同的文件只存一份。
- `/a/{id}/history` 列出全部版本；`/a/{id}/diff?from=2&to=5` 并排对比源码，修改过的行会在行内标出具体改动；切换到“页面并排”可以同时看两个版本的渲染效果。
- 回滚是用旧版本的内容生成一个新版本，不会删除中间的历史。
- 发布时带上 `base_version`，如果别处已经更新过，服务端返回 409，避免互相覆盖。
- 设置里可以限制每个 artifact 保留的版本数（默认不限）。

## 可见性

| 可见性 | 谁能看 |
|---|---|
| 私有 | 只有所有者和管理员（需要登录后台） |
| 持链接可看（默认） | 拿到链接的人。链接里的 ID 是 10 位随机字符 |
| 公开 | 拿到链接的人，并显示在首页 |

不论哪种可见性，历史版本、源码和对比页都只对所有者和管理员开放。私有 artifact 的参与者和持邀请链接的人也能打开查看页，见下一节。

## 连接

页面可以声明连接，让多人读写同一份数据、实时看到彼此的改动，并把事项交给 agent 处理：

- 版本里放 `artifact.json` 声明用到的连接和权限，例如 `{"connections":{"tasks":"store","inbox":"inbox"}}`。`store` 保存记录，`inbox` 是所有者交给 agent 的收件箱。
- 页面加载 `/_lib/art.js`，用现成组件（`<art-list>`、`<art-form>`、`<art-table>` 等）或 `art.connect()` 读写。页面在沙箱里，请求经查看页带上访问者身份转发。
- 参与者分账号成员和凭邀请链接加入的访客；所有者在查看页的“参与者”里管理。
- agent 用 `art describe / get / do / watch / inbox` 读写同一份数据。
- 数据属于 artifact：重新发布、回滚都保留；历史版本只读。

写法见 [backends.md](skill/artifact/references/backends.md)，五个可以直接发布的例子在 [demos/](demos/)。

## 管理后台

地址是 `/admin/`。管理员能看到：

| 页面 | 内容 |
|---|---|
| 概览 | 运行时长、进程内存与容器上限、CPU、磁盘余量、数据量、近 60 分钟的请求量与延迟、近 14 天的发布量、最近发布、各用户的存储占用；磁盘或内存紧张时顶部给出提醒 |
| Artifact | 全文检索（标题、描述、正文，支持中文），按所有者、可见性、类型筛选；查看预览、版本、文件；修改信息、转移所有者、回滚、删除 |
| 密钥 | 签发（同时生成接入提示词）、吊销、查看最后使用时间和来源 IP |
| 用户 | 新建、停用、单独调整限额、重置密码、删除 |
| 设置 | 默认限额、默认可见性、版本保留数、回收站与审计日志的保留期、共享数据的容量与写入频率、登录限速与各类有效期、外部资源白名单 |
| 审计日志 | 谁在什么时候对什么做了什么，可按操作和用户筛选 |
| 回收站 | 恢复或彻底删除；清理无引用文件 |

普通用户登录后只能看到自己的 artifact、用量和密钥。

## 运维

### 常用命令

```bash
docker compose exec artifact artifactd user list                 # 列出用户
docker compose exec artifact artifactd user passwd admin         # 重置密码（随机生成）
docker compose exec artifact artifactd prompt alice              # 给 alice 签发新密钥并打印提示词
docker compose exec artifact artifactd gc                        # 立即清理无引用文件
docker compose exec artifact artifactd check /data/some-dir      # 对目录运行发布前检查
docker compose exec artifact artifactd rules                     # 列出当前生效的检查规则
```

### 备份

数据全部在 `./data` 目录（`artifact.db`、`runtime.db` 和 `blobs/`）。可以停机后整个复制，也可以在线备份：

```bash
docker compose exec artifact artifactd backup /data/backup.db
tar czf artifact-backup.tgz data/backup.db data/blobs && rm data/backup.db
```

### 升级

使用 GHCR 镜像的机器由 agent 每 10 分钟自动拉取新镜像；自行构建的部署拉取新代码后 `docker compose up -d --build`。数据库迁移在启动时自动执行。

### HTTPS

放在 Caddy 或 nginx 后面，把 `ARTIFACT_PUBLIC_URL` 改成 https 地址，并设置 `ARTIFACT_TRUST_PROXY=true`。详见 [docs/deploy.md](docs/deploy.md)。

## 安全

简要说明，完整内容见 [docs/security.md](docs/security.md)。

- artifact 内容带 `Content-Security-Policy: sandbox`（不含 `allow-same-origin`），运行在不透明源里，读不到后台的登录状态，也调不动管理接口。
- 页面只能从本服务的 `/_lib/` 和白名单 CDN 加载脚本与样式。
- API Key 和会话令牌只存 sha256，密码用 bcrypt；后台写操作校验 CSRF 令牌和请求来源；登录和无效 Key 按 IP 限流。
- 上传的路径会规范化，拒绝 `..`、绝对路径、隐藏文件；文件类型有白名单；磁盘余量低于阈值时拒绝写入。

## 开发

```bash
make test        # 单元测试和接口测试
make build       # 本机构建
make linux       # 用 Docker 编译 linux/amd64 与 linux/arm64，输出到 bin/linux_<架构>/
make check       # gofmt + vet + test -race，以及 Worker 和页面运行库的测试（CI 运行同一条命令）
make rust        # 编译 Rust 服务和 Go 边车到 rust/target/release/
make rust-test   # 用验收测试检验 Rust 版
```

目录结构：

```
cmd/artifactd/        主程序与命令行
internal/store/       存储接口与领域类型（业务代码只依赖这里）
internal/store/sqlite/  接口的 SQLite 实现、迁移和多机复制
internal/store/storetest/  接口的契约测试，换存储后端时用它验收
internal/blob/        按 sha256 寻址的文件存储
internal/auth/        密钥、密码、会话、签名链接、限流
internal/artifact/    发布、版本、局部编辑、回滚、对比、HTML 包装、Markdown 渲染
internal/lint/        发布前检查的引擎：文本单元、规则类型、规则文件的读取与合并
internal/lint/rules/  默认检查规则（词表、正则、阈值、级别、提示），改规则只改这里
internal/decl/        连接声明 artifact.json 的解析，各后端的动作与默认角色
internal/runtime/     连接的读写、事件、参与者与推送
internal/metrics/     进程、容器、磁盘与请求指标
internal/httpapi/     HTTP 接口、查看页、内容服务
internal/skillpack/   技能打包与接入提示词
web/admin/            管理后台（Preact + htm，无需构建）
web/viewer/           查看页、历史、对比、源码页与 Markdown 阅读主题
web/lib/              内置的第三方前端库（固定版本，见 VERSIONS.txt）和页面运行库 art.js
skill/artifact/       技能本体
demos/                连接的示例 artifact，python3 demos/publish.py 发布
test/                 页面运行库的测试（node --test）
```
