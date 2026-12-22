// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"net/url"
	"os"
	"regexp"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

type received struct {
	backend, host, uri, method, body string
	header                           http.Header
}

type fixture struct {
	*testing.T
	entry, stage string
	reply        string
	requests     chan received
	untagged     bool
	unhealthy    atomic.Bool
	checks       atomic.Int32
}

func setup(t *testing.T) *fixture { return setupMode(t, false) }

func setupMode(t *testing.T, disableLegacy bool) *fixture {
	return setupReply(t, disableLegacy, 200, "ok")
}

func setupReply(t *testing.T, disableLegacy bool, status int, reply string) *fixture {
	f := &fixture{T: t, reply: reply, untagged: true, stage: t.TempDir() + "/stage", requests: make(chan received, 10)}
	upstream := func(backend string) *url.URL {
		s := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path == "/readyz" && backend == "xyzsearch" {
				f.checks.Add(1)
				if r.Method != "GET" || r.URL.RawQuery != "" || r.ContentLength != 0 ||
					r.Header.Get("Authorization") != "" || r.Header.Get("Cookie") != "" ||
					r.Header.Get("Tailscale-User-Login") != "" || r.Header.Get("X-Api-Key") != "" {
					t.Error("preflight leaked client request")
				}
				if f.unhealthy.Load() {
					io.WriteString(w, `{"ready":true,"local_index":false}`)
				} else {
					io.WriteString(w, `{"ready":true,"local_index":true}`)
				}
				return
			}
			body, _ := io.ReadAll(r.Body)
			f.requests <- received{backend, r.Host, r.RequestURI, r.Method, string(body), r.Header.Clone()}
			w.Header().Set("X-XYZSearch-Backend", "bogus")
			w.WriteHeader(status)
			io.WriteString(w, reply)
		}))
		t.Cleanup(s.Close)
		u, _ := url.Parse(s.URL)
		return u
	}
	p := proxy{disableLegacy: disableLegacy, legacy: upstream("firecrawl"), xyz: upstream("xyzsearch"), token: "service", stageFile: f.stage, canary: netip.MustParseAddr("100.64.2.9")}
	entry := httptest.NewServer(&p)
	t.Cleanup(entry.Close)
	f.entry = entry.URL
	f.setStage("live")
	return f
}

func (f *fixture) setStage(stage string) {
	f.Helper()
	if err := os.WriteFile(f.stage+".new", []byte(stage+"\n"), 0600); err != nil {
		f.Fatal(err)
	}
	if err := os.Rename(f.stage+".new", f.stage); err != nil {
		f.Fatal(err)
	}
}

