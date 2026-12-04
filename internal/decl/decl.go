// Package decl 解析和校验 artifact 的声明文件 artifact.json。
//
// 声明文件把名字绑定到后端，这一项叫“连接”，并规定谁能读取、谁能调用哪些动作：
//
//	{ "connections": {
//	    "tasks": "store",
//	    "votes": { "use": "store", "do": { "set": "guest", "remove": "author" } },
//	    "inbox": "inbox" } }
//
// 发布、检查和运行时共用这里的规则，保证三处对同一份声明的理解一致。
package decl

import (
	"bytes"
	"encoding/json"
	"fmt"
	"regexp"
	"sort"
	"strings"
)

// File 是声明文件在版本里的路径。
const File = "artifact.json"

// 角色从低到高。author 不是角色，表示“记录的创建者或所有者”。
const (
	Reader = "reader"
	Guest  = "guest"
	Member = "member"
	Owner  = "owner"
	Author = "author"
)

var rank = map[string]int{Reader: 1, Guest: 2, Member: 3, Owner: 4}

// Rank 返回角色的级别；未知角色为 0。
func Rank(role string) int { return rank[role] }

// RoleZh 是角色的中文名。
func RoleZh(role string) string {
	switch role {
	case Reader:
		return "读者"
	case Guest:
		return "访客"
	case Member:
		return "成员"
	case Owner:
		return "所有者"
	case Author:
		return "记录的创建者"
	}
	return role
}

// Arg 描述动作的一个参数。
type Arg struct {
	Name     string `json:"name"`
	Doc      string `json:"doc"`
	Required bool   `json:"required,omitempty"`
}

// Action 描述后端的一个动作。
type Action struct {
	Name    string `json:"name"`
	Doc     string `json:"doc"`
	Args    []Arg  `json:"args"`
	Example string `json:"example"`
	Role    string `json:"role"` // 默认最低角色
	// AnyFields 表示除列出的参数外，还接受任意数据字段。
	AnyFields bool `json:"any_fields,omitempty"`
	// AuthorOK 表示可以把最低角色设为 author。
	AuthorOK bool `json:"-"`
}

// Backend 描述一种内置后端。
type Backend struct {
	Name    string   `json:"name"`
	Doc     string   `json:"doc"`
	Shape   string   `json:"shape"`
	State   string   `json:"state"`
	Read    string   `json:"read"` // 默认读取角色
	Actions []Action `json:"actions"`
}

// Action 按名字查找动作。
func (b *Backend) Action(name string) *Action {
	for i := range b.Actions {
		if b.Actions[i].Name == name {
			return &b.Actions[i]
		}
	}
	return nil
}

func (b *Backend) actionNames() []string {
	var out []string
	for _, a := range b.Actions {
		out = append(out, a.Name)
	}
	return out
}

