// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"io"
	"unicode/utf8"
)

const compatible = "compatible"

// Keep every value from a fixed vocabulary. No client strings belong in output.
type searchReport struct {
	Result string      `json:"result"`
	Reason routeReason `json:"reason"`
	Scope  string      `json:"scope"`
}

// Assume a canonical live request from a verified caller to a ready primary.
// This tests the body only. Do not load credentials or probe either backend.
func checkSearch(in io.Reader) searchReport {
	invalid := searchReport{"invalid", "invalid_input", "search"}
	body, err := io.ReadAll(io.LimitReader(in, maxTranslated+1))
	if err != nil || len(body) > maxTranslated || !utf8.Valid(body) {
		return invalid
	}
	f := readFields(body, "search")
	if f == nil {
		return invalid
	}
	policy := f.policy()
	if policy == rejectBody {
		return searchReport{"blocked", reasonBlocked, "search"}
	}
	reason, scope := f.validate("search")
	if reason == "" {
		return searchReport{compatible, reasonTranslated, "search"}
	}
	if !policy.canFallback() {
		return searchReport{"blocked", reason, scope}
	}
	return searchReport{"legacy", reason, scope}
}
