# 部署

## 选择构建方式

| 场景 | 做法 |
|---|---|
| 服务器内存 ≥ 2 GB | `docker compose up -d --build`，在容器里编译 |
| 服务器内存 < 2 GB | 直接使用 CI 构建的镜像 `ghcr.io/jdlu2003/cloud-artifact:latest`，无需本机编译 |
| 不用 Docker | `make build` 后直接运行 `bin/artifactd serve`，用 systemd 托管 |

镜像里有两个程序：Rust 写的服务 `artifactd`，和它启动的 Go 边车 `artifact-cluster`（多机复制、转发和备份）。编译 Rust（含 SQLite 的 C 源码，开启链接期优化）峰值内存约 1 GB，首次编译需要几分钟。在 1 GB 内存、没有 swap 的机器上编译，可能触发 OOM，连带影响同机的其他服务。

小内存服务器也可以在别的机器上运行 `make linux`（需要 Docker buildx），把生成的 `bin/linux_<架构>/` 拷到服务器的项目目录，再把 `ARTIFACT_DOCKERFILE` 设为 `Dockerfile.prebuilt` 构建镜像。

## 环境变量

| 变量 | 默认值 | 说明 |
|---|---|---|
| `ARTIFACT_PUBLIC_URL` | `http://localhost:8790` | 对外地址。链接、技能包、提示词都用它，必须改 |
| `ARTIFACT_PORT` | `8790` | 监听端口（容器内固定 8790） |
| `ARTIFACT_HOST_PORT` | `8790` | compose 映射到宿主机的端口 |
| `ARTIFACT_DATA_DIR` | `./data` | 数据目录（容器内 `/data`） |
| `ARTIFACT_ADMIN_USER` | `admin` | 首次启动创建的管理员 |
| `ARTIFACT_ADMIN_PASSWORD` | 空 | 留空则随机生成，只在首次启动日志里出现 |
| `ARTIFACT_MIN_FREE_DISK_MB` | `300` | 磁盘剩余低于此值时拒绝写入 |
| `ARTIFACT_MAX_BODY_MB` | `64` | 单个请求体上限 |
| `ARTIFACT_TRUST_PROXY` | `false` | 在反向代理后面时设为 `true` |
| `ARTIFACT_CONTENT_ORIGIN` | 空 | artifact 内容使用的独立源（见下文） |
| `ARTIFACT_SECRET` | 空 | 签名密钥；留空则自动生成并存在数据库里 |
| `ARTIFACT_LINT_RULES` | 空 | 自定义检查规则的目录，叠加在内置规则上，见 [lint-rules.md](lint-rules.md) |

## 资源限制

`docker-compose.yml` 默认限制容器内存 256 MB、CPU 1 核，并给 Go 边车设置 `GOMEMLIMIT=200MiB`，让它在接近上限前主动回收内存。日志按 10 MB 轮转，最多 3 个文件。

服务和边车合计常驻内存十几 MB。主要的增长来自同时处理的大文件上传，单个请求体上限由 `ARTIFACT_MAX_BODY_MB` 控制。

## 加上 HTTPS

以 Caddy 为例，域名 `artifact.example.com` 已解析到服务器：

```
artifact.example.com {
    reverse_proxy 127.0.0.1:8790
}
```

`.env` 中：

```
ARTIFACT_PUBLIC_URL=https://artifact.example.com
ARTIFACT_TRUST_PROXY=true
ARTIFACT_HOST_PORT=127.0.0.1:8790
```

修改 `ARTIFACT_PUBLIC_URL` 后，已安装技能的 agent 需要重新运行一次 `setup`（或手动修改 `~/.config/artifact/config.json` 里的 `server`）。

nginx 需要额外设置 `client_max_body_size 64m;`，并传递 `X-Forwarded-For` 和 `X-Forwarded-Proto`。

## 独立的内容源（可选）

默认情况下，artifact 内容和后台在同一个源下，依靠 CSP sandbox 隔离。想要更彻底的隔离，可以给内容单独配置一个域名，指向同一个服务：

```
ARTIFACT_CONTENT_ORIGIN=https://usercontent.example.com
```

