// Package runtime 实现 artifact 的运行数据：按声明文件建立连接，检查权限，执行动作并生成事件。
//
// 页面（经查看页）、agent（经 API Key）都通过这里使用连接。动作在写节点的一个事务里
// 同时写入记录和事件；事件随复制批次到达每台机器后，由 Hub 推送给本机的订阅者。
package runtime

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"vps-artifact/internal/artifact"
	"vps-artifact/internal/blob"
	"vps-artifact/internal/decl"
	"vps-artifact/internal/store"
)

const (
	maxRecordBytes   = 16 << 10
	maxArtifactBytes = 8 << 20
	keepEvents       = 5000
	maxNote          = 500
	maxText          = 4000
)

// Who 是发起请求的身份。PID 为空表示没有加入（读者），只能读取。
type Who struct {
	PID    string `json:"id"`
	Name   string `json:"name"`
	Role   string `json:"role"` // reader | guest | member | owner；空表示不能访问
	Via    string `json:"via"`  // page | agent
	UserID int64  `json:"-"`
}

// Runtime 是运行数据的入口。
type Runtime struct {
	Store *store.Store
	Blobs *blob.Store
	Hub   *Hub
	Now   func() time.Time

	mu    sync.Mutex
	decls map[string]*decl.Decl // 按声明文件的 sha256 缓存
}

func New(st *store.Store, bl *blob.Store) *Runtime {
	return &Runtime{Store: st, Blobs: bl, Hub: NewHub(st), Now: time.Now, decls: map[string]*decl.Decl{}}
}

func errf(status int, code, format string, a ...any) *artifact.Error {
	return &artifact.Error{Status: status, Code: code, Msg: fmt.Sprintf(format, a...)}
}

// Decl 返回 artifact 当前版本的声明；没有声明文件时返回 nil。
func (r *Runtime) Decl(art *store.Artifact) (*decl.Decl, error) {
	vf, err := r.Store.VersionFile(art.ID, art.CurrentVersion, decl.File)
	if errors.Is(err, store.ErrNotFound) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	r.mu.Lock()
	d, ok := r.decls[vf.SHA256]
	r.mu.Unlock()
	if ok {
		return d, nil
	}
	b, err := r.Blobs.Read(vf.SHA256)
	if err != nil {
		return nil, err
	}
	d, err = decl.Parse(b)
	if err != nil {
		return nil, errf(500, "bad_declaration", "%s", err.Error())
	}
	r.mu.Lock()
	if len(r.decls) > 512 {
		r.decls = map[string]*decl.Decl{}
	}
	r.decls[vf.SHA256] = d
	r.mu.Unlock()
	return d, nil
}

// ---------- 身份 ----------

func visible(art *store.Artifact) bool { return art.DeletedAt == nil && art.Visibility != "private" }

// UserWho 计算账号在 artifact 中的身份。管理员按所有者对待。
func (r *Runtime) UserWho(art *store.Artifact, u *store.User, via string) Who {
	if u == nil {
		return AnonWho(art, via)
	}
	name := u.DisplayName
	if name == "" {
		name = u.Name
	}
	if u.IsAdmin() || u.ID == art.OwnerID {
		return Who{PID: store.UserPID(u.ID), Name: name, Role: decl.Owner, Via: via, UserID: u.ID}
	}
	if p, err := r.Store.Participant(art.ID, store.UserPID(u.ID)); err == nil && art.DeletedAt == nil {
		return Who{PID: p.PID, Name: p.Name, Role: p.Role, Via: via, UserID: u.ID}
	}
	w := AnonWho(art, via)
	w.Name, w.UserID = name, u.ID
	return w
}

// GuestWho 按访客令牌计算身份。
func (r *Runtime) GuestWho(art *store.Artifact, tokenHash string) (Who, bool) {
	if art.DeletedAt != nil {
		return Who{}, false
	}
	p, err := r.Store.ParticipantByToken(art.ID, tokenHash)
	if err != nil {
		return Who{}, false
	}
	return Who{PID: p.PID, Name: p.Name, Role: p.Role, Via: "page"}, true
}

