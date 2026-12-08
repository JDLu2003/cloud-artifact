# syntax=docker/dockerfile:1
# 镜像里有两个程序：Rust 写的服务 artifactd，和它启动的 Go 边车 artifact-cluster（负责多机复制、转发和备份）。
# 两者都静态链接（musl / 无 CGO），运行阶段只需 alpine。

# 构建阶段都在构建机本身的架构上运行，交叉编译到目标架构，不经模拟器。

# 构建服务：用 zig 作 C 编译器和链接器（SQLite、ring 含 C 代码）
FROM --platform=$BUILDPLATFORM rust:1-alpine AS rust
ARG TARGETARCH
RUN apk add --no-cache musl-dev zig cargo-zigbuild
RUN case "$TARGETARCH" in amd64) t=x86_64 ;; arm64) t=aarch64 ;; *) echo "不支持的架构 $TARGETARCH" >&2; exit 1 ;; esac \
 && echo "$t-unknown-linux-musl" > /target && rustup target add "$(cat /target)"
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/rust/target,id=rust-target-$TARGETARCH \
    cd rust && cargo zigbuild --release --locked -p artifactd --target "$(cat /target)" \
 && install -D "target/$(cat /target)/release/artifactd" /out/artifactd

# 构建边车
FROM --platform=$BUILDPLATFORM golang:1.26-alpine AS go
ARG GOPROXY=https://proxy.golang.org,direct
ARG TARGETARCH
ENV CGO_ENABLED=0 GOFLAGS=-trimpath GOPROXY=${GOPROXY} GOARCH=${TARGETARCH}
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY cmd/artifact-cluster ./cmd/artifact-cluster
RUN go build -ldflags "-s -w" -o /out/artifact-cluster ./cmd/artifact-cluster

# 只导出两个程序，给 Dockerfile.prebuilt 用：make linux
FROM scratch AS bin
COPY --from=rust /out/artifactd /artifactd
COPY --from=go /out/artifact-cluster /artifact-cluster

# 运行阶段
FROM alpine:3.20
RUN apk add --no-cache ca-certificates tzdata su-exec \
 && adduser -D -H -u 10001 artifact \
 && mkdir -p /data && chown artifact:artifact /data
# 边车放在 artifactd 同一目录，artifactd 启动时按这个位置找它
COPY --from=rust /out/artifactd /usr/local/bin/artifactd
COPY --from=go /out/artifact-cluster /usr/local/bin/artifact-cluster
COPY docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
ENV ARTIFACT_DATA_DIR=/data ARTIFACT_PORT=8790 TZ=Asia/Shanghai
# 8790：网页与 API；7947：集群端口（多机时）
EXPOSE 8790 7947
VOLUME /data
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
  CMD wget -qO- http://127.0.0.1:8790/healthz >/dev/null || exit 1
ENTRYPOINT ["docker-entrypoint.sh"]
CMD ["serve"]
