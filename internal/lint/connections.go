package lint

import (
	"path"
	"regexp"
	"sort"
	"strings"

	"vps-artifact/internal/decl"
)

var (
	reArtTag     = regexp.MustCompile(`<art-[a-z]`)
	reArtLib     = regexp.MustCompile(`/_lib/art\.js`)
	reConnAttr   = regexp.MustCompile(`<art-[a-z-]+\b[^>]*?\s(?:connection|deliver)\s*=\s*["']([^"']+)["']`)
	reConnectRef = regexp.MustCompile("art\\.connect\\(\\s*[\"'`]([^\"'`]+)[\"'`]")
)

// checkConnections 检查声明文件，以及页面引用的连接是否都已声明。
func (pol *Policy) checkConnections(in Input) []Warning {
	var ws []Warning
	src, hasDecl := in.Files[decl.File]
	var d *decl.Decl
	if hasDecl {
		var err error
		if d, err = decl.Parse(src); err != nil {
			ws = append(ws, pol.warn("bad-declaration", decl.File, 0, nil, map[string]string{"detail": err.Error()})...)
		}
	}
	names := make([]string, 0, len(in.Files))
	for p := range in.Files {
		names = append(names, p)
	}
	sort.Strings(names)
	used := map[string][]string{} // 连接名 → 引用它的文件
	for _, p := range names {
		ext := strings.ToLower(path.Ext(p))
		if ext != ".html" && ext != ".htm" && ext != ".js" && ext != ".mjs" {
			continue
		}
		b := in.Files[p]
		refs := append(reConnAttr.FindAllSubmatch(b, -1), reConnectRef.FindAllSubmatch(b, -1)...)
		if (ext == ".html" || ext == ".htm") && (reArtTag.Match(b) || len(refs) > 0) && !reArtLib.Match(b) && !importsArtJS(b, in) {
			ws = append(ws, pol.warn("art-missing-lib", p, 0, nil, nil)...)
		}
		for _, m := range refs {
			n := string(m[1])
			if n == "me" {
				continue
			}
			used[n] = appendOnce(used[n], p)
		}
	}
	if len(used) == 0 {
		return ws
	}
	if !hasDecl {
		names := sortedKeys(used)
		ws = append(ws, pol.warn("missing-declaration", decl.File, 0, nil, map[string]string{
			"detail": strings.Join(names, "、"), "example": `{"connections":{"` + names[0] + `":"store"}}`})...)
		return ws
	}
	if d == nil {
		return ws
	}
	var unknown []string
	for _, n := range sortedKeys(used) {
		if d.Conn(n) == nil {
			unknown = append(unknown, n+"（"+strings.Join(used[n], "、")+"）"+decl.Suggest(n, d.Names()))
		}
	}
	if len(unknown) > 0 {
		ws = append(ws, pol.warn("unknown-connection", decl.File, len(unknown), firstN(unknown, 5), nil)...)
	}
	return ws
}

// importsArtJS 判断页面是否通过包内脚本间接加载了 art.js（例如 app.js 里动态插入）。
func importsArtJS(b []byte, in Input) bool {
	for p, src := range in.Files {
		if strings.HasSuffix(p, ".js") && reArtLib.Match(src) && strings.Contains(string(b), path.Base(p)) {
			return true
		}
	}
	return false
}

func appendOnce(s []string, v string) []string {
	for _, x := range s {
		if x == v {
			return s
		}
	}
	return append(s, v)
}

func sortedKeys[T any](m map[string]T) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}