// AnonWho 是没有加入的访问者：可见时是读者。
func AnonWho(art *store.Artifact, via string) Who {
	if visible(art) {
		return Who{Role: decl.Reader, Via: via}
	}
	return Who{Via: via}
}

// CanView 判断身份能否打开 artifact。
func CanView(w Who) bool { return decl.Rank(w.Role) > 0 }

// ---------- 读取 ----------

func (r *Runtime) conn(art *store.Artifact, name string) (*decl.Decl, *decl.Conn, error) {
	d, err := r.Decl(art)
	if err != nil {
		return nil, nil, err
	}
	if d == nil {
		return nil, nil, errf(404, "no_connections", "这个 artifact 没有声明连接。在版本里加 %s，例如 {\"connections\":{\"%s\":\"store\"}}", decl.File, name)
	}
	c := d.Conn(name)
	if c == nil {
		return d, nil, errf(404, "no_connection", "没有连接 %s，声明里有 %s%s", name, list(d.Names()), decl.Suggest(name, d.Names()))
	}
	return d, c, nil
}

func list(names []string) string {
	if len(names) == 0 {
		return "（无）"
	}
	return strings.Join(names, "、")
}

func canRead(c *decl.Conn, w Who) bool { return decl.Rank(w.Role) >= decl.Rank(c.Read) }

// CanReadConn 判断身份能否读取某个连接（推送时过滤事件用）。
func (r *Runtime) CanReadConn(art *store.Artifact, name string, w Who) bool {
	if name == "_" {
		return CanView(w)
	}
	_, c, err := r.conn(art, name)
	return err == nil && canRead(c, w)
}

func canDo(c *decl.Conn, action string, w Who) bool {
	need := c.Do[action]
	if w.PID == "" {
		return false
	}
	if need == decl.Author {
		return decl.Rank(w.Role) >= decl.Rank(decl.Guest)
	}
	return decl.Rank(w.Role) >= decl.Rank(need)
}

// Item 把记录转成返回给页面和 agent 的对象：数据字段加上 id、_by、_at、_updated、_key。
func Item(rec *store.Record) map[string]any {
	m := map[string]any{}
	json.Unmarshal(rec.Data, &m)
	m["id"] = rec.ID
	m["_by"] = map[string]string{"id": rec.ByID, "name": rec.ByName}
	m["_at"] = rec.CreatedAt
	m["_updated"] = rec.UpdatedAt
	if rec.Key != nil {
		m["_key"] = *rec.Key
	}
	return m
}

// State 返回连接的状态。me 是保留名字，返回当前身份。
func (r *Runtime) State(art *store.Artifact, w Who, name string) (map[string]any, error) {
	if !CanView(w) {
		return nil, errf(404, "not_found", "artifact %s 不存在", art.ID)
	}
	if name == "me" {
		return r.Me(art, w), nil
	}
	_, c, err := r.conn(art, name)
	if err != nil {
		return nil, err
	}
	if !canRead(c, w) {
		return nil, errf(403, "forbidden", "连接 %s 需要%s才能读取，你是%s", name, decl.RoleZh(c.Read), roleZh(w))
	}
	seq := r.Store.LastSeq(art.ID) // 先取序号再取记录：之后的事件按编号重放，结果一致
	recs, err := r.Store.Records(art.ID, name)
	if err != nil {
		return nil, err
	}
	items := make([]map[string]any, 0, len(recs))
	for i := range recs {
		items = append(items, Item(&recs[i]))
	}
	return map[string]any{"items": items, "seq": seq}, nil
}

func roleZh(w Who) string {
	if w.PID == "" {
		return "读者（还没有加入）"
	}
	return decl.RoleZh(w.Role)
}

