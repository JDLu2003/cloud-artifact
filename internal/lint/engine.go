package lint

import (
	"fmt"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

// 这里是规则类型和文本单元的实现：规则文件说“查什么”，这里决定“怎么查”。

// builtinIDs 是检测逻辑写在代码里的规则，它们的级别和提示仍在规则文件里。
var builtinIDs = map[string]bool{
	"missing-title": true, "missing-viewport": true, "insecure-script": true, "blocked-script": true,
	"blocked-style": true, "img-alt": true, "template-sample": true, "placeholder": true,
	"viewport-height": true, "no-dark-mode": true, "storage-unguarded": true, "large-inline-data": true,
	"missing-file": true, "bad-root-path": true,
	"bad-declaration": true, "art-missing-lib": true, "missing-declaration": true, "unknown-connection": true,
}

// 判断语言的门槛：至少这么多汉字才按中文检查。
const zhMinHan = 20

// prose 是一份待检查的文字：可见正文、标题和加粗数量。
type prose struct {
	file     string
	text     string
	headings []string
	strong   int

	han, words int
	units      map[string][]string
}

func newProse(file, text string, headings []string, strong int) *prose {
	return &prose{file: file, text: text, headings: headings, strong: strong,
		han: hanCount(text), words: len(strings.Fields(text)), units: map[string][]string{}}
}

var (
	reClause   = regexp.MustCompile(`[，。；：！？、\n,;:!?]`)
	reSentence = regexp.MustCompile(`[。！？\n]`)
)

const headLines = 12

// unitsOf 按 scope 切出文本单元。
func (d *prose) unitsOf(scope string) []string {
	if u, ok := d.units[scope]; ok {
		return u
	}
	var out []string
	switch scope {
	case "heading":
		for _, h := range d.headings {
			if h = strings.TrimSpace(h); h != "" {
				out = append(out, h)
			}
		}
	case "clause", "sentence":
		re := reClause
		if scope == "sentence" {
			re = reSentence
		}
		for _, c := range re.Split(d.text, -1) {
			if c = strings.TrimSpace(c); c != "" {
				out = append(out, c)
			}
		}
	case "line", "label", "head-label":
		n := 0
		for _, l := range strings.Split(d.text, "\n") {
			l = strings.TrimSpace(l)
			if l == "" {
				continue
			}
			n++
			rl, han := runeLen(l), hanCount(l)
			switch scope {
			case "line": // 单句文案
				if rl >= 4 && rl <= 60 && han > 0 && strings.Count(l, "。") <= 1 {
					out = append(out, l)
				}
			default: // 短标签
				if rl <= 40 && han > 0 && !strings.ContainsAny(l, "。；，：") && (scope == "label" || n <= headLines) {
					out = append(out, l)
				}
			}
		}
	}
	d.units[scope] = out
	return out
}

func (d *prose) langOK(lang string) bool {
	switch lang {
	case "zh":
		return d.han >= zhMinHan
	case "en":
		return d.han < d.words
	}
	return true
}

// checkProse 对一份文字运行全部非 builtin 规则。
func (p *Policy) checkProse(file, text string, headings []string, strong int) []Warning {
	d := newProse(file, text, headings, strong)
	var ws []Warning
	for _, r := range p.rules {
		if r.On && r.Kind != "builtin" && d.langOK(r.Lang) {
			ws = append(ws, r.eval(d)...)
		}
	}
	return ws
}

func (r *Rule) eval(d *prose) []Warning {
	count, total := 0, 0
	var ex []string
	vars := map[string]string{}
	switch r.Kind {
	case "phrases":
		ex, count = phraseHits(d.text, r.phrases, r.maxExamples())
	case "consistency":
		count = len(r.any.FindAllStringIndex(d.text, -1))
		ex = contexts(d.text, r.any, r.maxExamples())
		if present := len(r.counter.FindAllStringIndex(d.text, -1)); count > 0 && present > 0 && r.MessageMixed != "" {
			vars["present"] = strconv.Itoa(present)
			vars["count"] = strconv.Itoa(count)
			return r.out(d, count, ex, r.MessageMixed, vars)
		}
	case "emphasis":
		size := d.han + d.words
		if d.strong == 0 || size == 0 {
			return nil
		}
		limit := size/r.PerChars + r.Base
		if d.strong <= limit {
			return nil
		}
		count = d.strong
		vars["limit"] = strconv.Itoa(limit)
	case "pattern":
		if r.Scope == "text" {
			count = len(r.any.FindAllStringIndex(d.text, -1))
			ex = contexts(d.text, r.any, r.maxExamples())
			break
		}
		units := d.unitsOf(r.Scope)
		total = len(units)
		for _, u := range units {
			if r.matchUnit(u) {
				count++
				ex = append(ex, u)
			}
		}
		ex = firstN(ex, r.maxExamples())
	}
	if count == 0 || count < r.MinCount {
		return nil
	}
	if r.MinPerMille > 0 && (d.han == 0 || float64(count)*1000/float64(d.han) < r.MinPerMille) {
		return nil
	}
	if r.MinRatio > 0 && (total == 0 || float64(count)/float64(total) < r.MinRatio) {
		return nil
	}
	vars["count"] = strconv.Itoa(count)
	vars["total"] = strconv.Itoa(total)
	vars["per_mille"] = pct(count, d.han)
	return r.out(d, count, ex, r.Message, vars)
}

func (r *Rule) out(d *prose, count int, ex []string, msg string, vars map[string]string) []Warning {
	if n := r.maxExamples(); len(ex) > n {
		ex = ex[:n]
	}
	return []Warning{{Level: r.Level, Rule: r.ID, File: d.file, Count: count, Message: fill(msg, vars), Examples: ex}}
}

func (r *Rule) matchUnit(u string) bool {
	if r.MaxRunes > 0 && runeLen(u) > r.MaxRunes {
		return false
	}
	for _, e := range r.exclude {
		if e.MatchString(u) {
			return false
		}
	}
	if r.any != nil && !r.any.MatchString(u) {
		return false
	}
	if r.split != nil {
		parts := r.split.Split(u, -1)
		if len(parts) < 2 {
			return false
		}
		for _, s := range parts {
			if !r.each.MatchString(s) {
				return false
			}
		}
	}
	return true
}

// phraseHits 统计每个词的命中次数，例句写成“词 ×次数”，多的在前。
func phraseHits(text string, ps []phrase, n int) ([]string, int) {
	type hit struct {
		name  string
		count int
	}
	var hs []hit
	for _, p := range ps {
		if c := len(p.re.FindAllStringIndex(text, -1)); c > 0 {
			hs = append(hs, hit{p.name, c})
		}
	}
	sort.SliceStable(hs, func(i, j int) bool { return hs[i].count > hs[j].count })
	total := 0
	var ex []string
	for _, h := range hs {
		total += h.count
		if len(ex) < n {
			if h.count > 1 {
				ex = append(ex, fmt.Sprintf("%s ×%d", h.name, h.count))
			} else {
				ex = append(ex, h.name)
			}
		}
	}
	return ex, total
}

func contexts(text string, re *regexp.Regexp, n int) []string {
	var out []string
	if n <= 0 {
		return nil
	}
	for _, loc := range re.FindAllStringIndex(text, n) {
		start, end := loc[0], loc[1]
		// 向两边各扩展约 8 个字
		s := start
		for i := 0; i < 8 && s > 0; i++ {
			s--
			for s > 0 && !utf8Start(text[s]) {
				s--
			}
		}
		e := end
		for i := 0; i < 8 && e < len(text); i++ {
			e++
			for e < len(text) && !utf8Start(text[e]) {
				e++
			}
		}
		out = append(out, strings.ReplaceAll(strings.TrimSpace(text[s:e]), "\n", " "))
	}
	return out
}

func utf8Start(b byte) bool { return b&0xC0 != 0x80 }