func (f *fixture) send(method, path, body, xff, auth, backend string, status int) received {
	f.Helper()
	req, err := http.NewRequest(method, f.entry+path, strings.NewReader(body))
	if err != nil {
		f.Fatal(err)
	}
	req.Host = "firecrawl:3002"
	req.Header.Set("Mcp-Session-Id", "mcp-session")
	req.Header.Set("Cookie", "session=old")
	if f.untagged {
		req.Header.Set("Tailscale-User-Login", "test")
	}
	req.Header.Set("X-Api-Key", "fc_key")
	req.Header.Set("Content-Type", "application/json; charset=utf-8")
	for _, v := range strings.Split(xff, "|") {
		req.Header.Add("X-Forwarded-For", v)
	}
	if auth != "" {
		for _, v := range strings.Split(auth, "|") {
			req.Header.Add("Authorization", v)
		}
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		f.Fatal(err)
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(resp.Body)
	if err != nil || resp.StatusCode != status {
		f.Fatalf("got status %d, want %d", resp.StatusCode, status)
	}
	if len(f.requests) == 0 && backend == "" {
		return received{}
	}
	if len(f.requests) != 1 || backend == "" {
		f.Fatalf("unexpected upstream request count %d", len(f.requests))
	}
	r := <-f.requests
	if r.backend != backend || resp.Header.Get("X-XYZSearch-Backend") != backend {
		f.Fatalf("backend %s, label %s, want %s", r.backend, resp.Header.Get("X-XYZSearch-Backend"), backend)
	}
	if r.uri != path || r.body != body || r.method != method || string(data) != f.reply {
		f.Fatal("proxy changed request or response")
	}
	if backend == "firecrawl" && (r.host != req.Host || r.header.Get("Authorization") != auth) {
		f.Fatal("legacy host or authorization changed")
	}
	return r
}

func setupWithLog(t *testing.T, backend, route string, status int, reason string) *fixture {
	t.Helper()
	expectLog(t, backend, route, status, reason)
	return setup(t)
}

func expectLog(t *testing.T, backend, route string, status int, reason string) {
	t.Helper()
	var lines strings.Builder
	output, flags := log.Writer(), log.Flags()
	log.SetOutput(&lines)
	log.SetFlags(0)
	t.Cleanup(func() {
		log.SetOutput(output)
		log.SetFlags(flags)
		if backend == "" {
			backend = "none"
		}
		want := fmt.Sprintf(`^backend=%s route=%s status=%d ms=[0-9]+ reason=%s\n$`, backend, route, status, reason)
		if !regexp.MustCompile(want).MatchString(lines.String()) {
			t.Errorf("got log %q, want %s", lines.String(), want)
		}
	})
}

func TestRoutingLog(t *testing.T) {
	const query = `{"query":"private-query"}`
	const key = "Bearer fc-private-key"
	for _, tc := range []struct {
		path, body, auth, backend, route, reason string
		status                                   int
	}{
		{"/v2/crawl/private-job", query, key, "firecrawl", "other", "legacy_only", 200},
		{"/agents/private-agent/mcp", query, "Bearer xyz_private", "xyzsearch", "mcp", "native", 200},
		{"/v2/search", query, key, "xyzsearch", "search", "translated", 200},
		{"/v2/%73earch", query, key, "firecrawl", "other", "noncanonical", 200},
		{"/v2/scrape", `{"url":"https://private.example/private-path","private-key":1}`, key, "firecrawl", "scrape", "unknown_field", 200},
		{"/v2/search", `{"query":"q","mode":"local","private-key":"private-value"}`, key, "", "search", "blocked", 422},
		{"/v2/search", `{"query":"private-query","skipTlsVerification":true}`, key, "", "search", "blocked", 422},
	} {
		t.Run(tc.reason, func(t *testing.T) {
			f := setupWithLog(t, tc.backend, tc.route, tc.status, tc.reason)
			f.send("POST", tc.path, tc.body, "100.64.2.9", tc.auth, tc.backend, tc.status)
		})
	}
}

func TestSearchFallbackLog(t *testing.T) {
	const query = `{"query":"private-query"}`
	const source = "100.64.2.9"
	for _, tc := range []struct {
		path, body, source, stage, reason string
		checks                            int32
	}{
		{"/v2/search?private-key=private-value", query, source, "live", "noncanonical", 0},
		{"/v2/search", strings.Repeat(" ", 65536) + query, source, "live", "content", 0},
		{"/v2/search", query, "100.64.2.8", "live", "unverified_identity", 0},
		{"/v2/search", query, source, "legacy", "rollout_stage", 0},
		{"/v2/search", `{"query":"q","private-key":"private-value","limit":11}`, source, "live", "unknown_field", 0},
		{"/v2/search", `{"query":"q","scrapeOptions":{"private-key":"private-value"}}`, source, "live", "unknown_field", 0},
		{"/v2/search", `{"query":"q","limit":11}`, source, "live", "unsupported_value", 0},
		{"/v2/search", `{"query":"q","scrapeOptions":{"formats":["private-format"]}}`, source, "live", "unsupported_value", 0},
		{"/v2/search", `{"query":"q","lang":"private-locale"}`, source, "live", "unsupported_locale", 0},
		{"/v2/search", `{"query":"q","sources":["news"],"scrapeOptions":{}}`, source, "live", "source_combination", 0},
		{"/v2/search", `{"query":"q","scrapeOptions":[]}`, source, "search", "unsupported_value", 0},
		{"/v2/search", `{"query":"q","scrapeOptions":false}`, source, "search", "unsupported_value", 0},
		{"/v2/search", query, source, "live", "not_ready", 1},
	} {
		t.Run(tc.reason, func(t *testing.T) {
			f := setupWithLog(t, "firecrawl", "search", 200, tc.reason)
			f.untagged = false
			f.unhealthy.Store(true)
			f.setStage(tc.stage)
			f.send("POST", tc.path, tc.body, tc.source, "Bearer fc-private-key", "firecrawl", 200)
			if n := f.checks.Load(); n != tc.checks {
				t.Errorf("got %d readiness checks, want %d", n, tc.checks)
			}
		})
	}
}

func TestStatefulFirecrawl(t *testing.T) {
	f := setup(t)
	for _, method := range []string{"GET", "DELETE"} {
		f.send(method, "/v2/crawl/07e1a991-6281-4e89-9e44-d1fee9f33cb4?skip=2&n=%2F;x&z=%zz", "", "100.64.2.9", "Bearer fc-key", "firecrawl", 200)
	}
	f.send("POST", "/v2/browser/abc%2Fdef/execute", `{"actions":[]}`, "100.64.2.9", "", "firecrawl", 200)
}

func TestNativeXYZ(t *testing.T) {
	f := setup(t)
	f.setStage("legacy")
	for _, path := range []string{"/v1/scrape", "/v2/crawl/123?skip=1", "/agents/read-only_1/mcp"} {
		r := f.send("POST", path, "{}", "", "Bearer xyz_test", "xyzsearch", 200)
		if r.host != "firecrawl:3002" || r.header.Get("Authorization") != "Bearer xyz_test" || r.header.Get("Mcp-Session-Id") != "mcp-session" {
			t.Fatal("native MCP identity changed")
		}
		if r.header.Get("Cookie") != "" || r.header.Get("X-Api-Key") != "" {
			t.Fatal("foreign credential reached native endpoint")
		}
	}
	for _, path := range []string{"/mcp", "/agents/reader/mcp", "/agents/reader/mcp/", "/%61gents/reader/mcp", "/api/v1/admin/stats", "/api/v1/tools/search", "/metrics", "/agents/../v2/search", "/v2/crawl/id?access_token=xyz_test", "/v2/crawl/id?apiKey=xyz%5Ftest"} {
		f.send("GET", path, "", "", "", "", 403)
	}
	for _, path := range []string{"/mcp", "/agents/reader/mcp/other", "/api/v1/scrape", "/v1/crawl", "/v2/../admin", "/v2/%2e%2e/metrics", "/v2%2fsearch"} {
		f.send("POST", path, "{}", "", "Bearer xyz_test", "", 403)
	}
	for _, auth := range []string{"Bearer xyz_", "bearer xyz_test", "Bearer   xyz_test", "xyz_test", "Bearer fc|Bearer xyz_test", "Bearer fc, Bearer xyz_test"} {
		f.send("POST", "/v2/search", `{"query":"x"}`, "100.64.2.9", auth, "", 403)
	}
}

func TestStageAndTailnetSource(t *testing.T) {
	f := setup(t)
	for _, tc := range []struct{ stage, xff, search, scrape string }{
		{"legacy", "100.64.2.9", "firecrawl", "firecrawl"},
		{"canary", "203.0.113.2, 100.64.2.9", "xyzsearch", "firecrawl"},
		{"canary", "100.64.2.9, 100.64.2.8", "firecrawl", "firecrawl"},
		{"canary", "100.64.2.9|100.64.2.8", "firecrawl", "firecrawl"},
		{"search", "100.100.1.2", "xyzsearch", "firecrawl"},
		{"search", "fd7a:115c:a1e0::1234", "xyzsearch", "firecrawl"},
		{"live", "100.127.255.254", "xyzsearch", "xyzsearch"},
		{"live", "100.128.1.2", "firecrawl", "firecrawl"},
		{"live", "fd7a:115c:a1e1::1234", "firecrawl", "firecrawl"},
		{"live", "100.64.2.9,", "firecrawl", "firecrawl"},
		{"live", "", "firecrawl", "firecrawl"},
		{"invalid", "100.64.2.9", "firecrawl", "firecrawl"},
	} {
		f.setStage(tc.stage)
		for _, path := range []string{"/v2/search", "/v2/map", "/v2/scrape", "/v1/scrape"} {
			body, want := `{"url":"https://example.org/"}`, tc.search
			if path == "/v2/search" {
				body = `{"query":"q"}`
			}
			if strings.HasSuffix(path, "scrape") || (path == "/v2/map" && tc.stage == "canary") {
				want = tc.scrape
			}
			r := f.send("POST", path, body, tc.xff, "Bearer fc-key", want, 200)
			if want == "xyzsearch" {
				if r.header.Get("Authorization") != "Bearer service" || r.host != "firecrawl:3002" {
					t.Fatal("incorrect translated identity")
				}
				for _, key := range []string{"Cookie", "X-Api-Key", "X-Forwarded-For", "Mcp-Session-Id", "Tailscale-User-Login"} {
					if r.header.Get(key) != "" {
						t.Fatal("forwarded", key)
					}
				}
			}
		}
	}
	f.setStage("live")
	for _, path := range []string{"/v2/search/", "/v2/%73earch", "/v2/search?client=x", "/v1/search", "/v2/agent", "/v2/crawl", "/v2/batch/scrape", "/v2/interact"} {
		f.send("POST", path, `{"query":"q"}`, "100.64.2.9", "", "firecrawl", 200)
	}
	f.send("GET", "/v2/search", "", "100.64.2.9", "", "firecrawl", 200)
	if err := os.Remove(f.stage); err != nil {
		t.Fatal(err)
	}
	f.send("POST", "/v2/search", `{"query":"q"}`, "100.64.2.9", "", "firecrawl", 200)
	f.send("POST", "/v2/search", `{"query":"q","mode":"local"}`, "100.64.2.9", "", "", 422)
}

func TestRestrictedServiceToken(t *testing.T) {
	f := setup(t)
	const source = "100.64.2.9"
	const sdk = `"onlyMainContent":true,"removeBase64Images":true,"blockAds":true,"fastMode":false,"mobile":false,"storeInCache":true,"maxAge":14400000`
	for _, tc := range []struct{ path, body string }{
		{"/v2/search", `{"query":"x","timeout":15000}`},
		{"/v2/search", `{"query":"x","mode":"local","timeout":1}`},
		{"/v2/search", `{"query":"x","timeout":300000,"scrapeOptions":{"formats":["markdown"]}}`},
		{"/v2/search", `{"query":"x","limit":2,"origin":"python-sdk","integration":"test","lang":"en","country":"US","includeDomains":["example.org"],"excludeDomains":[],"sources":["images","web","news"]}`},
		{"/v2/search", `{"query":"x","sources":["web"],"scrapeOptions":{"formats":["markdown"],` + sdk + `}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"actions":[]}}`},
		{"/v2/search", `{"query":"x","ignoreInvalidURLs":false,"asyncScraping":false,"highlights":false,"scrapeOptions":{"formats":[],"skipTlsVerification":false,"waitFor":0,` + sdk + `}}`},
		{"/v2/map", `{"url":"https://example.org/","search":"x","sitemap":"skip","includeSubdomains":false,"limit":200,"links":true,"searchResults":false}`},
		{"/v2/scrape", `{"url":"https://example.org/","formats":["links","markdown"],"skipTlsVerification":false,"timeout":11000,` + sdk + `}`},
		{"/v2/scrape", `{"url":"https://example.org/","formats":["rawHtml"],"onlyMainContent":false,"waitFor":500,"timeout":11000,"maxAge":0}`},
		{"/v1/scrape", `{"url":"https://example.org/","formats":["markdown"]}`},
	} {
		f.send("POST", tc.path, tc.body, source, "", "xyzsearch", 200)
	}
	for _, tc := range []struct{ path, body string }{
		{"/v2/search", `{"query":"x","timeout":0}`},
		{"/v2/search", `{"query":"x","timeout":300001}`},
		{"/v2/search", `{"query":"x","timeout":"15000"}`},
		{"/v2/search", `{"query":"x","timeout":1.5}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"timeout":15000}}`},
		{"/v2/search", `{"query":"x","limit":11}`},
		{"/v2/search", `{"query":"x","sources":[{"type":"web","tbs":"qdr:d"}]}`},
		{"/v2/search", `{"query":"x","sources":["news"],"scrapeOptions":{}}`},
		{"/v2/search", `{"query":"x","sources":[{"type":"news"}],"scrapeOptions":{}}`},
		{"/v2/search", `{"query":"x","sources":[{"type":"web"},{"type":"web"}],"scrapeOptions":{}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"formats":["html"]}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"formats":[{"type":"markdown","extra":true}]}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"formats":["markdown",{"type":"markdown"}]}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"formats":[{"type":"html"}]}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"formats":[{"type":"markdown","extra":{"x":1,"x":2}}]}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"formats":{"type":"html","type":"markdown"}}}`},
		{"/v2/search", `{"query":"x","toolDetail":"full"}`},
		{"/v2/search", `{"query":"x","domainTools":true}`},
		{"/v2/search", `{"query":"x","enrichment":null}`},
		{"/v2/search", `{"query":"x","alexandria":false}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"actions":[{"type":"click"}]}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"waitFor":1}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"waitFor":null}}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"actions":null}}`},
		{"/v2/search", `{"query":"x","ignoreInvalidURLs":true}`},
		{"/v2/search", `{"query":"x","asyncScraping":null}`},
		{"/v2/search", `{"query":"x","asyncScraping":true}`},
		{"/v2/search", `{"query":"x","highlights":"false"}`},
		{"/v2/search", `{"query":"x","scrapeOptions":{"mobile":true}}`},
		{"/v2/search", `{"query":"x","location":"here"}`},
		{"/v2/search", `{"query":"x","scrapeOptions":null}`},
		{"/v2/scrape?skipTlsVerification=false", `{"url":"https://example.org/"}`},
		{"/v2/map", `{"url":"https://example.org/","scrapeOptions":[{"a":1,"a":2}]}`},
		{"/v2/scrape", `{"url":"https://example.org/","sources":[{"type":"web","type":"images"}]}`},
		{"/v2/scrape", `{"url":"https://example.org/","formats":[{"type":"html","type":"markdown"}]}`},
		{"/v2/map", `{"url":"https://example.org/","scrapeOptions":{"formats":[{"type":"html","type":"markdown"}]}}`},
		{"/v2/map", `{"url":"https://example.org/","ignoreQueryParameters":true}`},
		{"/v2/map", `{"url":"https://example.org/","sitemap":"wrong"}`},
		{"/v2/map", `{"url":"https://example.org/","limit":201}`},
		{"/v2/map", `{"url":"https://example.org/","limit":"1"}`},
		{"/v1/scrape", `{"url":"https://example.org/","onlyMainContent":false}`},
	} {
		f.send("POST", tc.path, tc.body, source, "Bearer fc-key", "firecrawl", 200)
	}
	for _, opt := range []string{`"keepSession":true`, `"actions":[{"type":"click"}]`, `"formats":["pdf"]`, `"formats":[]`, `"formats":["markdown"],"onlyMainContent":false`, `"blockAds":false`, `"fastMode":true`, `"maxAge":-1`, `"timeout":0`, `"storeInCache":0`, `"headers":{}`, `"origin":{}`} {
		f.send("POST", "/v2/scrape", `{"url":"https://example.org/",`+opt+`}`, source, "Bearer fc-key", "firecrawl", 200)
	}
}

func TestClientDefaultsWithoutLegacy(t *testing.T) {
	for _, tc := range []struct{ name, path, body string }{
		{"search", "/v2/search", `{"query":"q","sources":[{"type":"web"}],"ignoreInvalidURLs":false,"toolDetail":"compact","domainTools":false,"enrichment":false}`},
		{"markdown", "/v2/search", `{"query":"q","scrapeOptions":{"formats":[{"type":"markdown"}]}}`},
		{"map", "/v2/map", `{"url":"https://example.org/","sitemap":"include","includeSubdomains":false,"ignoreQueryParameters":false}`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := setupMode(t, true)
			f.send("POST", tc.path, tc.body, "100.64.2.9", "", "xyzsearch", 200)
		})
	}
}

