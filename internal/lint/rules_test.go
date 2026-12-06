package lint

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// 每条规则自带的例句：hit 必须命中，pass 不能命中。语言门槛另有测试，这里不管。
func TestRuleExamples(t *testing.T) {
	for _, r := range Default().rules {
		if r.Kind == "builtin" || r.Kind == "emphasis" {
			continue
		}
		if r.Kind != "emphasis" && len(r.Examples.Hit) == 0 && len(r.Examples.Pass) == 0 {
			t.Errorf("%s：没有例句", r.ID)
		}
		for _, ex := range r.Examples.Hit {
			if len(r.eval(exampleProse(r, ex))) == 0 {
				t.Errorf("%s 应命中：%q", r.ID, ex)
			}
		}
		for _, ex := range r.Examples.Pass {
			if ws := r.eval(exampleProse(r, ex)); len(ws) > 0 {
				t.Errorf("%s 不应命中：%q（%v）", r.ID, ex, ws[0].Examples)
			}
		}
	}
}

func exampleProse(r *Rule, ex string) *prose {
	if r.Scope == "heading" {
		return newProse("t", "", strings.Split(ex, "\n"), 0)
	}
	return newProse("t", ex, nil, 0)
}

func TestEveryBuiltinDefined(t *testing.T) {
	p := Default()
	for id := range builtinIDs {
		if r := p.byID[id]; r == nil || r.Kind != "builtin" {
			t.Errorf("内置检查 %s 在规则文件里没有 kind: builtin 的定义", id)
		}
	}
	for _, r := range p.rules {
		if r.Kind == "builtin" && !builtinIDs[r.ID] {
			t.Errorf("规则文件里的 %s 没有对应的内置检查", r.ID)
		}
	}
}

func TestLangGate(t *testing.T) {
	short := `<title>页</title><style>:root{color-scheme:light}</style><p>我们使用GitHub登录。</p>`
	if _, ok := run(short)["zh-spacing"]; ok {
		t.Error("汉字不足 20 个时不按中文检查")
	}
}

func writeRules(t *testing.T, body string) string {
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "site.yaml"), []byte(body), 0o644); err != nil {
		t.Fatal(err)
	}
	return dir
}

func TestOverride(t *testing.T) {
	dir := writeRules(t, `rules:
  - id: zh-buzzword
    add_words: [生态位]
    remove_words: [赋能]
  - id: zh-jinxing
    enabled: false
  - id: heading-question
    level: info
  - id: no-dark-mode
    message: 本站只做浅色页面。
  - id: site-term
    kind: pattern
    scope: text
    level: warn
    message: 用“成员”，不用“会员”。
    patterns: [{regex: 会员}]
`)
	p, err := Load(dir)
	if err != nil {
		t.Fatal(err)
	}
	r := p.byID["zh-buzzword"]
	has := map[string]bool{}
	for _, w := range r.Words {
		has[w] = true
	}
	if !has["生态位"] || has["赋能"] || !has["闭环"] {
		t.Errorf("词表增删不对：%v", r.Words)
	}
	if r.Message != Default().byID["zh-buzzword"].Message || r.Source != filepath.Join(dir, "site.yaml") {
		t.Error("没写的字段应沿用默认值，来源应指向覆盖文件")
	}
	if p.byID["zh-jinxing"].On || p.byID["heading-question"].Level != "info" {
		t.Error("enabled 或 level 没有生效")
	}
	if Default().byID["zh-buzzword"].Words[0] != "赋能" || !Default().byID["zh-jinxing"].On {
		t.Error("覆盖不能改动内置规则")
	}
	ws := rules(p.Check(Input{Files: map[string][]byte{"index.html": []byte(
		`<title>页</title><p>会员可以在这里查看自己的生态位，这段文字足够长，用来触发中文的检查规则。</p>`)},
		AllPaths: map[string]bool{"index.html": true}, Entry: "index.html"}))
	if ws["site-term"].Level != "warn" || ws["no-dark-mode"].Message != "本站只做浅色页面。" {
		t.Errorf("新规则或改写的提示没有生效：%v", keys(ws))
	}
	if w := ws["zh-buzzword"]; len(w.Examples) != 1 || w.Examples[0] != "生态位" {
		t.Errorf("追加的词应命中：%+v", w)
	}
}

func TestOverrideErrors(t *testing.T) {
	for name, body := range map[string]string{
		"拼错字段":       "rules:\n  - id: zh-buzzword\n    add_word: [x]\n",
		"级别":         "rules:\n  - id: zh-buzzword\n    level: high\n",
		"正则":         "rules:\n  - id: x\n    kind: pattern\n    scope: text\n    level: warn\n    message: m\n    patterns: [{regex: '('}]\n",
		"改 kind":     "rules:\n  - id: zh-buzzword\n    kind: pattern\n    scope: text\n",
		"新增 builtin": "rules:\n  - id: my-check\n    kind: builtin\n    level: warn\n    message: m\n",
		"缺 message":  "rules:\n  - id: x\n    kind: pattern\n    scope: text\n    level: warn\n    patterns: [{regex: a}]\n",
	} {
		if _, err := Load(writeRules(t, body)); err == nil {
			t.Errorf("%s：应拒绝加载", name)
		}
	}
	if _, err := Load(t.TempDir()); err == nil {
		t.Error("空目录应报错，避免路径写错却悄悄只用默认规则")
	}
}