// Me 返回身份和它能用的动作。
func (r *Runtime) Me(art *store.Artifact, w Who) map[string]any {
	can := map[string][]string{}
	rules := map[string]map[string]string{}
	read := []string{}
	if d, _ := r.Decl(art); d != nil {
		for _, n := range d.Names() {
			c := d.Conn(n)
			if canRead(c, w) {
				read = append(read, n)
			}
			acts := []string{}
			for _, a := range c.Backend.Actions {
				if canDo(c, a.Name, w) {
					acts = append(acts, a.Name)
				}
			}
			can[n], rules[n] = acts, c.Do
		}
	}
	return map[string]any{"id": w.PID, "name": w.Name, "role": w.Role, "via": w.Via, "joined": w.PID != "", "read": read, "can": can, "rules": rules}
}

// Describe 列出全部连接、状态结构、动作、参数和可直接运行的例子。
func (r *Runtime) Describe(art *store.Artifact, w Who) (map[string]any, error) {
	if !CanView(w) {
		return nil, errf(404, "not_found", "artifact %s 不存在", art.ID)
	}
	d, err := r.Decl(art)
	if err != nil {
		return nil, err
	}
	conns := []map[string]any{}
	for _, n := range d.Names() {
		c := d.Conn(n)
		acts := []map[string]any{}
		for _, a := range c.Backend.Actions {
			acts = append(acts, map[string]any{
				"name": a.Name, "doc": a.Doc, "args": a.Args, "any_fields": a.AnyFields,
				"role": c.Do[a.Name], "can": canDo(c, a.Name, w),
				"cli": fmt.Sprintf("art do %s %s.%s '%s'", art.ID, n, a.Name, a.Example),
				"js":  fmt.Sprintf("await art.connect(%q).do(%q, %s)", n, a.Name, a.Example),
			})
		}
		conns = append(conns, map[string]any{
			"name": n, "use": c.Use, "doc": c.Backend.Doc, "shape": c.Backend.Shape, "state": c.Backend.State,
			"read": c.Read, "can_read": canRead(c, w), "limit": c.Limit, "actions": acts,
		})
	}
	return map[string]any{
		"artifact":    map[string]any{"id": art.ID, "title": art.Title, "version": art.CurrentVersion},
		"me":          r.Me(art, w),
		"connections": conns,
		"last_seq":    r.Store.LastSeq(art.ID),
		"declared":    d != nil,
	}, nil
}

// ---------- 动作 ----------

// Result 是一次动作的结果。
type Result struct {
	Seq    int64          `json:"seq"`
	Result map[string]any `json:"result"`
}

// Do 执行动作。必须在写节点调用（多机时修改类请求已被转发到写节点）。
func (r *Runtime) Do(ctx context.Context, art *store.Artifact, w Who, name, action string, args map[string]any, note string) (*Result, error) {
	if art.DeletedAt != nil {
		return nil, errf(410, "deleted", "artifact %s 在回收站里，恢复后才能修改", art.ID)
	}
	if !CanView(w) {
		return nil, errf(404, "not_found", "artifact %s 不存在", art.ID)
	}
	if name == "me" {
		return nil, errf(400, "read_only", "me 只能读取")
	}
	_, c, err := r.conn(art, name)
	if err != nil {
		return nil, err
	}
	act := c.Backend.Action(action)
	if act == nil {
		names := []string{}
		for _, a := range c.Backend.Actions {
			names = append(names, a.Name)
		}
		return nil, errf(404, "no_action", "%s（%s）没有动作 %s，可用的有 %s%s", name, c.Use, action, list(names), decl.Suggest(action, names))
	}
	if !canDo(c, action, w) {
		need := c.Do[action]
		if w.PID == "" {
			return nil, errf(403, "not_joined", "%s.%s 需要%s，你还没有加入这个 artifact。请所有者用 art share 邀请你", name, action, decl.RoleZh(need))
		}
		return nil, errf(403, "forbidden", "%s.%s 需要%s，你是%s", name, action, decl.RoleZh(need), decl.RoleZh(w.Role))
	}
	if args == nil {
		args = map[string]any{}
	}
	for _, a := range act.Args {
		if v, ok := args[a.Name]; a.Required && (!ok || v == nil || v == "") {
			return nil, errf(400, "missing_arg", "%s.%s 缺少参数 %s（%s）。例如 %s", name, action, a.Name, a.Doc, act.Example)
		}
	}
	if utf8.RuneCountInString(note) > maxNote {
		return nil, errf(400, "note_too_long", "说明最长 %d 个字", maxNote)
	}
	var out *Result
	for attempt := 0; ; attempt++ {
		out = nil
		err = r.Store.Tx(ctx, func(tx *store.Tx) error {
			res, err := r.exec(tx, art, c, w, action, args)
			if err != nil {
				return err
			}
			seq, err := r.event(tx, art.ID, name, c.Use, action, args, res, w, note)
			if err != nil {
				return err
			}
			out = &Result{Seq: seq, Result: res}
			return nil
		})
		if errors.Is(err, store.ErrConflict) && attempt < 3 {
			continue
		}
		break
	}
	if err != nil {
		return nil, err
	}
	return out, nil
}

