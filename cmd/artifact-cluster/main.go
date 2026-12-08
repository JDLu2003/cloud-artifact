// Command artifact-cluster 把 vps-cluster 的复制、选主、转发和备份提供给 Rust 版 artifactd。
//
// 它由 artifactd 启动，只做转接，不含业务逻辑：
//   - 状态机的执行、快照和恢复都回调 artifactd（-app 指定的 Unix socket）；
//   - artifactd 经 -listen 指定的 Unix socket 提交批次、查询状态、把请求转给写节点、访问其他机器；
//   - 其他机器转来的请求和文件读写原样交给 artifactd。
//
// 标准输入关闭（artifactd 退出，包括被强制结束）时随之退出。
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/JDLu2003/vps-cluster"
	"github.com/JDLu2003/vps-cluster/backup"
	"github.com/JDLu2003/vps-cluster/s3"
)

// app 是到 artifactd 的 HTTP 客户端（经 Unix socket）。
type app struct{ c *http.Client }

func newApp(sock string) *app {
	tr := &http.Transport{DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, "unix", sock)
	}}
	return &app{c: &http.Client{Transport: tr}}
}

func (a *app) do(method, path string, body io.Reader) (int, []byte, error) {
	req, _ := http.NewRequest(method, "http://artifactd"+path, body)
	resp, err := a.c.Do(req)
	if err != nil {
		return 0, nil, err
	}
	defer resp.Body.Close()
	b, err := io.ReadAll(resp.Body)
	return resp.StatusCode, b, err
}

// must 用于状态机：artifactd 不可用时无法保证副本一致，直接退出。
func (a *app) must(method, path string, body io.Reader) (int, []byte) {
	code, b, err := a.do(method, path, body)
	if err != nil || code >= 500 {
		log.Fatalf("artifactd %s %s 失败：%v %s", method, path, err, b)
	}
	return code, b
}

// proxy 把请求原样交给 artifactd 的 path 前缀下，流式返回。
func (a *app) proxy(prefix string, header func(*http.Request, *httputil.ProxyRequest)) http.Handler {
	return &httputil.ReverseProxy{
		Transport:     a.c.Transport,
		FlushInterval: -1,
		Rewrite: func(pr *httputil.ProxyRequest) {
			pr.Out.URL.Scheme, pr.Out.URL.Host = "http", "artifactd"
			pr.Out.URL.Path, pr.Out.URL.RawPath = prefix+pr.In.URL.Path, ""
			if header != nil {
				header(pr.In, pr)
			}
		},
	}
}

// fsm 是 vps-cluster 的状态机，全部委托给 artifactd 的控制库。
type fsm struct{ *app }

func (f fsm) Apply(pos uint64, cmd []byte) ([]byte, error) {
	code, b := f.must("POST", "/fsm/apply?pos="+strconv.FormatUint(pos, 10), bytes.NewReader(cmd))
	if code != http.StatusOK {
		return nil, errors.New(string(b))
	}
	return b, nil
}

func (f fsm) Applied() uint64 {
	_, b := f.must("GET", "/fsm/applied", nil)
	n, _ := strconv.ParseUint(strings.TrimSpace(string(b)), 10, 64)
	return n
}

func (f fsm) Snapshot(w io.Writer) error { return f.copyTo(w, "/fsm/snapshot") }

func (f fsm) Restore(r io.Reader) error {
	_, _ = f.must("POST", "/fsm/restore", r)
	return nil
}

func (a *app) copyTo(w io.Writer, path string) error {
	resp, err := a.c.Get("http://artifactd" + path)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("artifactd %s：HTTP %d", path, resp.StatusCode)
	}
	_, err = io.Copy(w, resp.Body)
	return err
}

// runtimeData 是本机的运行库，用于备份和恢复。
type runtimeData struct{ *app }

func (d runtimeData) Snapshot(w io.Writer) error { return d.copyTo(w, "/runtime/snapshot") }

func (d runtimeData) written() string {
	_, b, _ := d.do("GET", "/runtime/written", nil)
	return string(b)
}

func r2() (s3.Config, bool) {
	c := s3.Config{
		Endpoint: os.Getenv("ARTIFACT_S3_ENDPOINT"), Bucket: os.Getenv("ARTIFACT_S3_BUCKET"),
		AccessKey: os.Getenv("ARTIFACT_S3_ACCESS_KEY"), SecretKey: os.Getenv("ARTIFACT_S3_SECRET_KEY"),
		Region: os.Getenv("ARTIFACT_S3_REGION"), Prefix: os.Getenv("ARTIFACT_S3_PREFIX"),
	}
	return c, c.Valid()
}