func TestExchangeRefusalGoesOnlyToLivePrimary(t *testing.T) {
	const path, ip = "/v2/search", "100.64.2.9"
	const mixed = `{"query":"q","sources":["web","alexandria"],"domainTools":true}`
	old := setup(t)
	old.send("POST", path, mixed, ip, "Bearer fc-key", "firecrawl", 200)
	f := setupReply(t, true, 403, `{"success":false,"error":"Exchange is not enabled for this team."}`)
	for _, body := range []string{
		mixed,
		`{"query":"q","sources":[{"type":"web"},{"type":"alexandria"}],"toolDetail":"compact","domainTools":true,"scrapeOptions":{"formats":[{"type":"markdown"}]}}`,
		`{"query":"q","sources":["web","images","news","alexandria"],"domainTools":false}`,
	} {
		r := f.send("POST", path, body, ip, "Bearer fc-key", "xyzsearch", 403)
		if r.header.Get("Authorization") != "Bearer service" || r.header.Get("Cookie") != "" || r.header.Get("X-Api-Key") != "" {
			t.Fatal("incorrect identity for Exchange preflight")
		}
	}
	for _, body := range []string{
		`{"query":"q","sources":["alexandria"]}`,
		`{"query":"q","sources":["web",{"type":"alexandria"}]}`,
		`{"query":"q","sources":["web","alexandria","alexandria"]}`,
		`{"query":"q","sources":["web","web","alexandria"]}`,
		`{"query":"q","sources":["web","alexandria"],"domainTools":null}`,
		`{"query":"q","sources":["web","alexandria"],"enrichment":true}`,
		`{"query":"q","sources":["news","alexandria"],"scrapeOptions":{}}`,
		`{"query":"q","sources":["web","alexandria"],"scrapeOptions":{"skipTlsVerification":true}}`,
		strings.Repeat(" ", 65536) + mixed,
	} {
		f.send("POST", path, body, ip, "", "", 422)
	}
	f.send("POST", path, `{"query":"q","sources":["web","alexandria"],"domainTools":true,"domainT\u006fols":false}`, ip, "", "", 400)
	f.send("POST", path, mixed, "203.0.113.1", "", "", 403)
	f.unhealthy.Store(true)
	f.send("POST", path, mixed, ip, "", "", 503)
	f.unhealthy.Store(false)
	for _, stage := range []string{"legacy", "canary"} {
		f.setStage(stage)
		f.send("POST", path, mixed, ip, "", "", 503)
	}
	f.setStage("search")
	f.send("POST", path, mixed, ip, "", "", 422)
}