func (r *Runtime) event(tx *store.Tx, aid, conn, kind, action string, args, res map[string]any, w Who, note string) (int64, error) {
	var seq int64
	if err := tx.QueryRow(`SELECT COALESCE(MAX(seq),0)+1 FROM rt_events WHERE artifact_id=?`, aid).Scan(&seq); err != nil {
		return 0, err
	}
	a, _ := json.Marshal(args)
	b, _ := json.Marshal(res)
	if _, err := tx.Exec(`INSERT INTO rt_events(artifact_id,seq,conn,kind,action,args,result,by_id,by_name,via,note,ts) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)`,
		aid, seq, conn, kind, action, string(a), string(b), w.PID, w.Name, w.Via, note, r.Now().Unix()); err != nil {
		return 0, err
	}
	if seq%200 == 0 && seq > keepEvents {
		if _, err := tx.Exec(`DELETE FROM rt_events WHERE artifact_id=? AND seq<=?`, aid, seq-keepEvents); err != nil {
			return 0, err
		}
	}
	return seq, nil
}

func (r *Runtime) exec(tx *store.Tx, art *store.Artifact, c *decl.Conn, w Who, action string, args map[string]any) (map[string]any, error) {
	need := c.Do[action]
	switch c.Use + "." + action {
	case "store.add":
		data, err := cleanData(args)
		if err != nil {
			return nil, err
		}
		rec, err := r.insert(tx, art.ID, c, w, nil, data)
		if err != nil {
			return nil, err
		}
		return map[string]any{"item": Item(rec)}, nil
	case "store.update":
		rec, err := r.target(tx, art.ID, c, args, need, w, "修改")
		if err != nil {
			return nil, err
		}
		fields, err := cleanData(args, "id")
		if err != nil {
			return nil, err
		}
		if len(fields) == 0 {
			return nil, errf(400, "no_fields", "update 至少要带一个要修改的字段，例如 {\"id\":%d,\"done\":true}", rec.ID)
		}
		data := map[string]any{}
		json.Unmarshal(rec.Data, &data)
		for k, v := range fields {
			if v == nil {
				delete(data, k)
			} else {
				data[k] = v
			}
		}
		return r.save(tx, rec, data)
	case "store.set":
		key, ok := args["key"].(string)
		if !ok || strings.TrimSpace(key) == "" {
			return nil, errf(400, "bad_key", "key 必须是字符串，例如 {\"key\":\"me\",\"choice\":\"B\"}")
		}
		if key == "me" {
			key = w.PID
		}
		if utf8.RuneCountInString(key) > 100 {
			return nil, errf(400, "bad_key", "key 最长 100 个字符")
		}
		data, err := cleanData(args, "key")
		if err != nil {
			return nil, err
		}
		rec, err := store.ScanRecord(tx.QueryRow(`SELECT `+store.RecordCols+` FROM rt_records WHERE artifact_id=? AND conn=? AND key=?`, art.ID, c.Name, key))
		if errors.Is(err, store.ErrNotFound) {
			rec, err := r.insert(tx, art.ID, c, w, &key, data)
			if err != nil {
				return nil, err
			}
			return map[string]any{"item": Item(rec)}, nil
		}
		if err != nil {
			return nil, err
		}
		if err := checkAuthor(need, w, rec, "修改"); err != nil {
			return nil, err
		}
		return r.save(tx, rec, data)
	case "store.remove", "inbox.remove":
		rec, err := r.target(tx, art.ID, c, args, need, w, "删除")
		if err != nil {
			return nil, err
		}
		if _, err := tx.Exec(`DELETE FROM rt_records WHERE artifact_id=? AND conn=? AND id=?`, art.ID, c.Name, rec.ID); err != nil {
			return nil, err
		}
		return map[string]any{"id": rec.ID, "removed": true}, nil
	case "store.clear":
		res, err := tx.Exec(`DELETE FROM rt_records WHERE artifact_id=? AND conn=?`, art.ID, c.Name)
		if err != nil {
			return nil, err
		}
		n, _ := res.RowsAffected()
		return map[string]any{"cleared": n}, nil
	case "inbox.deliver":
		text, ok := args["text"].(string)
		if !ok || strings.TrimSpace(text) == "" {
			return nil, errf(400, "bad_text", "text 必须是非空字符串")
		}
		if utf8.RuneCountInString(text) > maxText {
			return nil, errf(400, "bad_text", "text 最长 %d 个字", maxText)
		}
		refs := args["refs"]
		if refs == nil {
			refs = []any{}
		}
		if rl, ok := refs.([]any); !ok || len(rl) > 100 {
			return nil, errf(400, "bad_refs", "refs 必须是数组，最多 100 项，例如 [{\"connection\":\"notes\",\"id\":3}]")
		}
		rec, err := r.insert(tx, art.ID, c, w, nil, map[string]any{"text": text, "refs": refs, "status": "open", "reply": ""})
		if err != nil {
			return nil, err
		}
		return map[string]any{"item": Item(rec)}, nil
	case "inbox.done":
		rec, err := r.target(tx, art.ID, c, args, need, w, "处理")
		if err != nil {
			return nil, err
		}
		reply, _ := args["reply"].(string)
		if utf8.RuneCountInString(reply) > maxText {
			return nil, errf(400, "bad_reply", "reply 最长 %d 个字", maxText)
		}
		data := map[string]any{}
		json.Unmarshal(rec.Data, &data)
		data["status"], data["reply"], data["done_by"] = "done", reply, w.Name
		return r.save(tx, rec, data)
	}
	return nil, errf(500, "internal", "动作 %s.%s 没有实现", c.Use, action)
}

