package httpapi

import (
	"io"
	"net/http"
	"strings"
	"testing"
)

func TestViewPageOffersLoginOnlyToVisitors(t *testing.T) {
	e := setup(t)
	id := e.publishCollab(t, "unlisted")
	page := func(c *http.Client) string {
		t.Helper()
		resp, err := c.Get(e.ts.URL + "/a/" + id)
		if err != nil {
			t.Fatal(err)
		}
		defer resp.Body.Close()
		b, _ := io.ReadAll(resp.Body)
		return string(b)
	}

	anon := page(http.DefaultClient)
	if !strings.Contains(anon, ">登录</a>") || !strings.Contains(anon, "next=%2Fa%2F"+id+"#/login") {
		t.Fatalf("未登录时工具栏应有登录入口，登录后回到这个页面")
	}

	owner := newBrowser(e)
	if code, _ := owner.do(t, "POST", "/api/admin/login", map[string]string{"username": "admin", "password": "correct-horse"}); code != 200 {
		t.Fatalf("login: %d", code)
	}
	if strings.Contains(page(owner.c), ">登录</a>") {
		t.Fatalf("已登录不应再显示登录入口")
	}
}