// tools/test_v2.py sends the same bodies directly to the primary.
func TestExchangeRequestsMatchPrimary(t *testing.T) {
	data, err := os.ReadFile("testdata/exchange-requests.jsonl")
	if err != nil {
		t.Fatal(err)
	}
	for _, line := range strings.Split(strings.TrimSpace(string(data)), "\n") {
		var c struct {
			Name, Body string
			Gateway    int
		}
		if err := json.Unmarshal([]byte(line), &c); err != nil {
			t.Fatal(err)
		}
		t.Run(c.Name, func(t *testing.T) {
			f := setupReply(t, true, 403, "refused")
			backend := ""
			if c.Gateway == 403 {
				backend = "xyzsearch"
			}
			f.send("POST", "/v2/search", c.Body, "100.64.2.9", "", backend, c.Gateway)
		})
	}
}

func TestSearchSourceObjects(t *testing.T) {
	f := setup(t)
	const ip = "100.64.2.9"
	const web = `{"query":"q","sources":[{"type":"web"}]}`
	f.setStage("canary")
	f.send("POST", "/v2/search", web, ip, "", "xyzsearch", 200)
	f.send("POST", "/v2/search", `{"query":"q","sources":[{"type":"news"}]}`, ip, "", "firecrawl", 200)
	f.setStage("live")
	for _, body := range []string{
		`{"query":"q","sources":[{"type":"images"},{"type":"web"},{"type":"news"}]}`,
		`{"query":"q","sources":[{"type":"web"},{"type":"web"}]}`,
		`{"query":"q","sources":[{"t\u0079pe":"web"}],"scrapeOptions":{}}`,
	} {
		f.send("POST", "/v2/search", body, ip, "", "xyzsearch", 200)
	}
	for _, value := range []string{
		`null`, `[]`, `[null]`, `[{}]`, `[["web"]]`, `{"type":"web"}`,
		`[{"type":"web"},"images"]`, `["news",{"type":"web"}]`, `[{"type":null}]`,
		`[{"Type":"web"}]`, `[{"type":"Web"}]`, `[{"type":"other"}]`,
		`[{"type":"web","filters":[]}]`, `[{"type":"web","Type":"news"}]`,
		`[{"type":"web"},{"type":"images"},{"type":"news"},{"type":"web"}]`,
	} {
		f.send("POST", "/v2/search", `{"query":"q","sources":`+value+`}`, ip, "", "firecrawl", 200)
		f.send("POST", "/v2/search", `{"query":"q","mode":"local","sources":`+value+`}`, ip, "", "", 422)
	}
}

