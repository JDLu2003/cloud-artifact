package lint

import (
	"bytes"
	"embed"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"sync"

	"gopkg.in/yaml.v3"
)

// 规则的内容（查什么、阈值、级别、提示）写在 rules/*.yaml 里；这个文件只负责读取、合并和校验。
// 字段含义见 docs/lint-rules.md。

//go:embed rules/*.yaml
var defaultRules embed.FS

type Pattern struct {
	Name  string `yaml:"name" json:"name,omitempty"`
	Regex string `yaml:"regex" json:"regex"`
}

type Examples struct {
	Hit  []string `yaml:"hit" json:"hit,omitempty"`
	Pass []string `yaml:"pass" json:"pass,omitempty"`
}

type Rule struct {
	ID           string    `yaml:"id" json:"id"`
	Level        string    `yaml:"level" json:"level"`
	Kind         string    `yaml:"kind" json:"kind"`
	Scope        string    `yaml:"scope" json:"scope,omitempty"`
	Lang         string    `yaml:"lang" json:"lang,omitempty"`
	Enabled      *bool     `yaml:"enabled" json:"-"`
	Message      string    `yaml:"message" json:"message"`
	MessageMixed string    `yaml:"message_mixed" json:"message_mixed,omitempty"`
	Words        []string  `yaml:"words" json:"words,omitempty"`
	Patterns     []Pattern `yaml:"patterns" json:"patterns,omitempty"`
	Exclude      []string  `yaml:"exclude" json:"exclude,omitempty"`
	Counter      string    `yaml:"counter" json:"counter,omitempty"`
	Split        string    `yaml:"split" json:"split,omitempty"`
	Each         string    `yaml:"each" json:"each,omitempty"`
	MaxRunes     int       `yaml:"max_runes" json:"max_runes,omitempty"`
	MinCount     int       `yaml:"min_count" json:"min_count,omitempty"`
	MinPerMille  float64   `yaml:"min_per_mille" json:"min_per_mille,omitempty"`
	MinRatio     float64   `yaml:"min_ratio" json:"min_ratio,omitempty"`
	MaxExamples  *int      `yaml:"max_examples" json:"max_examples,omitempty"`
	PerChars     int       `yaml:"per_chars" json:"per_chars,omitempty"`
	Base         int       `yaml:"base" json:"base,omitempty"`
	Examples     Examples  `yaml:"examples" json:"examples"`

	// 只在覆盖文件里用：在已有词表上增删。
	AddWords    []string `yaml:"add_words" json:"-"`
	RemoveWords []string `yaml:"remove_words" json:"-"`

	// Source 是这条规则最后一次被定义或修改的文件。
	Source string `yaml:"-" json:"source"`
	On     bool   `yaml:"-" json:"enabled"`

	phrases []phrase
	any     *regexp.Regexp // patterns 合成的一个正则（pattern、consistency）
	exclude []*regexp.Regexp
	counter *regexp.Regexp
	split   *regexp.Regexp
	each    *regexp.Regexp
}

type phrase struct {
	re   *regexp.Regexp
	name string
}

// Policy 是一组生效的规则。零值不可用，用 Default 或 Load 取得。
type Policy struct {
	rules []*Rule
	byID  map[string]*Rule
}

var (
	defaultOnce   sync.Once
	defaultPolicy *Policy
)

// Default 返回内置规则。内置规则有错是编译期问题，直接 panic（测试会先发现）。
func Default() *Policy {
	defaultOnce.Do(func() {
		p, err := Load("")
		if err != nil {
			panic(err)
		}
		defaultPolicy = p
	})
	return defaultPolicy
}

