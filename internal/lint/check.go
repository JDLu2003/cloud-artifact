package lint

import (
	"bytes"
	"fmt"
	"path"
	"regexp"
	"sort"
	"strings"
	"unicode/utf8"
)

type Warning struct {
	Level    string   `json:"level"` // error：几乎肯定是问题；warn：大概率要改；info：建议
	Rule     string   `json:"rule"`
	File     string   `json:"file,omitempty"`
	Message  string   `json:"message"`
	Count    int      `json:"count,omitempty"`
	Examples []string `json:"examples,omitempty"`
}

type Input struct {
	Files     map[string][]byte // 需要检查的文本文件（html/md/css/js/svg，以及声明文件 artifact.json）
	AllPaths  map[string]bool   // 包内全部文件路径
	Entry     string
	Allowlist []string          // 允许的外部脚本/样式源，如 https://cdnjs.cloudflare.com
	LibExists func(string) bool // 判断 /_lib/ 下的路径是否存在
}

// Check 按规则集检查一个版本的文件。结果按严重程度排序。
func (p *Policy) Check(in Input) []Warning {
	pol := p
	var ws []Warning
	names := make([]string, 0, len(in.Files))
	for name := range in.Files {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		src := in.Files[name]
		ext := strings.ToLower(path.Ext(name))
		switch ext {
		case ".html", ".htm":
			ws = append(ws, pol.checkHTML(name, src, in)...)
		case ".md", ".markdown":
			ws = append(ws, pol.checkMarkdown(name, src, in)...)
		case ".svg":
			if name == in.Entry {
				ws = append(ws, pol.checkProse(name, VisibleText(src), nil, 0)...)
			}
		}
	}
	ws = append(ws, pol.checkConnections(in)...)
	rank := map[string]int{"error": 0, "warn": 1, "info": 2}
	sort.SliceStable(ws, func(i, j int) bool { return rank[ws[i].Level] < rank[ws[j].Level] })
	return ws
}

func Summary(ws []Warning) (errors, warns, infos int) {
	for _, w := range ws {
		switch w.Level {
		case "error":
			errors++
		case "warn":
			warns++
		default:
			infos++
		}
	}
	return
}

func allowed(origin string, list []string) bool {
	for _, a := range list {
		a = strings.TrimRight(strings.ToLower(strings.TrimSpace(a)), "/")
		if a == "" {
			continue
		}
		if origin == a || strings.HasPrefix(origin+"/", a+"/") {
			return true
		}
	}
	return false
}

var (
	reVH          = regexp.MustCompile(`(?i)(min-)?height\s*:\s*100s?vh`)
	reDarkMode    = regexp.MustCompile(`prefers-color-scheme|data-theme`)
	reLorem       = regexp.MustCompile(`(?i)lorem ipsum`)
	reColorScheme = regexp.MustCompile(`color-scheme\s*:`)
	reLocalStor   = regexp.MustCompile(`\blocalStorage\b|\bsessionStorage\b`)
	reTry         = regexp.MustCompile(`\btry\s*\{`)
	reHTTPOnly    = regexp.MustCompile(`(?i)^http://`)
)

func (p *Policy) checkHTML(file string, src []byte, in Input) []Warning {
	var ws []Warning
	d := scanHTML(src)
	isEntry := file == in.Entry
	if isEntry && d.Title == "" {
		ws = append(ws, p.warn("missing-title", file, 0, nil, nil)...)
	}
	if d.HasHTMLTag && !d.HasViewport {
		ws = append(ws, p.warn("missing-viewport", file, 0, nil, nil)...)
	}
	for _, s := range d.Scripts {
		if k, _ := resolveRef(file, s); k == "external" {
			if reHTTPOnly.MatchString(s) {
				ws = append(ws, p.warn("insecure-script", file, 0, []string{short(s, 90)}, nil)...)
			} else if !allowed(originOf(s), in.Allowlist) {
				ws = append(ws, p.warn("blocked-script", file, 0, []string{short(s, 90)}, nil)...)
			}
		}
	}
	for _, s := range d.Styles {
		if k, _ := resolveRef(file, s); k == "external" && !allowed(originOf(s), in.Allowlist) {
			ws = append(ws, p.warn("blocked-style", file, 0, []string{short(s, 90)}, nil)...)
		}
	}
	ws = append(ws, p.checkRefs(file, d.Refs, in)...)
	if d.ImgNoAlt > 0 {
		ws = append(ws, p.warn("img-alt", file, d.ImgNoAlt, d.ImgNoAltEx, nil)...)
	}
	if bytes.Contains(src, []byte("TEMPLATE-SAMPLE")) {
		ws = append(ws, p.warn("template-sample", file, 0, nil, nil)...)
	}
	if isEntry {
		if reLorem.Match(src) {
			ws = append(ws, p.warn("placeholder", file, 0, nil, nil)...)
		}
		if reVH.Match(src) {
			ws = append(ws, p.warn("viewport-height", file, 0, nil, nil)...)
		}
		if !reDarkMode.Match(src) && !reColorScheme.Match(src) && !cssDeclaresDark(in) {
			ws = append(ws, p.warn("no-dark-mode", file, 0, nil, nil)...)
		}
		if reLocalStor.Match(src) && !reTry.Match(src) {
			ws = append(ws, p.warn("storage-unguarded", file, 0, nil, nil)...)
		}
	}
	if hasBigDataURI(src, 1400000) {
		ws = append(ws, p.warn("large-inline-data", file, 0, nil, nil)...)
	}
	ws = append(ws, p.checkProse(file, d.Text, d.HeadingTexts, d.StrongCount)...)
	return ws
}

