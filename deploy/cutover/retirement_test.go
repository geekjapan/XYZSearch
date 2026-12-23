// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"
	"testing"
)

func TestDisabledLegacyNeverReceivesARequest(t *testing.T) {
	f := setupMode(t, true)
	const source = "100.64.2.9"
	const query = `{"query":"private"}`
	const old = "Bearer fc-test"
	const fresh = "Bearer xyz_test"
	// Both a compatibility search and a dedicated job remain possible.
	f.send("POST", "/v2/search", query, source, old, "xyzsearch", 200)
	f.send("POST", "/v2/search", `{"query":"q","sources":[{"type":"web"}]}`, source, old, "xyzsearch", 200)
	f.send("POST", "/v2/crawl", "{}", source, fresh, "xyzsearch", 200)
	f.send("GET", "/v2/crawl/job", "", source, fresh, "xyzsearch", 200)
	f.send("DELETE", "/v2/crawl/job", "", source, fresh, "xyzsearch", 200)
	for _, tc := range []struct {
		path, body string
		status     int
	}{
		{"/v2/search", `{"query":"private","unsupported":1}`, 422},
		{"/v2/search", `{"query":"private","limit":100}`, 422},
		{"/v2/crawl", "{}", 409},
		{"/v2/batch/scrape/job", "{}", 409},
		{"/v2/browser/job/execute", "{}", 409},
		{"/v1/unknown", "{}", 409},
	} {
		f.send("POST", tc.path, tc.body, source, old, "", tc.status)
	}
	f.send("GET", "/v2/crawl/job", "", source, old, "", 409)
	f.send("DELETE", "/v2/crawl/job", "", source, old, "", 409)
	f.send("POST", "/v2/search", query, "127.0.0.1", old, "", 403)
	f.unhealthy.Store(true)
	f.send("POST", "/v2/search", query, source, old, "", 503)
	f.send("POST", "/v2/search", `{"query":"q","mode":"local"}`, source, old, "xyzsearch", 200)
	f.setStage("legacy")
	f.send("POST", "/v2/search", query, source, old, "", 503)
	f.send("POST", "/v2/search", query, source, fresh, "xyzsearch", 200)
}

func TestOptionalFirecrawlCannotLoopThroughTheGateway(t *testing.T) {
	for _, disabled := range []bool{false, true} {
		f := setupMode(t, disabled)
		for _, endpoint := range []string{"/v2/search", "/v2/scrape"} {
			req, _ := http.NewRequest("POST", f.entry+endpoint, strings.NewReader("{}"))
			req.Header.Set("X-XYZSearch-Firecrawl", "1")
			res, err := http.DefaultClient.Do(req)
			if err != nil {
				t.Fatal(err)
			}
			res.Body.Close()
			if res.StatusCode != 508 || len(f.requests) != 0 || f.checks.Load() > 0 {
				t.Fatal("recursive request was not rejected before dispatch")
			}
		}
	}
}

func TestOperationNamesContainNoRequestValues(t *testing.T) {
	for _, tc := range []struct{ method, uri, op string }{
		{"POST", "/v1/scrape", "scrape_v1"},
		{"POST", "/v2/search", "search"},
		{"POST", "/v2/map", "map"},
		{"POST", "/v2/scrape", "scrape"},
		{"GET", "/v2/crawl/private-id?skip=0", "crawl_status"},
		{"GET", "/v2/crawl/Job-1_a.b~", "crawl_status"},
		{"GET", "/v2/crawl/params-preview", "crawl_status"},
		{"DELETE", "/v2/crawl/active", "crawl_cancel"},
		{"DELETE", "/v2/crawl/private-id", "crawl_cancel"},
		{"POST", "/v2/crawl", "crawl"},
		{"GET", "/v2/batch/scrape/private-id", "batch_status"},
		{"DELETE", "/v2/batch/scrape/private-id", "batch_cancel"},
		{"POST", "/v2/batch/scrape", "batch"},
		{"POST", "/v2/browser", "browser"},
		{"DELETE", "/v2/browser/private-id", "browser_close"},
		{"POST", "/v2/interact", "interact"},
		{"POST", "/v2/interact/private-id/execute", "interact_execute"},
		{"DELETE", "/v2/scrape/private-id/interact", "interact_close"},
		{"POST", "/v2/browser/private-id/execute", "browser_execute"},
		{"DELETE", "/v2/interact/private-id", "interact_close"},
		{"POST", "/v2/scrape/private-id/interact", "interact_execute"},
		{"POST", "/v2/agent", "agent"},
		{"POST", "/v2/extract", "extract"},
		{"POST", "/agents/private-user/mcp", "mcp"},
		{"GET", "/agents/private_user/mcp", "mcp"},
		{"DELETE", "/agents/private-user/mcp", "mcp"},
		{"GET", "/v1/scrape", "other"},
		{"GET", "/v2/search", "other"},
		{"HEAD", "/v2/crawl/job", "other"},
		{"POST", "/v2/crawl/private-job", "other"},
		{"DELETE", "/v2/crawl", "other"},
		{"GET", "/v2/crawl/", "other"},
		{"GET", "/v2/crawl/.", "other"},
		{"DELETE", "/v2/batch/scrape/..", "other"},
		{"GET", "/v2/crawl/id%2Fpart", "other"},
		{"GET", "/v2/batch/scrape/id%5Cpart", "other"},
		{"POST", "/v2/extract/", "other"},
		{"POST", "/v2/browser//execute", "other"},
		{"GET", "/v2/interact/private-id/execute", "other"},
		{"GET", "/v2/scrape/private-id/interact", "other"},
		{"PUT", "/agents/private-user/mcp", "other"},
		{"GET", "/agents/private.user/mcp", "other"},
		{"GET", "/agents//mcp", "other"},
		{"POST", "/v2/unknown/private-id", "other"},
	} {
		r, _ := http.NewRequest(tc.method, tc.uri, nil)
		if got := operation(r, reasonNative); got != tc.op {
			t.Errorf("%s %s got %v, want %v", tc.method, tc.uri, got, tc.op)
		}
	}
}