// Load 读取内置规则，再按文件名顺序叠加 dir 下的 *.yaml（dir 为空时只用内置规则）。
func Load(dir string) (*Policy, error) {
	p := &Policy{byID: map[string]*Rule{}}
	names, _ := fs.Glob(defaultRules, "rules/*.yaml")
	sort.Strings(names)
	for _, n := range names {
		b, _ := defaultRules.ReadFile(n)
		if err := p.add(n, b, false); err != nil {
			return nil, err
		}
	}
	for id := range builtinIDs {
		if p.byID[id] == nil {
			return nil, fmt.Errorf("内置规则缺少 %s 的定义", id)
		}
	}
	if dir != "" {
		files, err := filepath.Glob(filepath.Join(dir, "*.yaml"))
		if err != nil {
			return nil, err
		}
		more, _ := filepath.Glob(filepath.Join(dir, "*.yml"))
		files = append(files, more...)
		sort.Strings(files)
		if len(files) == 0 {
			return nil, fmt.Errorf("规则目录 %s 里没有 .yaml 文件", dir)
		}
		for _, f := range files {
			b, err := os.ReadFile(f)
			if err != nil {
				return nil, err
			}
			if err := p.add(f, b, true); err != nil {
				return nil, err
			}
		}
	}
	for _, r := range p.rules {
		if err := r.compile(); err != nil {
			return nil, fmt.Errorf("%s：规则 %s：%w", r.Source, r.ID, err)
		}
	}
	return p, nil
}

func (p *Policy) add(file string, b []byte, override bool) error {
	var doc struct {
		Rules []yaml.Node `yaml:"rules"`
	}
	dec := yaml.NewDecoder(bytes.NewReader(b))
	dec.KnownFields(true)
	if err := dec.Decode(&doc); err != nil {
		return fmt.Errorf("%s：%w", file, err)
	}
	for _, node := range doc.Rules {
		var head struct {
			ID string `yaml:"id"`
		}
		node.Decode(&head)
		if head.ID == "" {
			return fmt.Errorf("%s 第 %d 行：规则缺少 id", file, node.Line)
		}
		old := p.byID[head.ID]
		if old != nil && !override {
			return fmt.Errorf("%s：规则 %s 重复定义", file, head.ID)
		}
		var r Rule
		if old != nil {
			r = *old
		}
		if err := decodeStrict(&node, &r); err != nil {
			return fmt.Errorf("%s：规则 %s：%w", file, head.ID, err)
		}
		if old != nil && r.Kind != old.Kind {
			return fmt.Errorf("%s：规则 %s 不能改 kind", file, head.ID)
		}
		if old == nil && r.Kind == "builtin" && !builtinIDs[r.ID] {
			return fmt.Errorf("%s：没有名为 %s 的内置检查", file, r.ID)
		}
		r.Words = editWords(r.Words, r.AddWords, r.RemoveWords)
		r.AddWords, r.RemoveWords = nil, nil
		r.Source = file
		if err := r.validate(); err != nil {
			return fmt.Errorf("%s：规则 %s：%w", file, r.ID, err)
		}
		if old != nil {
			*old = r
		} else {
			nr := r
			p.rules = append(p.rules, &nr)
			p.byID[r.ID] = &nr
		}
	}
	return nil
}

// decodeStrict 把一条规则解到 r 上：只覆盖写出来的字段，拼错的字段名报错。
func decodeStrict(node *yaml.Node, r *Rule) error {
	b, err := yaml.Marshal(node)
	if err != nil {
		return err
	}
	dec := yaml.NewDecoder(bytes.NewReader(b))
	dec.KnownFields(true)
	return dec.Decode(r)
}

func editWords(words, add, remove []string) []string {
	if len(add) == 0 && len(remove) == 0 {
		return words
	}
	drop := map[string]bool{}
	for _, w := range remove {
		drop[w] = true
	}
	out := make([]string, 0, len(words)+len(add))
	for _, w := range append(append([]string{}, words...), add...) {
		if !drop[w] {
			out = append(out, w)
			drop[w] = true // 去重
		}
	}
	return out
}

var (
	kinds  = map[string]bool{"builtin": true, "phrases": true, "pattern": true, "consistency": true, "emphasis": true}
	scopes = map[string]bool{"text": true, "line": true, "label": true, "head-label": true, "heading": true, "clause": true, "sentence": true}
	levels = map[string]bool{"error": true, "warn": true, "info": true}
)

