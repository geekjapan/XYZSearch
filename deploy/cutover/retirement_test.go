// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"net/http"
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
		{"GET", "/v2/crawl/private-id?skip=0", "crawl_status"},
		{"DELETE", "/v2/crawl/private-id", "crawl_cancel"},
		{"POST", "/v2/crawl", "crawl"},
		{"GET", "/v2/batch/scrape/private-id", "batch_status"},
		{"DELETE", "/v2/batch/scrape/private-id", "batch_cancel"},
		{"POST", "/v2/batch/scrape", "batch"},
		{"POST", "/v2/browser", "browser"},
		{"POST", "/v2/browser/private-id/execute", "browser_execute"},
		{"DELETE", "/v2/interact/private-id", "interact_close"},
		{"POST", "/v2/scrape/private-id/interact", "interact_execute"},
		{"POST", "/v2/agent", "agent"},
		{"POST", "/v2/extract", "extract"},
		{"POST", "/agents/private-user/mcp", "mcp"},
		{"POST", "/v2/unknown/private-id", "other"},
	} {
		r, _ := http.NewRequest(tc.method, tc.uri, nil)
		if got := operation(r); got != tc.op {
			t.Errorf("got %v, want %v", got, tc.op)
		}
	}
}