func TestNoPolicyDowngrade(t *testing.T) {
	f := setup(t)
	const source = "100.64.2.9"
	for _, stage := range []string{"legacy", "canary", "search", "live", "bad"} {
		f.setStage(stage)
		for _, tc := range []struct{ path, body string }{
			{"/v2/search", `{"query":"q","mode":"local","timeout":300001}`},
			{"/v2/search", `{"query":"q","mode":"local","unknown":1}`},
			{"/v2/search", `{"query":"q","mode":"local","asyncScraping":true}`},
			{"/v2/search", `{"query":"q","mode":"local","enrichment":true}`},
			{"/v2/search", `{"query":"q","mode":"local","scrapeOptions":{"formats":[{"type":"markdown","options":{}}]}}`},
			{"/v2/map", `{"url":"https://example.org/","mode":"local","ignoreQueryParameters":null}`},
			{"/v2/search", `{"query":"q","mode":"local","scrapeOptions":{"waitFor":1}}`},
			{"/v2/search", `{"query":"q","mode":"local","scrapeOptions":{"actions":[{"type":"click"}]}}`},
			{"/v2/search", `{"query":"q","m\u006fde":"local_only","sources":["other"]}`},
			{"/v2/search/", `{"query":"q","mode":"local"}`},
			{"/v2/%73earch", `{"query":"q","mode":"local_only"}`},
			{"/v2/search?mode=local", `{"query":"q"}`},
			{"/v2/scrape", `{"url":"u","actions":[],"skipTlsVerification":true}`},
			{"/v1/scrape", `{"url":"u","skipTlsVerification":true}`},
			{"/v2/search", `{"query":"q","scrapeOptions":{"skipTlsVerification":true}}`},
		} {
			f.send("POST", tc.path, tc.body, source, "", "", 422)
		}
		f.send("POST", "/v2/search", `{"query":"q","mode":"local"}`, "203.0.113.1", "", "", 422)
		for _, path := range []string{"/v2/search", "/v2/map"} {
			body := `{"query":"q","mode":"local_only"}`
			if path == "/v2/map" {
				body = `{"url":"https://example.org/","mode":"local"}`
			}
			if stage == "legacy" || stage == "bad" || (stage == "canary" && path == "/v2/map") {
				f.send("POST", path, body, source, "", "", 422)
			} else {
				f.send("POST", path, body, source, "", "xyzsearch", 200)
			}
		}
	}
	f.setStage("live")
	for _, body := range []string{
		`{"query":"q","mode":"local","mode":"auto"}`,
		`{"query":"q","sources":[{"type":"images","type":"web"}]}`,
		`{"query":"q","sources":{"type":"images","type":"web"}}`,
		`{"query":"q","sources":[{"type":"web","filters":{"a":1,"a":2}}]}`,
		`{"query":"q","sources":["news",{"type":"web","t\u0079pe":"web"}]}`,
		`{"query":"q","scrapeOptions":{"formats":[{"type":"html","t\u0079pe":"markdown"}]}}`,
		`{"query":"q","skipTlsVerification":true,"skipTlsVerification":false}`,
		`{"query":"q","scrapeOptions":{"skipTlsVerification":true,"skipTlsVerification":false}}`,
		`{"query":"q"} {"mode":"local"}`, `{"query":`,
	} {
		f.send("POST", "/v2/search", body, source, "", "", 400)
	}
	f.send("POST", "/v2/search", strings.Repeat(" ", 65536)+`{"query":"q","mode":"local"}`, source, "", "", 422)
}

