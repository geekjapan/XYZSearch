// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"net/http"
	"path"
	"strings"
)

// Only constant categories are allowed in logs. Each * matches one job,
// session, page or agent name. The gateway's nativePath limits its alphabet.
type operationPatterns []struct{ pattern, name string }

var nativeOperations = operationPatterns{
	{"GET /agents/*/mcp", "mcp"},
	{"POST /agents/*/mcp", "mcp"},
	{"DELETE /agents/*/mcp", "mcp"},
	{"POST /v2/agent", "agent"},
	{"POST /v2/extract", "extract"},
	{"POST /v2/crawl", "crawl"},
	{"GET /v2/crawl/*", "crawl_status"},
	{"DELETE /v2/crawl/*", "crawl_cancel"},
	{"POST /v2/batch/scrape", "batch"},
	{"GET /v2/batch/scrape/*", "batch_status"},
	{"DELETE /v2/batch/scrape/*", "batch_cancel"},
	{"POST /v2/browser", "browser"},
	{"POST /v2/browser/*/execute", "browser_execute"},
	{"DELETE /v2/browser/*", "browser_close"},
	{"POST /v2/interact", "interact"},
	{"POST /v2/interact/*/execute", "interact_execute"},
	{"DELETE /v2/interact/*", "interact_close"},
	{"POST /v2/scrape/*/interact", "interact_execute"},
	{"DELETE /v2/scrape/*/interact", "interact_close"},
}

var legacyOnlyOperations = operationPatterns{
	{"GET /", "root"},
	{"GET /is-production", "production_check"},
	{"GET /v0/health/liveness", "liveness"},
	{"GET /v0/health/readiness", "readiness"},
	{"POST /v1/search", "search_v1"},
	{"POST /v1/map", "map_v1"},
	{"GET /v2/scrape/*", "scrape_status"},
	{"POST /v2/crawl/params-preview", "crawl_preview"},
	{"GET /v2/crawl/active", "crawl_active"},
	{"GET /v2/crawl/ongoing", "crawl_ongoing"},
	{"GET /v2/crawl/*/errors", "crawl_errors"},
	{"GET /v2/batch/scrape/*/errors", "batch_errors"},
	{"GET /v2/extract/*", "extract_status"},
	{"GET /v2/agent/*", "agent_status"},
	{"DELETE /v2/agent/*", "agent_cancel"},
	{"GET /v2/browser", "browser_list"},
	{"GET /v2/interact", "interact_list"},
	{"GET /v2/browser/*/replay", "browser_replay"},
	{"GET /v2/interact/*/replay", "interact_replay"},
	{"GET /v2/browser/*/replay/*", "browser_replay_page"},
	{"GET /v2/interact/*/replay/*", "interact_replay_page"},
}

func (patterns operationPatterns) match(method, raw string) string {
	key := method + " " + raw
	for _, op := range patterns {
		if ok, _ := path.Match(op.pattern, key); ok {
			if strings.Contains(op.pattern, "*") && !nativePath.MatchString(raw) {
				return ""
			}
			return op.name
		}
	}
	return ""
}

func operation(r *http.Request) string {
	return operationForReason(r, "")
}

func operationForReason(r *http.Request, reason routeReason) string {
	raw := r.URL.EscapedPath()
	if name := stateless[raw]; r.Method == http.MethodPost && name != "" {
		return name
	}
	if raw != path.Clean(raw) {
		return "other"
	}
	// The active and ongoing lists take precedence over GET /v2/crawl/*.
	if name := legacyOnlyOperations.match(r.Method, raw); name != "" {
		if reason == reasonLegacyOnly {
			return name
		}
		return "other"
	}
	if name := nativeOperations.match(r.Method, raw); name != "" {
		return name
	}
	return "other"
}

// Leave the original reason on the decision, including an unavailable
// candidate. A denied handoff must count against the retirement gate.
func withoutLegacy(d decision) decision {
	if d.dest != legacy {
		return d
	}
	d.dest = denied
	switch d.reason {
	case reasonUnverifiedIdentity:
		d.status = http.StatusForbidden
	case reasonLegacyOnly:
		d.status = http.StatusConflict
	case reasonNotReady, reasonRolloutStage:
		d.status = http.StatusServiceUnavailable
	default:
		d.status = http.StatusUnprocessableEntity
	}
	return d
}