// Backends 是目前可用的内置后端。
var Backends = map[string]*Backend{
	"store": {
		Name: "store", Shape: "list", Read: Reader,
		Doc:   "长期保存的记录。每条记录是一个 JSON 对象，带编号、创建者和时间",
		State: `{"items":[{"id":1,"title":"…","_by":{"id":"u:1","name":"林"},"_at":1760000000}]}`,
		Actions: []Action{
			{Name: "add", Doc: "新增一条记录，返回编号", Role: Member, AnyFields: true,
				Example: `{"title":"校对文案"}`},
			{Name: "update", Doc: "修改一条记录的部分字段", Role: Member, AnyFields: true, AuthorOK: true,
				Args: []Arg{{Name: "id", Doc: "记录编号", Required: true}}, Example: `{"id":1,"done":true}`},
			{Name: "set", Doc: "按 key 写入一条记录，已有则整条替换。key 写 \"me\" 表示当前参与者自己的那条", Role: Member, AnyFields: true, AuthorOK: true,
				Args: []Arg{{Name: "key", Doc: "记录的唯一键，或 \"me\"", Required: true}}, Example: `{"key":"me","choice":"B"}`},
			{Name: "remove", Doc: "删除一条记录", Role: Member, AuthorOK: true,
				Args: []Arg{{Name: "id", Doc: "记录编号", Required: true}}, Example: `{"id":1}`},
			{Name: "clear", Doc: "删除全部记录", Role: Owner, Example: `{}`},
		},
	},
	"inbox": {
		Name: "inbox", Shape: "list", Read: Owner,
		Doc:   "收件箱：所有者把事项交付给 agent，agent 处理后写回结果",
		State: `{"items":[{"id":1,"text":"…","refs":[],"status":"open","reply":"","_by":{"id":"u:1","name":"林"},"_at":1760000000}]}`,
		Actions: []Action{
			{Name: "deliver", Doc: "交付一件事项给 agent", Role: Owner,
				Args:    []Arg{{Name: "text", Doc: "要 agent 做什么", Required: true}, {Name: "refs", Doc: "相关记录，例如 [{\"connection\":\"notes\",\"id\":3}]"}},
				Example: `{"text":"按这三条意见修改第二节","refs":[{"connection":"notes","id":3}]}`},
			{Name: "done", Doc: "把事项标为完成，并写回结果", Role: Owner,
				Args:    []Arg{{Name: "id", Doc: "事项编号", Required: true}, {Name: "reply", Doc: "给所有者的说明"}},
				Example: `{"id":1,"reply":"已改，见 v5"}`},
			{Name: "remove", Doc: "删除一件事项", Role: Owner,
				Args: []Arg{{Name: "id", Doc: "事项编号", Required: true}}, Example: `{"id":1}`},
		},
	},
}

// planned 是设计中、尚未实现的后端，给出明确提示。
var planned = map[string]string{
	"room":  "多人房间",
	"llm":   "模型问答",
	"files": "文件",
}

// Conn 是声明里的一个连接。
type Conn struct {
	Name    string            `json:"name"`
	Use     string            `json:"use"`
	Read    string            `json:"read"`
	Do      map[string]string `json:"do"` // 动作 → 最低角色（已补全默认值）
	Limit   int               `json:"limit"`
	Backend *Backend          `json:"-"`
}

// Decl 是解析后的声明文件。
type Decl struct {
	Connections map[string]*Conn
	Order       []string // 声明中的顺序
}

// Conn 按名字查找连接。
func (d *Decl) Conn(name string) *Conn {
	if d == nil {
		return nil
	}
	return d.Connections[name]
}

// Names 返回全部连接名。
func (d *Decl) Names() []string {
	if d == nil {
		return nil
	}
	return d.Order
}

const (
	DefaultLimit = 1000
	MaxLimit     = 5000
)

var reName = regexp.MustCompile(`^[a-z][a-z0-9_]{0,31}$`)

// Reserved 是不能用作连接名的名字。
var Reserved = map[string]bool{"me": true}

// Error 是声明文件的错误，Msg 写明位置和改法。
type Error struct{ Msg string }

func (e *Error) Error() string { return e.Msg }

func errf(format string, a ...any) error {
	return &Error{Msg: File + "：" + fmt.Sprintf(format, a...)}
}

// Parse 解析并校验声明文件。
func Parse(src []byte) (*Decl, error) {
	src = bytes.TrimPrefix(src, []byte("\xef\xbb\xbf"))
	var top map[string]json.RawMessage
	if err := json.Unmarshal(src, &top); err != nil {
		return nil, errf("不是合法的 JSON：%v", err)
	}
	for k := range top {
		if k != "connections" && k != "$schema" {
			return nil, errf("不认识的字段 %q，顶层只有 connections", k)
		}
	}
	d := &Decl{Connections: map[string]*Conn{}}
	raw, ok := top["connections"]
	if !ok {
		return nil, errf("缺少 connections，例如 {\"connections\":{\"tasks\":\"store\"}}")
	}
	order, err := keyOrder(raw)
	if err != nil {
		return nil, errf("connections 必须是对象，例如 {\"tasks\":\"store\"}")
	}
	var conns map[string]json.RawMessage
	if err := json.Unmarshal(raw, &conns); err != nil {
		return nil, errf("connections 必须是对象，例如 {\"tasks\":\"store\"}")
	}
	for _, name := range order {
		c, err := parseConn(name, conns[name])
		if err != nil {
			return nil, err
		}
		d.Connections[name] = c
		d.Order = append(d.Order, name)
	}
	return d, nil
}