func TestNoReplay(t *testing.T) {
	var legacyCalls, xyzCalls atomic.Int32
	old := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { legacyCalls.Add(1) }))
	defer old.Close()
	candidate := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == "GET" && r.URL.Path == "/readyz" {
			io.WriteString(w, `{"ready":true,"local_index":true}`)
			return
		}
		switch xyzCalls.Add(1) {
		case 2:
			c, _, _ := w.(http.Hijacker).Hijack()
			c.Close()
			return
		case 3:
			w.WriteHeader(http.StatusGatewayTimeout)
		default:
			w.WriteHeader(http.StatusUnprocessableEntity)
		}
		io.WriteString(w, `{"success":false}`)
	}))
	defer candidate.Close()
	stage := t.TempDir() + "/stage"
	if err := os.WriteFile(stage, []byte("live"), 0600); err != nil {
		t.Fatal(err)
	}
	p := proxy{legacy: origin(old.URL, false), xyz: origin(candidate.URL, true), token: "service", stageFile: stage}
	entry := httptest.NewServer(&p)
	defer entry.Close()
	for i, status := range []int{422, 502, 504} {
		body := `{"query":"q"}`
		if status == 504 {
			body = `{"query":"q","timeout":1}`
		}
		req, _ := http.NewRequest("POST", entry.URL+"/v2/search", strings.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("X-Forwarded-For", "100.65.0.1")
		req.Header.Set("Tailscale-User-Login", "test")
		resp, err := entry.Client().Do(req)
		if err != nil {
			t.Fatal(err)
		}
		data, err := io.ReadAll(resp.Body)
		resp.Body.Close()
		if err != nil || resp.StatusCode != status || resp.Header.Get("X-XYZSearch-Backend") != "xyzsearch" {
			t.Fatalf("unexpected status %d", resp.StatusCode)
		}
		if status != 502 && string(data) != `{"success":false}` {
			t.Fatal("refusal changed")
		}
		if xyzCalls.Load() != int32(i+1) || legacyCalls.Load() != 0 {
			t.Fatal("replayed request")
		}
	}
}

