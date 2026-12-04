package httpapi

// 运行数据接口：页面（经查看页，用登录会话或访客 cookie）和 agent（用 API Key）共用。

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"time"

	"vps-artifact/internal/artifact"
	"vps-artifact/internal/auth"
	"vps-artifact/internal/decl"
	"vps-artifact/internal/runtime"
	"vps-artifact/internal/store"
)

const guestTTL = 180 * 24 * time.Hour

func guestCookieName(id string) string { return "artg_" + id }

// guestToken 返回这个 artifact 的访客令牌（cookie）；没有时返回空串。
func (s *Server) guestToken(r *http.Request, id string) string {
	c, err := r.Cookie(guestCookieName(id))
	if err != nil {
		return ""
	}
	return c.Value
}

// rtReq 是一次运行数据请求的上下文。
type rtReq struct {
	art    *store.Artifact
	who    runtime.Who
	user   *store.User
	guest  string // 访客令牌
	invite string // 读取时附带的邀请令牌
	agent  bool
}

// refresh 重新计算身份（参与者变化后调用）。
func (q *rtReq) refresh(s *Server) {
	if a, err := s.Store.ArtifactByID(q.art.ID); err == nil {
		q.art = a
	}
	switch {
	case q.user != nil:
		via := "page"
		if q.agent {
			via = "agent"
		}
		q.who = s.RT.UserWho(q.art, q.user, via)
	case q.guest != "":
		if w, ok := s.RT.GuestWho(q.art, auth.HashToken(q.guest)); ok {
			q.who = w
		} else {
			q.who = runtime.AnonWho(q.art, "page")
		}
	default:
		q.who = runtime.AnonWho(q.art, "page")
	}
	if !runtime.CanView(q.who) && q.invite != "" && s.validInviteToken(q.art, q.invite) {
		q.who.Role = decl.Reader // 持有效邀请、还没加入的人可以先看
	}
}

type rtHandler func(w http.ResponseWriter, r *http.Request, q *rtReq)

// withRuntime 解析身份：API Key（agent）→ 登录会话 → 访客 cookie → 读者。
// 浏览器的修改请求要求同源，并校验 CSRF 令牌。
func (s *Server) withRuntime(h rtHandler) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		art, err := s.Store.ArtifactByID(r.PathValue("id"))
		if err != nil {
			writeErr(w, &artifact.Error{Status: 404, Code: "not_found", Msg: "artifact " + r.PathValue("id") + " 不存在"})
			return
		}
		q := &rtReq{art: art}
		write := r.Method != http.MethodGet && r.Method != http.MethodHead
		if bearer(r) != "" {
			a, ok := s.keyActor(w, r)
			if !ok {
				return
			}
			q.user, q.agent = a.User, true
		} else {
			u, sess := s.sessionUser(r)
			secret := sess
			if u != nil {
				q.user = u
			} else if g := s.guestToken(r, art.ID); g != "" {
				q.guest, secret = g, g
			}
			if write {
				if !s.sameOrigin(r) {
					writeErr(w, &artifact.Error{Status: 403, Code: "bad_origin", Msg: "请求来源不被允许"})
					return
				}
				if secret != "" && !s.Signer.VerifyCSRF(secret, r.Header.Get("X-CSRF-Token")) {
					writeErr(w, &artifact.Error{Status: 403, Code: "bad_csrf", Msg: "页面已过期，请刷新后重试"})
					return
				}
				id := q.guest
				if u != nil {
					id = fmt.Sprint(u.ID)
				}
				if id == "" {
					id = s.clientIP(r)
				}
				if ok, wait := s.Limiter.Allow("rt:"+id, 240); !ok {
					w.Header().Set("Retry-After", fmt.Sprint(int(wait.Seconds())+1))
					writeErr(w, &artifact.Error{Status: 429, Code: "rate_limited", Msg: "操作过于频繁，请稍后再试"})
					return
				}
			}
		}
		if !write {
			q.invite = r.Header.Get("X-Art-Invite")
			if q.invite == "" {
				q.invite = r.URL.Query().Get("invite") // EventSource 不能带请求头
			}
		}
		q.refresh(s)
		if !runtime.CanView(q.who) {
			writeErr(w, &artifact.Error{Status: 404, Code: "not_found", Msg: "artifact " + art.ID + " 不存在"})
			return
		}
		h(w, r, q)
	}
}

