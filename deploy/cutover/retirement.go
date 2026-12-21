// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"net/http"
	"strings"
)

// Only constant categories are allowed in logs. Paths contain client names,
// OAuth-like job identifiers, session handles and sometimes search terms.
func operation(r *http.Request) string {
	raw := r.URL.EscapedPath()
	if name := stateless[raw]; name != "" {
		return name
	}
	parts := strings.Split(strings.TrimPrefix(raw, "/"), "/")
	if len(parts) == 3 && parts[0] == "agents" && parts[2] == "mcp" {
		return "mcp"
	}
	if len(parts) < 2 || parts[0] != "v2" {
		return "other"
	}
	segments := parts[1:]
	switch segments[0] {
	case "crawl", "batch":
		name := "crawl"
		if segments[0] == "batch" {
			if len(segments) < 2 || segments[1] != "scrape" {
				return "other"
			}
			name = "batch"
			segments = segments[1:]
		}
		if len(segments) == 2 && segments[1] != "" {
			if r.Method == "GET" {
				return name + "_status"
			}
			if r.Method == "DELETE" {
				return name + "_cancel"
			}
		}
		return name
	case "extract":
		return "extract"
	case "agent":
		return "agent"
	case "browser", "interact", "scrape":
		name := "interact"
		if segments[0] == "browser" {
			name = "browser"
		}
		if segments[0] == "scrape" {
			if len(segments) != 3 || segments[2] != "interact" {
				return "other"
			}
			if r.Method == "DELETE" {
				return "interact_close"
			}
			return "interact_execute"
		}
		if len(segments) == 1 {
			return name
		}
		if len(segments) == 2 && r.Method == "DELETE" {
			return name + "_close"
		}
		if len(segments) == 3 && segments[2] == "execute" {
			return name + "_execute"
		}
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