func TestUnsupportedNativeOperationLog(t *testing.T) {
	for _, tc := range []struct{ method, path string }{
		{"GET", "/v2/agent/private-job"},
		{"POST", "/v2/agent/private-job/extra"},
		{"GET", "/v2/browser"},
		{"GET", "/v2/crawl/private-job/errors"},
		{"GET", "/v2/crawl/active"},
		{"GET", "/v2/crawl/ongoing"},
	} {
		t.Run(tc.method+" "+tc.path, func(t *testing.T) {
			f := setupWithLog(t, "xyzsearch", "other", 200, "native")
			f.send(tc.method, tc.path, "", "100.64.2.9", "Bearer xyz_private", "xyzsearch", 200)
		})
	}
}

func TestLegacyOnlyOperationLog(t *testing.T) {
	// The Python journal reader checks these same HTTP cases.
	data, err := os.ReadFile("testdata/legacy-operations.tsv")
	if err != nil {
		t.Fatal(err)
	}
	rows := strings.Split(strings.TrimSpace(string(data)), "\n")
	if len(rows) != len(legacyOnlyOperations) {
		t.Fatal("legacy operation list changed")
	}
	for _, row := range rows {
		fields := strings.Fields(row)
		if len(fields) != 3 {
			t.Fatal("expected method, path and operation")
		}
		method, path, name := fields[0], fields[1], fields[2]
		t.Run(name, func(t *testing.T) {
			f := setupWithLog(t, "firecrawl", name, 200, "legacy_only")
			f.send(method, path, "", "100.64.2.9", "Bearer fc-private", "firecrawl", 200)
		})
		t.Run("denied/"+name, func(t *testing.T) {
			expectLog(t, "", name, 409, "legacy_only")
			f := setupMode(t, true)
			f.send(method, path, "", "100.64.2.9", "Bearer fc-private", "", 409)
		})
	}
}

// Clients check GET / before a search or scrape. The gateway answers it, so
// this check alone does not keep the old server in use.
func TestRootIsAnsweredAtTheGateway(t *testing.T) {
	for _, disabled := range []bool{false, true} {
		for _, stage := range []string{"live", "legacy"} {
			t.Run(fmt.Sprintf("%s/disabled=%v", stage, disabled), func(t *testing.T) {
				expectLog(t, "edge", "root", 200, "static")
				f := setupMode(t, disabled)
				f.setStage(stage)
				f.unhealthy.Store(true)
				req, _ := http.NewRequest("GET", f.entry+"/", nil)
				req.Header.Set("Authorization", "Bearer fc-private")
				res, err := http.DefaultClient.Do(req)
				if err != nil {
					t.Fatal(err)
				}
				defer res.Body.Close()
				body, _ := io.ReadAll(res.Body)
				const want = `{"message":"Firecrawl API","documentation_url":"https://docs.firecrawl.dev"}`
				if res.StatusCode != 200 || string(body) != want ||
					res.Header.Get("Content-Type") != "application/json; charset=utf-8" ||
					res.Header.Get("Access-Control-Allow-Origin") != "*" ||
					res.Header.Get("X-XYZSearch-Backend") != "edge" {
					t.Fatalf("got %d %q %v", res.StatusCode, body, res.Header)
				}
				if len(f.requests) != 0 || f.checks.Load() != 0 {
					t.Fatal("root check reached a backend")
				}
			})
		}
	}
}

func TestOnlyPlainRootIsAnsweredAtTheGateway(t *testing.T) {
	f := setup(t)
	const source = "100.64.2.9"
	f.send("POST", "/", "{}", source, "Bearer fc-key", "firecrawl", 200)
	f.send("GET", "//", "", source, "Bearer fc-key", "firecrawl", 200)
	f.send("GET", "/", "", source, "Bearer xyz_test", "", 403)
	f.send("GET", "/?apiKey=xyz_test", "", source, "", "", 403)
}

func TestUnrecognizedLegacyOperationLog(t *testing.T) {
	for _, tc := range []struct{ method, path string }{
		{"GET", "/v2/browser/private-id/replay/"},
		{"GET", "/v2/browser/private-id/replay/2/extra"},
		{"GET", "/v2/interact/private-id/replay/%2F"},
		{"GET", "/v2/crawl//errors"},
		{"GET", "/v2/extract/.."},
		{"GET", "/v2/agent/private-id/status"},
		{"POST", "/v2/browser/private-id/replay"},
		{"POST", "/is-production"},
		{"GET", "/v1/search"},
	} {
		t.Run(tc.method+" "+tc.path, func(t *testing.T) {
			f := setupWithLog(t, "firecrawl", "other", 200, "legacy_only")
			f.send(tc.method, tc.path, "", "100.64.2.9", "Bearer fc-private", "firecrawl", 200)
		})
	}
}
