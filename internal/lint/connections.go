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
func checkConnections(in Input) []Warning {
	var ws []Warning
	src, hasDecl := in.Files[decl.File]
	var d *decl.Decl
	if hasDecl {
		var err error
		if d, err = decl.Parse(src); err != nil {
			ws = append(ws, Warning{Level: "error", Rule: "bad-declaration", File: decl.File, Message: err.Error()})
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
			ws = append(ws, Warning{Level: "error", Rule: "art-missing-lib", File: p,
				Message: `页面用了 art- 组件或 art.connect，但没有加载 <script src="/_lib/art.js"></script>。`})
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
		ws = append(ws, Warning{Level: "error", Rule: "missing-declaration", File: decl.File,
			Message: "页面用到了连接 " + strings.Join(sortedKeys(used), "、") + "，但版本里没有 artifact.json。例如 {\"connections\":{\"" + sortedKeys(used)[0] + "\":\"store\"}}"})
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
		ws = append(ws, Warning{Level: "error", Rule: "unknown-connection", File: decl.File, Count: len(unknown),
			Message: "页面引用了声明里没有的连接。在 artifact.json 的 connections 里加上，或改成已声明的名字。", Examples: firstN(unknown, 5)})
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