func (r *Rule) validate() error {
	if !levels[r.Level] {
		return fmt.Errorf("level 必须是 error、warn 或 info，现在是 %q", r.Level)
	}
	if !kinds[r.Kind] {
		return fmt.Errorf("未知的 kind %q", r.Kind)
	}
	if strings.TrimSpace(r.Message) == "" {
		return fmt.Errorf("缺少 message")
	}
	if r.Lang != "" && r.Lang != "zh" && r.Lang != "en" {
		return fmt.Errorf("lang 只能是 zh 或 en")
	}
	switch r.Kind {
	case "phrases":
		if r.Scope != "" && r.Scope != "text" {
			return fmt.Errorf("phrases 只能用于 text")
		}
		if len(r.Words) == 0 && len(r.Patterns) == 0 {
			return fmt.Errorf("phrases 需要 words 或 patterns")
		}
	case "pattern":
		if !scopes[r.Scope] {
			return fmt.Errorf("未知的 scope %q", r.Scope)
		}
		if len(r.Patterns) == 0 && r.Split == "" {
			return fmt.Errorf("pattern 需要 patterns 或 split")
		}
		if (r.Split == "") != (r.Each == "") {
			return fmt.Errorf("split 和 each 要一起写")
		}
	case "consistency":
		if len(r.Patterns) == 0 || r.Counter == "" {
			return fmt.Errorf("consistency 需要 patterns 和 counter")
		}
	case "emphasis":
		if r.PerChars <= 0 {
			return fmt.Errorf("emphasis 需要 per_chars")
		}
	}
	if r.Kind != "pattern" && (r.Split != "" || len(r.Exclude) > 0 || r.MaxRunes > 0) {
		return fmt.Errorf("split、each、exclude、max_runes 只用于 pattern")
	}
	r.On = r.Enabled == nil || *r.Enabled
	return nil
}

func (r *Rule) compile() error {
	r.phrases = nil
	for _, w := range r.Words {
		r.phrases = append(r.phrases, phrase{regexp.MustCompile(regexp.QuoteMeta(w)), w})
	}
	var alts []string
	for _, pt := range r.Patterns {
		re, err := regexp.Compile(pt.Regex)
		if err != nil {
			return fmt.Errorf("正则 %q：%w", pt.Regex, err)
		}
		name := pt.Name
		if name == "" {
			name = pt.Regex
		}
		r.phrases = append(r.phrases, phrase{re, name})
		alts = append(alts, "(?:"+pt.Regex+")")
	}
	if len(alts) > 0 {
		r.any = regexp.MustCompile(strings.Join(alts, "|"))
	}
	var err error
	r.exclude = nil
	for _, e := range r.Exclude {
		re, err := regexp.Compile(e)
		if err != nil {
			return fmt.Errorf("exclude %q：%w", e, err)
		}
		r.exclude = append(r.exclude, re)
	}
	if r.counter, err = compileOpt(r.Counter); err != nil {
		return fmt.Errorf("counter：%w", err)
	}
	if r.split, err = compileOpt(r.Split); err != nil {
		return fmt.Errorf("split：%w", err)
	}
	if r.each, err = compileOpt(r.Each); err != nil {
		return fmt.Errorf("each：%w", err)
	}
	return nil
}

func compileOpt(s string) (*regexp.Regexp, error) {
	if s == "" {
		return nil, nil
	}
	return regexp.Compile(s)
}

// Rules 返回全部规则（含已关闭的），按定义顺序。
func (p *Policy) Rules() []Rule {
	out := make([]Rule, len(p.rules))
	for i, r := range p.rules {
		out[i] = *r
	}
	return out
}

func (r *Rule) maxExamples() int {
	if r.MaxExamples != nil {
		return *r.MaxExamples
	}
	return 5
}

// warn 按规则生成一条提示；规则关闭时返回 nil。vars 填入 message 里的 {名字}。
func (p *Policy) warn(id, file string, count int, examples []string, vars map[string]string) []Warning {
	r := p.byID[id]
	if r == nil {
		panic("lint: 未定义的规则 " + id)
	}
	if !r.On {
		return nil
	}
	if n := r.maxExamples(); len(examples) > n {
		examples = examples[:n]
	}
	return []Warning{{Level: r.Level, Rule: id, File: file, Count: count, Message: fill(r.Message, vars), Examples: examples}}
}

func fill(msg string, vars map[string]string) string {
	for k, v := range vars {
		msg = strings.ReplaceAll(msg, "{"+k+"}", v)
	}
	return msg
}