func (s *Server) rtDescribe(w http.ResponseWriter, r *http.Request, q *rtReq) {
	d, err := s.RT.Describe(q.art, q.who)
	if err != nil {
		writeErr(w, err)
		return
	}
	d["events"] = map[string]string{
		"cli": "art watch " + q.art.ID + " --since <序号>",
		"api": "GET /api/v1/artifacts/" + q.art.ID + "/events?since=<序号>&wait=25",
	}
	writeJSON(w, 200, d)
}

func (s *Server) rtState(w http.ResponseWriter, r *http.Request, q *rtReq) {
	st, err := s.RT.State(q.art, q.who, r.PathValue("name"))
	if err != nil {
		writeErr(w, err)
		return
	}
	writeJSON(w, 200, st)
}

func (s *Server) rtDo(w http.ResponseWriter, r *http.Request, q *rtReq) {
	var body struct {
		Args map[string]any `json:"args"`
		Note string         `json:"note"`
	}
	if r.ContentLength != 0 {
		dec := json.NewDecoder(r.Body)
		if err := dec.Decode(&body); err != nil {
			writeErr(w, badRequest("请求体应为 {\"args\":{…},\"note\":\"说明\"}："+err.Error()))
			return
		}
	}
	if v := r.Header.Get("X-Art-Version"); v != "" && v != strconv.Itoa(q.art.CurrentVersion) {
		writeErr(w, &artifact.Error{Status: 409, Code: "old_version", Msg: fmt.Sprintf("你打开的是历史版本 v%s，连接只能读取。回到当前版本 v%d 再修改", v, q.art.CurrentVersion)})
		return
	}
	res, err := s.RT.Do(r.Context(), q.art, q.who, r.PathValue("name"), r.PathValue("action"), body.Args, body.Note)
	if err != nil {
		writeErr(w, err)
		return
	}
	writeJSON(w, 200, res)
}

// eventJSON 是事件对外的形式。
func eventJSON(e store.Event) map[string]any {
	return map[string]any{
		"seq": e.Seq, "connection": e.Conn, "action": e.Action, "args": e.Args, "result": e.Result,
		"by": map[string]string{"id": e.ByID, "name": e.ByName}, "via": e.Via, "note": e.Note, "at": e.TS,
	}
}

func (s *Server) visibleEvent(q *rtReq, e store.Event) bool {
	return s.RT.CanReadConn(q.art, e.Conn, q.who)
}

// rtEvents 按序号续读事件；wait>0 时没有新事件就等待（长轮询）。
func (s *Server) rtEvents(w http.ResponseWriter, r *http.Request, q *rtReq) {
	since, _ := strconv.ParseInt(r.URL.Query().Get("since"), 10, 64)
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 1000 {
		limit = 200
	}
	wait, _ := strconv.Atoi(r.URL.Query().Get("wait"))
	if wait > 55 {
		wait = 55
	}
	var sub *runtime.Sub
	if wait > 0 {
		sub = s.RT.Hub.Subscribe(q.art.ID)
		defer s.RT.Hub.Unsubscribe(sub)
		http.NewResponseController(w).SetWriteDeadline(time.Now().Add(time.Duration(wait+10) * time.Second))
	}
	deadline := time.After(time.Duration(wait) * time.Second)
	for {
		evs, err := s.RT.Data.EventsSince(q.art.ID, since, limit)
		if err != nil {
			writeErr(w, err)
			return
		}
		out := []map[string]any{}
		last := since
		gap := len(evs) > 0 && since > 0 && evs[0].Seq > since+1
		for _, e := range evs {
			if e.Conn == "_" {
				q.refresh(s)
			}
			if s.visibleEvent(q, e) {
				out = append(out, eventJSON(e))
			}
			last = e.Seq
		}
		if len(evs) > 0 || sub == nil {
			writeJSON(w, 200, map[string]any{"events": out, "last_seq": last, "more": len(evs) == limit, "gap": gap})
			return
		}
		select {
		case <-sub.C:
		case <-deadline:
			writeJSON(w, 200, map[string]any{"events": out, "last_seq": last, "more": false, "gap": false})
			return
		case <-r.Context().Done():
			return
		}
	}
}