// target 取出 args.id 指向的记录，并检查 author 规则。
func (r *Runtime) target(tx *store.Tx, aid string, c *decl.Conn, args map[string]any, need string, w Who, verb string) (*store.Record, error) {
	id, err := intArg(args, "id")
	if err != nil {
		return nil, err
	}
	rec, err := store.ScanRecord(tx.QueryRow(`SELECT `+store.RecordCols+` FROM rt_records WHERE artifact_id=? AND conn=? AND id=?`, aid, c.Name, id))
	if errors.Is(err, store.ErrNotFound) {
		return nil, errf(404, "no_record", "%s 里没有编号 %d 的记录", c.Name, id)
	}
	if err != nil {
		return nil, err
	}
	return rec, checkAuthor(need, w, rec, verb)
}

func checkAuthor(need string, w Who, rec *store.Record, verb string) error {
	if need != decl.Author || w.Role == decl.Owner || rec.ByID == w.PID {
		return nil
	}
	return errf(403, "not_author", "只有这条记录的创建者（%s）和所有者可以%s它", rec.ByName, verb)
}

func (r *Runtime) insert(tx *store.Tx, aid string, c *decl.Conn, w Who, key *string, data map[string]any) (*store.Record, error) {
	b, err := json.Marshal(data)
	if err != nil {
		return nil, err
	}
	if len(b) > maxRecordBytes {
		return nil, errf(413, "record_too_large", "一条记录最大 %d KB，这条有 %.1f KB", maxRecordBytes>>10, float64(len(b))/1024)
	}
	var n, id, total int64
	if err := tx.QueryRow(`SELECT COUNT(*), COALESCE(MAX(id),0)+1 FROM rt_records WHERE artifact_id=? AND conn=?`, aid, c.Name).Scan(&n, &id); err != nil {
		return nil, err
	}
	if n >= int64(c.Limit) {
		return nil, errf(413, "limit_reached", "%s 已有 %d 条记录，达到上限。删掉不用的记录，或在声明里调高 limit（最大 %d）", c.Name, n, decl.MaxLimit)
	}
	if err := tx.QueryRow(`SELECT COALESCE(SUM(length(data)),0) FROM rt_records WHERE artifact_id=?`, aid).Scan(&total); err != nil {
		return nil, err
	}
	if total+int64(len(b)) > maxArtifactBytes {
		return nil, errf(413, "data_full", "这个 artifact 的运行数据已达上限 %d MB", maxArtifactBytes>>20)
	}
	now := r.Now().Unix()
	var k any
	if key != nil {
		k = *key
	}
	if _, err := tx.Exec(`INSERT INTO rt_records(artifact_id,conn,id,kind,key,data,by_id,by_name,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)`,
		aid, c.Name, id, c.Use, k, string(b), w.PID, w.Name, now, now); err != nil {
		return nil, err
	}
	return &store.Record{ArtifactID: aid, Conn: c.Name, ID: id, Kind: c.Use, Key: key, Data: b, ByID: w.PID, ByName: w.Name, CreatedAt: now, UpdatedAt: now}, nil
}

