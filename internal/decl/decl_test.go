package decl

import (
	"strings"
	"testing"
)

func TestParse(t *testing.T) {
	d, err := Parse([]byte(`{"connections":{"tasks":"store","votes":{"use":"store","do":{"set":"guest","remove":"author"},"limit":50},"inbox":"inbox"}}`))
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(d.Order, ",") != "tasks,votes,inbox" {
		t.Fatalf("order %v", d.Order)
	}
	v := d.Conn("votes")
	if v.Do["set"] != Guest || v.Do["remove"] != Author || v.Do["add"] != Member || v.Do["clear"] != Owner || v.Limit != 50 {
		t.Fatalf("votes %+v", v)
	}
	if d.Conn("inbox").Read != Owner || d.Conn("tasks").Read != Reader {
		t.Fatal("default read")
	}
	all, err := Parse([]byte(`{"connections":{"wall":{"use":"store","do":"author"}}}`))
	if err != nil {
		t.Fatal(err)
	}
	if w := all.Conn("wall"); w.Do["update"] != Author || w.Do["add"] != Member || w.Do["clear"] != Owner {
		t.Fatalf("do=author should only apply to record actions: %+v", w.Do)
	}
}

func TestParseErrors(t *testing.T) {
	cases := map[string]string{
		`{"connections":{"tasks":"stor"}}`:                            "最接近的是 store",
		`{"connections":{"me":"store"}}`:                              "保留名字",
		`{"connections":{"Tasks":"store"}}`:                           "不合法",
		`{"connections":{"t":{"use":"store","write":"guest"}}}`:       "不认识的字段",
		`{"connections":{"t":{"use":"store","do":{"ad":"guest"}}}}`:   "最接近的是 add",
		`{"connections":{"t":{"use":"store","do":{"add":"reader"}}}}`: "读者没有身份",
		`{"connections":{"t":{"use":"store","do":{"add":"author"}}}}`: "不能设为 author",
		`{"connections":{"t":"./rules.js"}}`:                          "脚本后端",
		`{"connections":{"t":"@box"}}`:                                "外接后端",
		`{"connections":{"t":"room"}}`:                                "还没有实现",
		`{"tasks":"store"}`:                                           "不认识的字段",
		`not json`:                                                    "不是合法的 JSON",
	}
	for src, want := range cases {
		_, err := Parse([]byte(src))
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Errorf("%s: got %v, want %q", src, err, want)
		}
	}
}