func (p *Policy) checkRefs(file string, refs []string, in Input) []Warning {
	var missing, rootMissing []string
	seen := map[string]bool{}
	for _, r := range refs {
		if seen[r] {
			continue
		}
		seen[r] = true
		k, t := resolveRef(file, r)
		switch k {
		case "local":
			if strings.HasPrefix(t, "../") || t == ".." {
				missing = append(missing, r)
				continue
			}
			if !in.AllPaths[t] && !in.AllPaths[strings.TrimSuffix(t, "/")+"/index.html"] {
				missing = append(missing, r)
			}
		case "root":
			if strings.HasPrefix(t, "/_lib/") {
				if in.LibExists != nil && !in.LibExists(strings.TrimPrefix(t, "/_lib/")) {
					rootMissing = append(rootMissing, r)
				}
			} else if !strings.HasPrefix(t, "/a/") && !strings.HasPrefix(t, "/c/") {
				rootMissing = append(rootMissing, r)
			}
		}
	}
	var ws []Warning
	if len(missing) > 0 {
		ws = append(ws, p.warn("missing-file", file, len(missing), firstN(missing, 5), nil)...)
	}
	if len(rootMissing) > 0 {
		ws = append(ws, p.warn("bad-root-path", file, len(rootMissing), firstN(rootMissing, 5), nil)...)
	}
	return ws
}

func firstN(s []string, n int) []string {
	if len(s) > n {
		s = s[:n]
	}
	out := make([]string, len(s))
	for i, v := range s {
		out[i] = short(v, 90)
	}
	return out
}

// ---- Markdown ----

var (
	reFence     = regexp.MustCompile("(?s)```.*?```|~~~.*?~~~")
	reInlineCd  = regexp.MustCompile("`[^`\n]+`")
	reMdImage   = regexp.MustCompile(`!\[([^\]]*)\]\(([^)\s]+)(?:\s+"[^"]*")?\)`)
	reMdLink    = regexp.MustCompile(`\[([^\]]+)\]\(([^)\s]+)(?:\s+"[^"]*")?\)`)
	reMdBold    = regexp.MustCompile(`\*\*[^*\n]+\*\*|__[^_\n]+__`)
	reMdHeading = regexp.MustCompile(`(?m)^#{1,4}\s+(.+)$`)
	reHTMLTag   = regexp.MustCompile(`<[^>]+>`)
	reFrontMat  = regexp.MustCompile(`(?s)\A---\n.*?\n---\n`)
)

func (p *Policy) checkMarkdown(file string, src []byte, in Input) []Warning {
	var ws []Warning
	s := string(src)
	s = reFrontMat.ReplaceAllString(s, "")
	body := reFence.ReplaceAllString(s, "\n")
	body = reInlineCd.ReplaceAllString(body, " ")
	var refs []string
	noAlt := 0
	for _, m := range reMdImage.FindAllStringSubmatch(body, -1) {
		refs = append(refs, m[2])
		if strings.TrimSpace(m[1]) == "" {
			noAlt++
		}
	}
	for _, m := range reMdLink.FindAllStringSubmatch(body, -1) {
		refs = append(refs, m[2])
	}
	ws = append(ws, p.checkRefs(file, refs, in)...)
	if noAlt > 0 {
		ws = append(ws, p.warn("img-alt", file, noAlt, nil, nil)...)
	}
	if strings.Contains(s, "TEMPLATE-SAMPLE") {
		ws = append(ws, p.warn("template-sample", file, 0, nil, nil)...)
	}
	if reLorem.MatchString(body) {
		ws = append(ws, p.warn("placeholder", file, 0, nil, nil)...)
	}
	var heads []string
	for _, m := range reMdHeading.FindAllStringSubmatch(body, -1) {
		heads = append(heads, m[1])
	}
	bold := len(reMdBold.FindAllString(body, -1))
	text := reMdImage.ReplaceAllString(body, "$1")
	text = reMdLink.ReplaceAllString(text, "$1")
	text = reHTMLTag.ReplaceAllString(text, "")
	text = strings.NewReplacer("**", "", "__", "", "#", "", "> ", "", "|", "\n").Replace(text)
	ws = append(ws, p.checkProse(file, text, heads, bold)...)
	return ws
}

func pct(n, d int) string {
	if d == 0 {
		return "0"
	}
	return fmt.Sprintf("%.1f", float64(n)*1000/float64(d))
}

func hanCount(s string) int {
	n := 0
	for _, r := range s {
		if r >= 0x4E00 && r <= 0x9FFF || r >= 0x3400 && r <= 0x4DBF {
			n++
		}
	}
	return n
}

func runeLen(s string) int { return utf8.RuneCountInString(s) }

// hasBigDataURI 判断是否有长度超过 limit 的 base64 data URI。
func hasBigDataURI(src []byte, limit int) bool {
	s := string(src)
	for {
		i := strings.Index(s, ";base64,")
		if i < 0 {
			return false
		}
		s = s[i+8:]
		n := 0
		for n < len(s) {
			c := s[n]
			if c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '+' || c == '/' || c == '=' {
				n++
				continue
			}
			break
		}
		if n >= limit {
			return true
		}
		s = s[n:]
	}
}

// cssDeclaresDark 判断包里的样式表是否提供了暗色主题（页面用外链 CSS 时）。
func cssDeclaresDark(in Input) bool {
	for p, b := range in.Files {
		if strings.HasSuffix(strings.ToLower(p), ".css") && (reDarkMode.Match(b) || reColorScheme.Match(b)) {
			return true
		}
	}
	return false
}
