package httpapi

import (
	"bufio"
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/cookiejar"
	"net/url"
	"strings"
	"testing"
	"time"
)

const collabDecl = `{"connections":{"tasks":"store","wall":{"use":"store","do":{"add":"guest","remove":"author"}},"inbox":"inbox"}}`

func (e *env) publishCollab(t *testing.T, vis string) string {
	t.Helper()
	r, out := e.call(t, "POST", "/api/v1/artifacts", e.key, map[string]any{
		"visibility": vis,
		"files": map[string]any{
			"index.html":    `<title>协作</title><script src="/_lib/art.js"></script><art-list connection="tasks"></art-list>`,
			"artifact.json": collabDecl,
		},
	})
	if r.StatusCode != 201 {
		t.Fatalf("create: %d %v", r.StatusCode, out)
	}
	return out["id"].(string)
}

// browser 是带 cookie 的浏览器客户端，修改请求带上 Origin 和 CSRF 令牌。
type browser struct {
	c    *http.Client
	base string
	csrf string
}

func newBrowser(e *env) *browser {
	jar, _ := cookiejar.New(nil)
	return &browser{c: &http.Client{Jar: jar}, base: e.ts.URL}
}

func (b *browser) do(t *testing.T, method, path string, body any) (int, map[string]any) {
	t.Helper()
	var rd *bytes.Reader
	if body != nil {
		raw, _ := json.Marshal(body)
		rd = bytes.NewReader(raw)
	} else {
		rd = bytes.NewReader(nil)
	}
	req, _ := http.NewRequest(method, b.base+path, rd)
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Origin", b.base)
	if b.csrf != "" {
		req.Header.Set("X-CSRF-Token", b.csrf)
	}
	resp, err := b.c.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	var out map[string]any
	json.NewDecoder(resp.Body).Decode(&out)
	return resp.StatusCode, out
}