func TestJobTimeoutAfterAcceptIsNeverReplayed(t *testing.T) {
	var legacyCalls, accepted atomic.Int32
	old := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {
		legacyCalls.Add(1)
	}))
	defer old.Close()
	cancelled := make(chan struct{}, 2)
	candidate := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, err := io.ReadAll(r.Body); err != nil || r.Method != "POST" || r.URL.Path != "/v2/crawl" {
			t.Error("unexpected request")
			return
		}
		accepted.Add(1)
		select {
		case <-r.Context().Done():
			cancelled <- struct{}{}
		case <-time.After(3 * time.Second):
			t.Error("target never saw client timeout")
		}
	}))
	defer candidate.Close()
	entry := httptest.NewServer(&proxy{legacy: origin(old.URL, false), xyz: origin(candidate.URL, true)})
	defer entry.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 500*time.Millisecond)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, "POST", entry.URL+"/v2/crawl", strings.NewReader(`{"url":"https://example.org/"}`))
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer xyz_test")
	if res, err := entry.Client().Do(req); !errors.Is(err, context.DeadlineExceeded) {
		if res != nil {
			res.Body.Close()
		}
		t.Fatalf("expected a timeout after acceptance, got %v", err)
	}
	select {
	case <-cancelled:
	case <-time.After(2 * time.Second):
		t.Fatal("request was not accepted or cancelled")
	}
	entry.Close() // Wait for the proxy to finish before counting.
	if accepted.Load() != 1 || legacyCalls.Load() != 0 {
		t.Fatal("a submitted crawl was replayed")
	}
}