// keyOrder 返回 JSON 对象的键在原文中的顺序。
func keyOrder(raw json.RawMessage) ([]string, error) {
	dec := json.NewDecoder(bytes.NewReader(raw))
	t, err := dec.Token()
	if err != nil {
		return nil, err
	}
	if t != json.Delim('{') {
		return nil, fmt.Errorf("not object")
	}
	var keys []string
	seen := map[string]bool{}
	for dec.More() {
		t, err := dec.Token()
		if err != nil {
			return nil, err
		}
		k := t.(string)
		if !seen[k] {
			keys = append(keys, k)
			seen[k] = true
		}
		var skip json.RawMessage
		if err := dec.Decode(&skip); err != nil {
			return nil, err
		}
	}
	return keys, nil
}

type rawConn struct {
	Use   string          `json:"use"`
	Read  string          `json:"read"`
	Do    json.RawMessage `json:"do"`
	Limit *int            `json:"limit"`
}

func parseConn(name string, raw json.RawMessage) (*Conn, error) {
	if Reserved[name] {
		return nil, errf("连接名 %q 是保留名字，当前访问者的身份用 art.connect(\"me\") 读取，不需要声明", name)
	}
	if !reName.MatchString(name) {
		return nil, errf("连接名 %q 不合法：用小写字母开头，只含小写字母、数字和下划线，最长 32 个字符", name)
	}
	var rc rawConn
	var s string
	if json.Unmarshal(raw, &s) == nil {
		rc.Use = s
	} else {
		dec := json.NewDecoder(bytes.NewReader(raw))
		dec.DisallowUnknownFields()
		if err := dec.Decode(&rc); err != nil {
			return nil, errf("connections.%s 写错了：%v。完整写法是 {\"use\":\"store\",\"read\":\"reader\",\"do\":{\"add\":\"guest\"},\"limit\":1000}", name, cleanJSONErr(err))
		}
	}
	use := strings.TrimSpace(rc.Use)
	b, err := backendFor(name, use)
	if err != nil {
		return nil, err
	}
	c := &Conn{Name: name, Use: use, Read: b.Read, Do: map[string]string{}, Limit: DefaultLimit, Backend: b}
	if rc.Read != "" {
		if Rank(rc.Read) == 0 {
			return nil, errf("connections.%s.read 是 %q，可用的角色有 reader、guest、member、owner", name, rc.Read)
		}
		c.Read = rc.Read
	}
	for _, a := range b.Actions {
		c.Do[a.Name] = a.Role
	}
	if len(rc.Do) > 0 {
		var all string
		if json.Unmarshal(rc.Do, &all) == nil {
			if err := checkActionRole(name, "*", all, nil); err != nil {
				return nil, err
			}
			for _, a := range b.Actions {
				r := all
				if r == Author && !a.AuthorOK {
					continue
				}
				c.Do[a.Name] = r
			}
		} else {
			var m map[string]string
			if err := json.Unmarshal(rc.Do, &m); err != nil {
				return nil, errf("connections.%s.do 要么是一个角色（如 \"guest\"），要么是 {动作: 角色}", name)
			}
			keys := make([]string, 0, len(m))
			for k := range m {
				keys = append(keys, k)
			}
			sort.Strings(keys)
			for _, k := range keys {
				act := b.Action(k)
				if act == nil {
					return nil, errf("connections.%s.do 里的 %q 不是 %s 的动作，可用的有 %s%s", name, k, b.Name, strings.Join(b.actionNames(), "、"), suggest(k, b.actionNames()))
				}
				if err := checkActionRole(name, k, m[k], act); err != nil {
					return nil, err
				}
				c.Do[k] = m[k]
			}
		}
	}
	if rc.Limit != nil {
		if *rc.Limit < 1 || *rc.Limit > MaxLimit {
			return nil, errf("connections.%s.limit 要在 1 到 %d 之间", name, MaxLimit)
		}
		c.Limit = *rc.Limit
	}
	return c, nil
}