var streams = struct {
	sync.Mutex
	total int
	byIP  map[string]int
}{byIP: map[string]int{}}

// rtStream 用 Server-Sent Events 推送事件，供查看页转给页面。
func (s *Server) rtStream(w http.ResponseWriter, r *http.Request, q *rtReq) {
	ip := s.clientIP(r)
	streams.Lock()
	if streams.total >= 2000 || streams.byIP[ip] >= 40 {
		streams.Unlock()
		writeErr(w, &artifact.Error{Status: 429, Code: "too_many_streams", Msg: "打开的页面太多，请关闭一些再试"})
		return
	}
	streams.total++
	streams.byIP[ip]++
	streams.Unlock()
	defer func() {
		streams.Lock()
		streams.total--
		if streams.byIP[ip]--; streams.byIP[ip] <= 0 {
			delete(streams.byIP, ip)
		}
		streams.Unlock()
	}()

	rc := http.NewResponseController(w)
	rc.SetWriteDeadline(time.Time{})
	h := w.Header()
	h.Set("Content-Type", "text/event-stream; charset=utf-8")
	h.Set("Cache-Control", "no-store")
	h.Set("X-Accel-Buffering", "no")
	w.WriteHeader(200)

	sub := s.RT.Hub.Subscribe(q.art.ID)
	defer s.RT.Hub.Unsubscribe(sub)
	send := func(event string, v any) bool {
		b, _ := json.Marshal(v)
		if _, err := fmt.Fprintf(w, "event: %s\ndata: %s\n\n", event, b); err != nil {
			return false
		}
		return rc.Flush() == nil
	}
	last, err := s.RT.Data.LastSeq(q.art.ID)
	if err != nil {
		send("closed", map[string]string{"reason": "暂时读不到数据，请稍后刷新"})
		return
	}
	if v := r.URL.Query().Get("since"); v != "" {
		since, _ := strconv.ParseInt(v, 10, 64)
		evs, _ := s.RT.Data.EventsSince(q.art.ID, since, 1000)
		if len(evs) == 1000 || (len(evs) > 0 && since > 0 && evs[0].Seq > since+1) {
			send("resync", map[string]any{"seq": last})
		} else {
			for _, e := range evs {
				if e.Conn == "_" {
					q.refresh(s)
				}
				if s.visibleEvent(q, e) && !send("event", eventJSON(e)) {
					return
				}
			}
		}
	}
	if !send("hello", map[string]any{"seq": last, "version": q.art.CurrentVersion, "me": s.RT.Me(q.art, q.who)}) {
		return
	}
	tick := time.NewTicker(20 * time.Second)
	defer tick.Stop()
	for {
		select {
		case <-r.Context().Done():
			return
		case e := <-sub.C:
			if sub.Lagged() {
				seq, _ := s.RT.Data.LastSeq(q.art.ID)
				if !send("resync", map[string]any{"seq": seq}) {
					return
				}
				continue
			}
			if e.Seq <= last {
				continue
			}
			last = e.Seq
			if e.Conn == "_" {
				q.refresh(s)
				if !runtime.CanView(q.who) {
					send("closed", map[string]string{"reason": "你已不能访问这个 artifact"})
					return
				}
				if !send("me", s.RT.Me(q.art, q.who)) {
					return
				}
			}
			if s.visibleEvent(q, e) && !send("event", eventJSON(e)) {
				return
			}
		case <-tick.C:
			if !s.isWriter() {
				return // 换了写节点：断开，页面重连后由新的写节点推送
			}
			a, err := s.Store.ArtifactByID(q.art.ID)
			if err != nil || a.DeletedAt != nil {
				send("closed", map[string]string{"reason": "artifact 已删除"})
				return
			}
			q.art = a
			if !send("ping", map[string]any{"version": a.CurrentVersion}) {
				return
			}
		}
	}
}