func (r *Runtime) save(tx *store.Tx, rec *store.Record, data map[string]any) (map[string]any, error) {
	b, err := json.Marshal(data)
	if err != nil {
		return nil, err
	}
	if len(b) > maxRecordBytes {
		return nil, errf(413, "record_too_large", "一条记录最大 %d KB", maxRecordBytes>>10)
	}
	var total int64
	if err := tx.QueryRow(`SELECT COALESCE(SUM(length(data)),0) FROM rt_records WHERE artifact_id=?`, rec.ArtifactID).Scan(&total); err != nil {
		return nil, err
	}
	if total-int64(len(rec.Data))+int64(len(b)) > maxArtifactBytes {
		return nil, errf(413, "data_full", "这个 artifact 的运行数据已达上限 %d MB", maxArtifactBytes>>20)
	}
	now := r.Now().Unix()
	if _, err := tx.Exec(`UPDATE rt_records SET data=?, updated_at=? WHERE artifact_id=? AND conn=? AND id=?`, string(b), now, rec.ArtifactID, rec.Conn, rec.ID); err != nil {
		return nil, err
	}
	rec.Data, rec.UpdatedAt = b, now
	return map[string]any{"item": Item(rec)}, nil
}

// cleanData 校验数据字段：id 和以 _ 开头的字段由 cloud-artifact 维护。
func cleanData(args map[string]any, skip ...string) (map[string]any, error) {
	out := map[string]any{}
outer:
	for k, v := range args {
		for _, s := range skip {
			if k == s {
				continue outer
			}
		}
		if k == "id" || strings.HasPrefix(k, "_") {
			return nil, errf(400, "reserved_field", "字段 %s 由 cloud-artifact 维护，不能写入；id、_by、_at 等会自动带上", k)
		}
		if k == "" || utf8.RuneCountInString(k) > 64 || strings.ContainsAny(k, "\x00\n\r\t") {
			return nil, errf(400, "bad_field", "字段名 %q 不合法：1 到 64 个字符，不含换行和制表符", k)
		}
		out[k] = v
	}
	return out, nil
}

func intArg(args map[string]any, name string) (int64, error) {
	switch v := args[name].(type) {
	case float64:
		if v == math.Trunc(v) && v > 0 {
			return int64(v), nil
		}
	case string:
		if n, err := strconv.ParseInt(v, 10, 64); err == nil && n > 0 {
			return n, nil
		}
	case json.Number:
		if n, err := v.Int64(); err == nil && n > 0 {
			return n, nil
		}
	}
	return 0, errf(400, "bad_id", "%s 必须是记录编号（正整数），例如 {\"%s\":3}", name, name)
}