// runtimeBackup 定期把运行库备份到 R2；本机成为写节点时先用 R2 上更新的备份恢复。
type runtimeBackup struct {
	data     runtimeData
	isWriter func() bool
	every    time.Duration
	run      *backup.Runner

	mu      sync.Mutex
	saved   string
	checked atomic.Bool
}

func (b *runtimeBackup) ready() bool { return b == nil || b.checked.Load() || !b.isWriter() }

func (b *runtimeBackup) loop(ctx context.Context) {
	last := time.Now()
	for t := time.NewTicker(time.Second); ; {
		b.promote()
		if b.isWriter() && time.Since(last) >= b.every {
			last = time.Now()
			b.save(ctx)
		}
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		}
	}
}

func (b *runtimeBackup) promote() {
	if !b.isWriter() {
		b.checked.Store(false)
		return
	}
	if !b.checked.Load() {
		b.restore()
		b.checked.Store(true) // 恢复失败也放行，免得 R2 故障时运行数据一直不可用
	}
}

func (b *runtimeBackup) save(ctx context.Context) {
	if b == nil || !b.isWriter() {
		return
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	at := b.data.written()
	if at == b.saved {
		return
	}
	key, err := b.run.Now(ctx)
	if err != nil {
		log.Printf("备份运行数据失败：%v", err)
		return
	}
	b.saved = at
	log.Printf("已备份运行数据 %s", key)
}

func (b *runtimeBackup) restore() {
	b.mu.Lock()
	defer b.mu.Unlock()
	cfg, _ := r2()
	c, err := s3.New(cfg)
	if err != nil {
		log.Printf("恢复运行数据：连接 R2 失败：%v", err)
		return
	}
	keys, err := backup.List(c, b.run.Service)
	if err != nil || len(keys) == 0 {
		if err != nil {
			log.Printf("恢复运行数据：列出备份失败：%v", err)
		}
		return
	}
	r, key, err := backup.Fetch(c, b.run.Service, keys[len(keys)-1])
	if err != nil {
		log.Printf("恢复运行数据：下载 %s 失败：%v", key, err)
		return
	}
	code, out := b.data.must("POST", "/runtime/restore", r)
	if code == http.StatusOK && strings.TrimSpace(string(out)) == "1" {
		b.saved = b.data.written()
		log.Printf("已从备份 %s 恢复运行数据", key)
	}
}

func main() {
	appSock := flag.String("app", "", "artifactd 的 Unix socket")
	listen := flag.String("listen", "", "本程序监听的 Unix socket")
	dataDir := flag.String("data", "", "数据目录")
	backupDelay := flag.Duration("backup-delay", time.Minute, "控制库有写入后多久备份")
	backupKeep := flag.Int("backup-keep", 48, "控制库备份保留份数")
	runtimeEvery := flag.Duration("runtime-backup-interval", 24*time.Hour, "运行库备份间隔，0 为不备份")
	runtimeKeep := flag.Int("runtime-backup-keep", 3, "运行库备份保留份数")
	flag.Parse()
	log.SetFlags(0)
	log.SetPrefix("[集群] ")

	a := newApp(*appSock)
	ctx, stop := context.WithCancel(context.Background())
	defer stop()

	var node *cluster.Node
	isWriter := func() bool { return true }
	if seed := strings.TrimSpace(os.Getenv("CLUSTER_SEED")); seed != "" {
		var err error
		if node, err = startCluster(a, *dataDir, seed); err != nil {
			log.Fatalf("启动集群失败：%v", err)
		}
		defer node.Close()
		isWriter = node.IsWriter
	}

	control := &backup.Runner{Service: "artifact", Source: fsm{a}, IsWriter: isWriter, Debounce: *backupDelay, Keep: *backupKeep, Config: r2}
	go control.Run(ctx)
	var rb *runtimeBackup
	if _, ok := r2(); ok && *runtimeEvery > 0 {
		rb = &runtimeBackup{
			data: runtimeData{a}, isWriter: isWriter, every: *runtimeEvery,
			run: &backup.Runner{Service: "artifact-runtime", Source: runtimeData{a}, Keep: *runtimeKeep, Config: r2},
		}
		rb.saved = rb.data.written()
		go rb.loop(ctx)
	}

	mux := http.NewServeMux()
	mux.HandleFunc("GET /status", func(w http.ResponseWriter, r *http.Request) {
		st := map[string]any{"cluster": node != nil, "writer": isWriter(), "ready": true, "runtime_ready": rb.ready()}
		if node != nil {
			in := node.Info()
			st["ready"] = in.Role != "joining" && (node.IsWriter() || fsm{a}.Applied() > 0)
			st["raft"] = in.Mode == cluster.ModeRaft
			st["peers"] = peers(in)
			st["role"] = in.Role
		}
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(st)
	})
	mux.HandleFunc("POST /backup/changed", func(w http.ResponseWriter, r *http.Request) { control.Changed() })
	mux.HandleFunc("POST /backup/final", func(w http.ResponseWriter, r *http.Request) {
		c, cancel := context.WithTimeout(r.Context(), 20*time.Second)
		defer cancel()
		rb.save(c)
	})
	if node != nil {
		mux.HandleFunc("POST /apply", func(w http.ResponseWriter, r *http.Request) {
			cmd, _ := io.ReadAll(r.Body)
			out, err := node.Apply(r.Context(), cmd)
			var ae *cluster.AppError
			switch {
			case errors.As(err, &ae):
				http.Error(w, ae.Msg, http.StatusUnprocessableEntity)
			case err != nil:
				http.Error(w, err.Error(), http.StatusServiceUnavailable)
			default:
				w.Write(out)
			}
		})
		mux.HandleFunc("/forward/", func(w http.ResponseWriter, r *http.Request) {
			r2 := r.Clone(r.Context())
			r2.URL.Path, r2.URL.RawPath = strings.TrimPrefix(r.URL.Path, "/forward"), ""
			r2.RequestURI = r2.URL.RequestURI()
			node.ProxyToWriter(w, r2, r.Header.Get("X-Artifact-Client-IP"))
		})
		mux.HandleFunc("/peer/{addr}/{path...}", func(w http.ResponseWriter, r *http.Request) {
			target := &url.URL{Scheme: "https", Host: r.PathValue("addr")}
			path := "/_app/" + r.PathValue("path")
			(&httputil.ReverseProxy{
				Transport: node.HTTPClient().Transport,
				Rewrite: func(pr *httputil.ProxyRequest) {
					pr.SetURL(target)
					pr.Out.URL.Path, pr.Out.URL.RawPath = path, ""
				},
			}).ServeHTTP(w, r)
		})
	}

	_ = os.Remove(*listen)
	l, err := net.Listen("unix", *listen)
	if err != nil {
		log.Fatalf("监听 %s 失败：%v", *listen, err)
	}
	go http.Serve(l, mux)

	// artifactd 退出时标准输入关闭
	io.Copy(io.Discard, os.Stdin)
	stop()
}

func startCluster(a *app, dataDir, seed string) (*cluster.Node, error) {
	host := strings.TrimSpace(os.Getenv("PUBLIC_HOST"))
	port := strings.TrimSpace(os.Getenv("CLUSTER_PORT"))
	if port == "" {
		port = "7947"
	}
	if host == "" {
		return nil, errors.New("集群模式需要 PUBLIC_HOST")
	}
	var peers []string
	for _, p := range strings.Split(os.Getenv("CLUSTER_PEERS"), ",") {
		if p = strings.TrimSpace(p); p != "" {
			peers = append(peers, p)
		}
	}
	n, err := cluster.Start(cluster.Config{
		Service: "artifact", NodeID: strings.TrimSpace(os.Getenv("NODE_ID")),
		Advertise: net.JoinHostPort(host, port), Listen: ":" + port,
		DataDir: filepath.Join(dataDir, "cluster"), FSM: fsm{a}, Seed: seed, Peers: peers,
		Logf: log.Printf,
	})
	if err != nil {
		return nil, err
	}
	// 其他机器转来的请求：标明已转发和入口机器看到的客户端 IP
	n.SetForwardHandler(a.proxy("/fwd", func(in *http.Request, pr *httputil.ProxyRequest) {
		ip, _, _ := net.SplitHostPort(in.RemoteAddr)
		pr.Out.Header.Set("X-Artifact-Client-IP", ip)
	}))
	// 其他机器读写本机文件
	n.Handle("/blob/", a.proxy("", nil))
	return n, nil
}

// peers 返回除本机外的成员地址，写节点排在最前。
func peers(in cluster.Info) []string {
	out := []string{}
	for _, m := range in.Members {
		switch m.ID {
		case in.NodeID:
		case in.Writer:
			out = append([]string{m.Addr}, out...)
		default:
			out = append(out, m.Addr)
		}
	}
	return out
}