服务会把内容地址生成到这个域名下，后台和查看页的 iframe 也会相应放行。

## 防火墙

只需要开放 `ARTIFACT_HOST_PORT`。如果用了反向代理，把端口绑定在 `127.0.0.1` 上，只开放 80/443。

## 从旧版本升级

```bash
git pull
docker compose up -d --build
```

数据库迁移在启动时自动执行，升级前建议先备份（见 README）。

## 使用对象存储（Cloudflare R2 等 S3 兼容服务）

在 `.env` 中设置 `ARTIFACT_S3_*`（见 `.env.example`）后，artifact 的文件改存对象存储，SQLite 数据库仍在本机 `data/`，需要照常备份。

对象按 artifact 组织，每个版本是一份完整快照：

```
<artifact_id>/v<版本号>/<文件路径>
例：kP3xQ9aB2c/v3/index.html
    kP3xQ9aB2c/v3/css/app.css
```

数据库只记录标题、版本、权限等元数据；没有数据库时对象仍可在存储里直接浏览，但页面的标题、可见性等信息会丢，所以数据库要备份。未配置 `ARTIFACT_S3_BUCKET` 时同样的布局写在本机 `data/blobs/` 下。

从旧版（按 sha256 拆分的 `data/blobs/ab/cdef…`）迁移：

1. 在 `.env` 写入 `ARTIFACT_S3_*`，先备份数据库：`artifactd backup /data/pre-migrate.db`。
2. `docker compose run --rm artifact migrate-blobs`：按数据库里的版本记录，把文件校验 sha256 后写到新布局，已存在的会跳过，可重复执行。
3. `docker compose up -d` 重启服务，确认页面都能打开。
4. `docker compose run --rm artifact migrate-blobs --purge-legacy`：再补一遍增量，并删除对象存储里旧布局的对象。确认无误后再删本机旧的 `data/blobs/`。

R2 的 API 令牌需要对该存储桶有「对象读和写」权限。Access Key 与 Secret Key 在 Cloudflare 控制台的 R2 → 管理 API 令牌里创建。

## 内容直接由 Cloudflare 提供（Worker 读 R2）

文件存在 R2 上时，可以让浏览器直接从 Cloudflare 读取 artifact 内容，完全不经过服务器：`worker/` 是一个绑定 R2 的 Worker，路由与服务器的 `/c/<id>/v<版本>/<令牌>/<路径>` 完全相同，访问规则（令牌、私有、旧版本、回收站）和安全头（CSP 沙箱等）也与服务器一致。

写节点在每次发布、改可见性、删除时，把 Worker 需要的信息写进 R2：`_m/<id>.json`（访问控制）、`_m/<id>/v<版本>.json`（文件清单）、`_r/<id>/v<版本>/<路径>`（包装后的 HTML 和渲染好的 Markdown 页面）、`_m/_settings.json`（CSP 白名单）。另外每小时全量重写一遍访问控制信息作为兜底。

启用步骤（域名已托管在 Cloudflare）：

1. 部署 Worker：`make worker-deploy DOMAIN=content.<域名> BUCKET=<R2 桶名> [PREFIX=<与 ARTIFACT_S3_PREFIX 相同>]`（需要已登录 wrangler，或设置 `CLOUDFLARE_API_TOKEN`）。
2. 设置内容令牌的签名密钥：`docker exec artifact artifactd content-key | (cd worker && npx wrangler secret put CONTENT_KEY -c wrangler.generated.toml)`。这个密钥由主密钥派生，只能签内容令牌，不能用来登录。
3. 为已有的 artifact 补齐分发对象：`docker exec artifact artifactd backfill-render`（可重复执行）。
4. 在 VPS 面板「artifact 额外配置」里加上 `ARTIFACT_CONTENT_ORIGIN=https://content.<域名>`，约 1 分钟后各机器生效。之后查看页里的 iframe 都指向 Worker。

回退：删掉 `ARTIFACT_CONTENT_ORIGIN` 即可恢复由服务器提供内容，R2 上的分发对象不影响服务器。