func checkActionRole(conn, action, role string, act *Action) error {
	if role == Author {
		if act != nil && !act.AuthorOK {
			return errf("connections.%s.do.%s 不能设为 author：这个动作不针对某条已有记录", conn, action)
		}
		return nil
	}
	if role == Reader {
		return errf("connections.%s.do.%s 不能设为 reader：读者没有身份，动作至少需要 guest（受邀访客）", conn, action)
	}
	if Rank(role) == 0 {
		return errf("connections.%s.do.%s 是 %q，可用的有 guest、member、owner、author", conn, action, role)
	}
	return nil
}

func backendFor(name, use string) (*Backend, error) {
	if b, ok := Backends[use]; ok {
		return b, nil
	}
	avail := availNames()
	switch {
	case use == "":
		return nil, errf("connections.%s 没有写后端，例如 \"%s\": \"store\"。可用的有 %s", name, name, avail)
	case strings.HasPrefix(use, "./") || strings.HasSuffix(use, ".js"):
		return nil, errf("connections.%s 指向脚本后端 %s，这一版还不支持。目前可用 %s", name, use, avail)
	case strings.HasPrefix(use, "@"):
		return nil, errf("connections.%s 指向外接后端 %s，这一版还不支持。目前可用 %s", name, use, avail)
	case strings.HasPrefix(use, "artifact:"):
		return nil, errf("connections.%s 连接其他 artifact，这一版还不支持。目前可用 %s", name, avail)
	}
	if zh, ok := planned[use]; ok {
		return nil, errf("connections.%s 的后端 %s（%s）还没有实现。目前可用 %s", name, use, zh, avail)
	}
	return nil, errf("connections.%s 的后端 %q 不存在。可用的有 %s%s", name, use, avail, suggest(use, keys(Backends)))
}

func availNames() string { return strings.Join(keys(Backends), "、") }

func keys[T any](m map[string]T) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func cleanJSONErr(err error) string {
	s := err.Error()
	s = strings.TrimPrefix(s, "json: ")
	if strings.HasPrefix(s, "unknown field ") {
		return "不认识的字段 " + strings.TrimPrefix(s, "unknown field ") + "，可用的有 use、read、do、limit"
	}
	return s
}

// Suggest 在拼写接近时给出“最接近的是 x”的提示（以“，”开头）；没有接近的返回空串。
func Suggest(x string, cands []string) string { return suggest(x, cands) }

func suggest(x string, cands []string) string {
	best, bd := "", 3
	for _, c := range cands {
		if d := distance(x, c); d < bd {
			best, bd = c, d
		}
	}
	if best == "" {
		return ""
	}
	return "，最接近的是 " + best
}

func distance(a, b string) int {
	ra, rb := []rune(a), []rune(b)
	prev := make([]int, len(rb)+1)
	for j := range prev {
		prev[j] = j
	}
	for i := 1; i <= len(ra); i++ {
		cur := make([]int, len(rb)+1)
		cur[0] = i
		for j := 1; j <= len(rb); j++ {
			cost := 1
			if ra[i-1] == rb[j-1] {
				cost = 0
			}
			cur[j] = min(prev[j]+1, cur[j-1]+1, prev[j-1]+cost)
		}
		prev = cur
	}
	return prev[len(rb)]
}