// ---------- 参与者 ----------

func (s *Server) inviteURL(id, token string) string {
	return s.Svc.ViewURL(id) + "?invite=" + url.QueryEscape(token)
}

func (s *Server) rtParticipants(w http.ResponseWriter, r *http.Request, q *rtReq) {
	if q.who.Role != decl.Owner {
		writeErr(w, &artifact.Error{Status: 403, Code: "forbidden", Msg: "只有所有者可以查看参与者"})
		return
	}
	ps, err := s.Store.Participants(q.art.ID)
	if err != nil {
		writeErr(w, err)
		return
	}
	invs, err := s.Store.Invites(q.art.ID)
	if err != nil {
		writeErr(w, err)
		return
	}
	list := []map[string]any{}
	for _, inv := range invs {
		list = append(list, map[string]any{"id": inv.ID, "name": inv.Name, "uses": inv.Uses, "created_at": inv.CreatedAt,
			"url": s.inviteURL(q.art.ID, s.Signer.InviteToken(q.art.ID, inv.ID)), "used_up": inv.Name != "" && inv.Uses > 0})
	}
	writeJSON(w, 200, map[string]any{"owner": q.art.OwnerName, "participants": ps, "invites": list})
}

func (s *Server) rtAddParticipant(w http.ResponseWriter, r *http.Request, q *rtReq) {
	var body struct {
		User  string `json:"user"`
		Role  string `json:"role"`
		Guest bool   `json:"guest"`
		Name  string `json:"name"`
	}
	if err := decodeJSON(r, &body); err != nil {
		writeErr(w, err)
		return
	}
	if body.Guest {
		inv, err := s.RT.CreateInvite(r.Context(), q.art, q.who, body.Name)
		if err != nil {
			writeErr(w, err)
			return
		}
		writeJSON(w, 200, map[string]any{"invite": inv, "url": s.inviteURL(q.art.ID, s.Signer.InviteToken(q.art.ID, inv.ID))})
		return
	}
	if strings.TrimSpace(body.User) == "" {
		writeErr(w, badRequest("请给出 user（账号用户名），或用 {\"guest\":true} 生成访客邀请链接"))
		return
	}
	u, err := s.Store.UserByName(body.User)
	if err != nil {
		writeErr(w, &artifact.Error{Status: 404, Code: "no_user", Msg: "没有账号 " + body.User})
		return
	}
	if body.Role == "" {
		body.Role = decl.Member
	}
	p, err := s.RT.AddUser(r.Context(), q.art, q.who, u, body.Role)
	if err != nil {
		writeErr(w, err)
		return
	}
	writeJSON(w, 200, map[string]any{"participant": p})
}

func (s *Server) rtRemoveParticipant(w http.ResponseWriter, r *http.Request, q *rtReq) {
	if err := s.RT.Remove(r.Context(), q.art, q.who, r.PathValue("pid")); err != nil {
		writeErr(w, err)
		return
	}
	writeJSON(w, 200, map[string]any{"ok": true})
}

func (s *Server) rtRevokeInvite(w http.ResponseWriter, r *http.Request, q *rtReq) {
	if err := s.RT.RevokeInvite(r.Context(), q.art, q.who, r.PathValue("inv")); err != nil {
		writeErr(w, err)
		return
	}
	writeJSON(w, 200, map[string]any{"ok": true})
}