func TestRuntimeAgentFlow(t *testing.T) {
	e := setup(t)
	id := e.publishCollab(t, "unlisted")
	base := "/api/v1/artifacts/" + id

	r, d := e.call(t, "GET", base+"/connections", e.key, nil)
	if r.StatusCode != 200 || len(d["connections"].([]any)) != 3 || d["me"].(map[string]any)["role"] != "owner" {
		t.Fatalf("describe: %d %v", r.StatusCode, d)
	}
	r, out := e.call(t, "POST", base+"/connections/tasks/add", e.key, map[string]any{"args": map[string]any{"title": "校对"}, "note": "agent 新增"})
	if r.StatusCode != 200 || out["seq"].(float64) != 1 {
		t.Fatalf("do: %d %v", r.StatusCode, out)
	}
	r, out = e.call(t, "POST", base+"/connections/tasks/ad", e.key, map[string]any{"args": map[string]any{}})
	if r.StatusCode != 404 || !strings.Contains(out["error"].(map[string]any)["message"].(string), "最接近的是 add") {
		t.Fatalf("typo: %d %v", r.StatusCode, out)
	}
	_, st := e.call(t, "GET", base+"/connections/tasks", e.key, nil)
	if items := st["items"].([]any); len(items) != 1 || items[0].(map[string]any)["title"] != "校对" {
		t.Fatalf("state %v", st)
	}
	_, ev := e.call(t, "GET", base+"/events?since=0", e.key, nil)
	evs := ev["events"].([]any)
	if len(evs) != 1 || evs[0].(map[string]any)["via"] != "agent" || evs[0].(map[string]any)["note"] != "agent 新增" {
		t.Fatalf("events %v", ev)
	}

	// 长轮询：等待期间发生的动作会立即返回
	done := make(chan map[string]any, 1)
	go func() {
		_, ev := e.call(t, "GET", base+"/events?since=1&wait=10", e.key, nil)
		done <- ev
	}()
	time.Sleep(200 * time.Millisecond)
	e.call(t, "POST", base+"/connections/inbox/deliver", e.key, map[string]any{"args": map[string]any{"text": "按意见修改"}})
	select {
	case ev := <-done:
		if evs := ev["events"].([]any); len(evs) != 1 || evs[0].(map[string]any)["action"] != "deliver" {
			t.Fatalf("long poll %v", ev)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("long poll did not return")
	}
	_, in := e.call(t, "GET", "/api/v1/inbox", e.key, nil)
	if items := in["items"].([]any); len(items) != 1 || !strings.Contains(items[0].(map[string]any)["done"].(string), "inbox.done") {
		t.Fatalf("inbox %v", in)
	}

	// 声明写错时拒绝发布
	r, out = e.call(t, "PUT", "/api/v1/artifacts/"+id, e.key, map[string]any{"files": map[string]any{"index.html": "<title>x</title>", "artifact.json": `{"connections":{"tasks":"stor"}}`}})
	if r.StatusCode != 400 || !strings.Contains(out["error"].(map[string]any)["message"].(string), "最接近的是 store") {
		t.Fatalf("bad declaration: %d %v", r.StatusCode, out)
	}
	// 检查接口报出未声明的连接
	_, ck := e.call(t, "POST", "/api/v1/check", e.key, map[string]any{"files": map[string]any{
		"index.html": `<title>x</title><script src="/_lib/art.js"></script><art-list connection="todo"></art-list>`, "artifact.json": collabDecl}})
	if !strings.Contains(mustJSON(ck), "unknown-connection") {
		t.Fatalf("check %v", ck)
	}
}

func mustJSON(v any) string { b, _ := json.Marshal(v); return string(b) }

func TestRuntimeGuestAndStream(t *testing.T) {
	e := setup(t)
	id := e.publishCollab(t, "private")
	base := "/api/v1/artifacts/" + id

	// 私有：外人打不开查看页，也读不到数据
	g := newBrowser(e)
	if code, _ := g.do(t, "GET", base+"/connections/tasks", nil); code != 404 {
		t.Fatalf("outsider read private: %d", code)
	}
	_, inv := e.call(t, "POST", base+"/participants", e.key, map[string]any{"guest": true})
	link := inv["url"].(string)
	u, _ := url.Parse(link)
	token := u.Query().Get("invite")
	resp, err := g.c.Get(e.ts.URL + "/a/" + id + "?invite=" + url.QueryEscape(token))
	if err != nil || resp.StatusCode != 200 {
		t.Fatalf("invite should open private view: %v %d", err, resp.StatusCode)
	}
	resp.Body.Close()

	// 加入：没有 Origin 拒绝；有名字才能加入
	req, _ := http.NewRequest("POST", e.ts.URL+base+"/join", strings.NewReader(`{"invite":"`+token+`","name":"小王"}`))
	req.Header.Set("Origin", "https://evil.example")
	if r, _ := g.c.Do(req); r.StatusCode != 403 {
		t.Fatalf("cross-site join: %d", r.StatusCode)
	}
	code, out := g.do(t, "POST", base+"/join", map[string]any{"invite": token, "name": "小王"})
	if code != 200 || out["me"].(map[string]any)["role"] != "guest" {
		t.Fatalf("join: %d %v", code, out)
	}
	g.csrf = out["csrf"].(string)

	// 推送：访客打开 stream，所有者用 agent 写入
	sreq, _ := http.NewRequest("GET", e.ts.URL+base+"/stream", nil)
	sresp, err := g.c.Do(sreq)
	if err != nil || sresp.StatusCode != 200 {
		t.Fatalf("stream: %v", err)
	}
	defer sresp.Body.Close()
	lines := make(chan string, 64)
	go func() {
		sc := bufio.NewScanner(sresp.Body)
		for sc.Scan() {
			lines <- sc.Text()
		}
		close(lines)
	}()
	waitFor := func(want string) {
		t.Helper()
		deadline := time.After(5 * time.Second)
		for {
			select {
			case l, ok := <-lines:
				if !ok {
					t.Fatalf("stream closed before %q", want)
				}
				if strings.Contains(l, want) {
					return
				}
			case <-deadline:
				t.Fatalf("stream: no %q", want)
			}
		}
	}
	waitFor("event: hello")
	e.call(t, "POST", base+"/connections/tasks/add", e.key, map[string]any{"args": map[string]any{"title": "推送给访客"}})
	waitFor("推送给访客")
	// 访客读不到收件箱，事件也不会推给访客
	e.call(t, "POST", base+"/connections/inbox/deliver", e.key, map[string]any{"args": map[string]any{"text": "机密交付"}})
	e.call(t, "POST", base+"/connections/tasks/add", e.key, map[string]any{"args": map[string]any{"title": "之后的任务"}})
	deadline := time.After(5 * time.Second)
	for got := false; !got; {
		select {
		case l := <-lines:
			if strings.Contains(l, "机密交付") {
				t.Fatal("guest received inbox event")
			}
			got = strings.Contains(l, "之后的任务")
		case <-deadline:
			t.Fatal("stream stalled")
		}
	}

	// 访客写留言墙；不带 CSRF 被拒
	csrf := g.csrf
	g.csrf = ""
	if code, _ := g.do(t, "POST", base+"/connections/wall/add", map[string]any{"args": map[string]any{"text": "x"}}); code != 403 {
		t.Fatalf("missing csrf: %d", code)
	}
	g.csrf = csrf
	if code, out := g.do(t, "POST", base+"/connections/wall/add", map[string]any{"args": map[string]any{"text": "访客留言"}}); code != 200 {
		t.Fatalf("guest add: %d %v", code, out)
	}
	if code, _ := g.do(t, "POST", base+"/connections/tasks/add", map[string]any{"args": map[string]any{"title": "x"}}); code != 403 {
		t.Fatalf("guest add to member-only: %d", code)
	}

	// 移除访客后令牌失效
	_, ps := e.call(t, "GET", base+"/participants", e.key, nil)
	pid := ps["participants"].([]any)[0].(map[string]any)["id"].(string)
	e.call(t, "DELETE", base+"/participants/"+url.PathEscape(pid), e.key, nil)
	if code, _ := g.do(t, "GET", base+"/connections/tasks", nil); code != 404 {
		t.Fatalf("removed guest can still read: %d", code)
	}
}

func TestRuntimeDataPath(t *testing.T) {
	for p, want := range map[string]bool{
		"/api/v1/inbox":                              true,
		"/api/v1/artifacts/A1/connections":           true,
		"/api/v1/artifacts/A1/connections/tasks":     true,
		"/api/v1/artifacts/A1/connections/tasks/add": true,
		"/api/v1/artifacts/A1/events":                true,
		"/api/v1/artifacts/A1/stream":                true,
		"/api/v1/artifacts/A1/participants":          false,
		"/api/v1/artifacts/A1":                       false,
		"/api/v1/artifacts/A1/versions":              false,
		"/a/A1":                                      false,
		"/api/v1/artifacts/A1/connectionsx":          false,
	} {
		if got := RuntimeDataPath(p); got != want {
			t.Errorf("RuntimeDataPath(%q) = %v", p, got)
		}
	}
}