func TestStreamLegacyResults(t *testing.T) {
	release := make(chan struct{})
	finish := sync.OnceFunc(func() { close(release) })
	old := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Length", "6")
		io.WriteString(w, "one")
		w.(http.Flusher).Flush()
		<-release
		io.WriteString(w, "two")
	}))
	defer old.Close()
	entry := httptest.NewServer(&proxy{legacy: origin(old.URL, false)})
	defer entry.Close()
	defer finish()
	client := entry.Client()
	client.Timeout = 3 * time.Second
	resp, err := client.Get(entry.URL + "/v2/crawl/abc")
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	chunk := make([]byte, 3)
	if _, err = io.ReadFull(resp.Body, chunk); err != nil || string(chunk) != "one" {
		t.Fatal("first chunk buffered")
	}
	finish()
	if _, err = io.ReadFull(resp.Body, chunk); err != nil || string(chunk) != "two" {
		t.Fatal("last chunk missing")
	}
}

func TestOnlyPlainSearchStartsTheCutover(t *testing.T) {
	f := setup(t)
	for _, stage := range []string{"canary", "search"} {
		f.setStage(stage)
		f.send("POST", "/v2/search", `{"query":"q","scrapeOptions":{"formats":["markdown"]}}`, "100.64.2.9", "", "firecrawl", 200)
	}
	f.setStage("live")
	f.untagged = false
	f.send("POST", "/v2/search", `{"query":"q"}`, "100.64.2.5", "", "firecrawl", 200)
	f.send("POST", "/v2/search", `{"query":"q"}`, "100.64.2.9", "", "xyzsearch", 200)
}

func TestLegacyOptionsStayOnFirecrawl(t *testing.T) {
	f := setup(t)
	const source = "100.64.2.9"
	for _, path := range []string{"/v1/scrape", "/v2/scrape"} {
		f.send("POST", path, `{"url":"https://example.org/","waitFor":5000}`, source, "", "xyzsearch", 200)
		f.send("POST", path, `{"url":"https://example.org/","waitFor":5001}`, source, "", "firecrawl", 200)
	}
	for _, args := range []string{`"lang":"en","country":"US"`, `"lang":"ja","country":"JP"`, `"lang":"ja"`, `"country":"us"`} {
		f.send("POST", "/v2/search", `{"query":"abc",`+args+`}`, source, "", "xyzsearch", 200)
	}
	for _, args := range []string{`"lang":"ja","country":"US"`, `"country":"JP"`, `"lang":"de","country":"DE"`, `"lang":"zz"`} {
		f.send("POST", "/v2/search", `{"query":"abc",`+args+`}`, source, "", "firecrawl", 200)
	}
	for _, stage := range []string{"legacy", "live"} {
		f.setStage(stage)
		f.send("POST", "/v2/scrape", `{"url":"https://example.org/","actions":[{"type":"write","text":"`+strings.Repeat("x", 66000)+`"}]}`, source, "", "firecrawl", 200)
	}
}

func TestUnreadyBeforeDispatch(t *testing.T) {
	f := setup(t)
	f.unhealthy.Store(true)
	const source = "100.64.2.9"
	for _, path := range []string{"/v2/map", "/v2/search", "/v2/scrape", "/v1/scrape"} {
		body := `{"url":"https://example.org/"}`
		if path == "/v2/search" {
			body = `{"query":"q"}`
		}
		f.send("POST", path, body, source, "Bearer fc-test", "firecrawl", 200)
	}
	f.send("POST", "/v2/search", `{"query":"q","mode":"local"}`, source, "", "xyzsearch", 200)
	f.send("POST", "/v2/search", `{"query":"q"}`, source, "Bearer xyz_test", "xyzsearch", 200)
	f.send("POST", "/v2/crawl", `{"url":"https://example.org/"}`, source, "", "firecrawl", 200)
	if f.checks.Load() != 4 {
		t.Fatal("unexpected probe count", f.checks.Load())
	}
	f.unhealthy.Store(false)
	f.send("POST", "/v2/search", `{"query":"q"}`, source, "Bearer fc-test", "xyzsearch", 200)
}

func TestBoundUpstreams(t *testing.T) {
	for _, tc := range []struct {
		raw            string
		legacy, native bool
	}{
		{"http://127.0.0.1:3002", true, true},
		{"http://[::1]:3002/", true, true},
		{"http://100.64.0.1:18081", false, true},
		{"http://10.0.0.2:3002", false, false},
		{"http://example.com:3002", false, false},
		{"http://127.0.0.1:0", false, false},
		{"http://127.0.0.1:3002/path", false, false},
	} {
		if (origin(tc.raw, false) != nil) != tc.legacy || (origin(tc.raw, true) != nil) != tc.native {
			t.Error("unexpected destination allowed for", tc.raw)
		}
	}
}