// rtJoin 凭邀请加入：登录用户以账号加入；否则创建访客并写入 cookie。
func (s *Server) rtJoin(w http.ResponseWriter, r *http.Request) {
	if !s.sameOrigin(r) {
		writeErr(w, &artifact.Error{Status: 403, Code: "bad_origin", Msg: "请求来源不被允许"})
		return
	}
	if ok, _ := s.Limiter.Allow("join:"+s.clientIP(r), 30); !ok {
		writeErr(w, &artifact.Error{Status: 429, Code: "rate_limited", Msg: "尝试过于频繁，请稍后再试"})
		return
	}
	art, err := s.Store.ArtifactByID(r.PathValue("id"))
	if err != nil {
		writeErr(w, &artifact.Error{Status: 404, Code: "not_found", Msg: "artifact 不存在"})
		return
	}
	var body struct {
		Invite string `json:"invite"`
		Name   string `json:"name"`
	}
	if err := decodeJSON(r, &body); err != nil {
		writeErr(w, err)
		return
	}
	invID, ok := s.Signer.VerifyInvite(art.ID, body.Invite)
	var inv *store.Invite
	if ok {
		inv, err = s.Store.InviteByID(art.ID, invID)
	}
	if !ok || err != nil {
		writeErr(w, &artifact.Error{Status: 404, Code: "bad_invite", Msg: "邀请链接无效或已被作废，请所有者重新发一个"})
		return
	}
	u, sess := s.sessionUser(r)
	if u == nil {
		if g := s.guestToken(r, art.ID); g != "" {
			if who, ok := s.RT.GuestWho(art, auth.HashToken(g)); ok {
				writeJSON(w, 200, map[string]any{"me": s.RT.Me(art, who), "csrf": s.Signer.CSRFToken(g)})
				return
			}
		}
	}
	who, tok, err := s.RT.Join(r.Context(), art, inv, u, body.Name)
	if err != nil {
		writeErr(w, err)
		return
	}
	secret := sess
	if tok != "" {
		http.SetCookie(w, &http.Cookie{Name: guestCookieName(art.ID), Value: tok, Path: "/", Expires: time.Now().Add(guestTTL),
			HttpOnly: true, Secure: s.isHTTPS(r), SameSite: http.SameSiteLaxMode})
		secret = tok
	}
	writeJSON(w, 200, map[string]any{"me": s.RT.Me(art, who), "csrf": s.Signer.CSRFToken(secret)})
}

// ---------- agent 的收件箱 ----------

// apiInbox 汇总调用者名下所有 artifact 里未完成的交付事项；wait>0 时没有就等待新的交付。
func (s *Server) apiInbox(w http.ResponseWriter, r *http.Request, a artifact.Actor) {
	wait, _ := strconv.Atoi(r.URL.Query().Get("wait"))
	if wait > 55 {
		wait = 55
	}
	var sub *runtime.Sub
	if wait > 0 {
		sub = s.RT.Hub.Subscribe("")
		defer s.RT.Hub.Unsubscribe(sub)
		http.NewResponseController(w).SetWriteDeadline(time.Now().Add(time.Duration(wait+10) * time.Second))
	}
	deadline := time.After(time.Duration(wait) * time.Second)
	for {
		items, err := s.RT.Inbox(a.User.ID, 100)
		if err != nil {
			writeErr(w, err)
			return
		}
		if len(items) > 0 || sub == nil {
			out := []map[string]any{}
			for i := range items {
				it := runtime.Item(&items[i].Record)
				it["artifact"], it["title"], it["connection"] = items[i].ArtifactID, items[i].Title, items[i].Conn
				it["url"] = s.Svc.ViewURL(items[i].ArtifactID)
				it["done"] = fmt.Sprintf(`art do %s %s.done '{"id":%d,"reply":"做了什么"}'`, items[i].ArtifactID, items[i].Conn, items[i].ID)
				out = append(out, it)
			}
			writeJSON(w, 200, map[string]any{"items": out})
			return
		}
		select {
		case <-sub.C:
		case <-deadline:
			writeJSON(w, 200, map[string]any{"items": []any{}})
			return
		case <-r.Context().Done():
			return
		}
	}
}
