// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestCheckSearch(t *testing.T) {
	binary := filepath.Join(t.TempDir(), "cutover")
	if out, err := exec.Command("go", "build", "-o", binary, ".").CombinedOutput(); err != nil {
		t.Fatalf("build failed: %v\n%s", err, out)
	}
	run := func(t *testing.T, stdin io.Reader, status int, args ...string) string {
		t.Helper()
		cmd := exec.Command(binary, args...)
		cmd.Stdin = stdin
		var stderr strings.Builder
		cmd.Stderr = &stderr
		out, err := cmd.Output()
		if cmd.ProcessState == nil || cmd.ProcessState.ExitCode() != status || stderr.Len() != 0 {
			t.Fatalf("want exit %d, got %v with stderr %q", status, err, stderr.String())
		}
		return string(out)
	}

	const query = `{"query":"private-query"}`
	full := query + strings.Repeat(" ", 65536-len(query))
	for _, tc := range []struct {
		name, body, result, reason, scope string
	}{
		{"plain", query, "compatible", "translated", "search"},
		{"source objects", `{"query":"q","sources":[{"type":"web"}],"scrapeOptions":{}}`, "compatible", "translated", "search"},
		{"disabled exchange", `{"query":"q","sources":["web","alexandria"],"domainTools":true}`, "legacy", "unsupported_value", "search"},
		{"rich source", `{"query":"q","sources":[{"type":"news","tbs":"qdr:d"}]}`, "legacy", "unsupported_value", "search"},
		{"pinned mixed sources", `{"query":"q","mode":"local","sources":["web",{"type":"news"}]}`, "blocked", "unsupported_value", "search"},
		{"missing query", `{}`, "legacy", "unsupported_value", "search"},
		{"limit", full, "compatible", "translated", "search"},
		{"pinned", `{"query":"q","mode":"local","scrapeOptions":{"skipTlsVerification":false,"blockAds":true}}`, "compatible", "translated", "search"},
		{"unknown", `{"query":"private-query","private-key":"private-value","scrapeOptions":{"timeout":10}}`, "legacy", "unknown_field", "search"},
		{"option", `{"query":"q","scrapeOptions":{"timeout":10}}`, "legacy", "unknown_field", "scrapeOptions"},
		{"value", `{"query":"q","limit":11}`, "legacy", "unsupported_value", "search"},
		{"locale", `{"query":"q","lang":"de"}`, "legacy", "unsupported_locale", "search"},
		{"sources", `{"query":"q","sources":["news"],"scrapeOptions":{"timeout":10}}`, "legacy", "source_combination", "search"},
		{"pinned unknown", `{"query":"q","mode":"local","location":"private"}`, "blocked", "unknown_field", "search"},
		{"past week", `{"query":"q","limit":10,"tbs":"qdr:w"}`, "compatible", "translated", "search"},
		{"past day outside", `{"query":"q","mode":"external","sources":[{"type":"web"}],"includeDomains":[],"tbs":"qdr:d"}`, "compatible", "translated", "search"},
		{"past week and limit", `{"query":"q","limit":15,"tbs":"qdr:w"}`, "legacy", "unsupported_value", "search"},
		{"past hour", `{"query":"q","tbs":"qdr:h"}`, "legacy", "unsupported_value", "search"},
		{"null period", `{"query":"q","tbs":null}`, "legacy", "unsupported_value", "search"},
		{"past week local", `{"query":"q","mode":"local","tbs":"qdr:w"}`, "blocked", "unsupported_value", "search"},
		{"past week hybrid", `{"query":"q","mode":"hybrid","tbs":"qdr:w"}`, "blocked", "unsupported_value", "search"},
		{"past week news", `{"query":"q","sources":["news"],"tbs":"qdr:w"}`, "legacy", "unsupported_value", "search"},
		{"past week pages", `{"query":"q","scrapeOptions":{},"tbs":"qdr:w"}`, "legacy", "unsupported_value", "search"},
		{"past week domain", `{"query":"q","excludeDomains":["private.example"],"tbs":"qdr:w"}`, "legacy", "unsupported_value", "search"},
		{"mixed case", `{"query":"q","MoDe":"local"}`, "blocked", "unknown_field", "search"},
		{"pinned option", `{"query":"q","mode":"local","scrapeOptions":{"waitFor":1}}`, "blocked", "unsupported_value", "scrapeOptions"},
		{"nested mode", `{"query":"q","private-key":1,"ScrapeOptions":{"MoDE":"local"}}`, "blocked", "blocked", "search"},
		{"TLS", `{"query":"q","SkipTlsVerification":"false"}`, "blocked", "blocked", "search"},
		{"nested null TLS", `{"query":"q","scrapeOptions":{"skipTlsVerification":null}}`, "blocked", "blocked", "search"},
		{"nested TLS", `{"query":"q","scrapeOptions":{"skipTlsVerification":true}}`, "blocked", "blocked", "search"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			status := 1
			if tc.result == "compatible" {
				status = 0
			}
			got := run(t, strings.NewReader(tc.body), status, "-check-search")
			want := fmt.Sprintf(`{"result":%q,"reason":%q,"scope":%q}`, tc.result, tc.reason, tc.scope) + "\n"
			if got != want {
				t.Errorf("got %q, want %q", got, want)
			}
		})
	}

	dir, err := os.Open(".")
	if err != nil {
		t.Fatal(err)
	}
	defer dir.Close()
	for _, input := range []io.Reader{
		dir, strings.NewReader(""), strings.NewReader("[]"), strings.NewReader(`{"query":`),
		strings.NewReader(query + "{}"), strings.NewReader(query + "x"), strings.NewReader(full + " "),
		strings.NewReader("{\"query\":\"\xff\"}"),
		strings.NewReader(`{"query":"q","qu\u0065ry":"secret"}`),
		strings.NewReader(`{"query":"q","sources":[{"type":"news","t\u0079pe":"web"}]}`),
		strings.NewReader(`{"query":"q","scrapeOptions":{"mode":"a","m\u006fde":"b"}}`),
	} {
		got := run(t, input, 1, "-check-search")
		if got != `{"result":"invalid","reason":"invalid_input","scope":"search"}`+"\n" {
			t.Errorf("unexpected invalid input report %q", got)
		}
	}
	for _, args := range [][]string{
		{"-help", "--check-search=false"}, {"-check-search=true"},
		{"-listen", "-check-search"}, {"--check-search", "-listen", "private-arg"},
		{"-check-search", "private-arg"}, {"-token-file", "private-path", "-check-search"},
		{"-check-search", "-check-search"}, {"-check-search", "-help"}, {"-help", "-check-search"},
	} {
		got := run(t, strings.NewReader(query), 1, args...)
		if got != "" {
			t.Errorf("unexpected mixed flags output %q", got)
		}
	}
	if got := run(t, strings.NewReader(query), 0, "--check-search"); got != `{"result":"compatible","reason":"translated","scope":"search"}`+"\n" {
		t.Errorf("unexpected alias output %q", got)
	}
	help, err := exec.Command(binary, "-help").CombinedOutput()
	if err != nil || !strings.Contains(string(help), "-listen") || !strings.Contains(string(help), "-check-search") {
		t.Errorf("missing flag in help: %v, %q", err, help)
	}
}
