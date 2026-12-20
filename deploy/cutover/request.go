// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"bytes"
	"encoding/json"
	"io"
	"math"
	"mime"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"
)

type fields map[string]any
type check func(any) bool
type schema map[string]check

func text(v any) bool           { _, ok := v.(string); return ok }
func oneOf(values ...any) check { return func(v any) bool { return slices.Contains(values, v) } }
func unsigned(min, max uint64) check {
	return func(v any) bool {
		num, _ := v.(json.Number)
		n, err := strconv.ParseUint(string(num), 10, 64)
		return err == nil && n >= min && n <= max
	}
}
func list(min, max int, element check) check {
	return func(v any) bool {
		a, ok := v.([]any)
		if !ok || len(a) < min || len(a) > max {
			return false
		}
		for _, item := range a {
			if !element(item) {
				return false
			}
		}
		return true
	}
}

var (
	boolean = oneOf(true, false)
	mode    = oneOf("local", "local_only", "auto", "external", "external_only", "local_first", "hybrid")
	sdk     = schema{
		"blockAds": oneOf(true), "removeBase64Images": oneOf(true),
		"fastMode": oneOf(false), "mobile": oneOf(false),
		"storeInCache": boolean, "maxAge": unsigned(0, math.MaxUint64),
	}
	markdown = schema{
		"onlyMainContent": oneOf(true),
		"formats":         list(1, 1, oneOf("markdown")),
	}
	scrape = schema{
		"url": text, "timeout": unsigned(1, math.MaxUint32), "waitFor": unsigned(0, 5000),
		"onlyMainContent": boolean, "skipTlsVerification": oneOf(false), "keepSession": oneOf(false),
		"formats": list(1, 5, oneOf("markdown", "links", "rawHtml", "html")),
	}
	discovery = schema{
		"url": text, "search": func(v any) bool { s, ok := v.(string); return ok && len(s) <= 512 },
		"sitemap": oneOf("include", "only", "skip"), "mode": mode, "limit": unsigned(1, 200),
		"includeSubdomains": boolean, "searchResults": boolean, "links": boolean,
	}
	search = schema{
		"query": text, "limit": unsigned(1, 10), "lang": text, "mode": mode,
		"country":        text,
		"includeDomains": list(0, math.MaxInt, text), "excludeDomains": list(0, math.MaxInt, text),
		"sources":       list(1, 3, oneOf("web", "images", "news")),
		"scrapeOptions": func(v any) bool { opt, ok := v.(fields); return ok && opt.matches(markdown, sdk) },
	}
)

func (f fields) localeSupported() bool {
	lang, specified := f["lang"].(string)
	if country, ok := f["country"].(string); ok {
		if !specified {
			lang = "en"
		}
		lang += "-" + country
	}
	switch strings.ToLower(lang) {
	case "", "ja", "en", "ja-jp", "en-us":
		return true
	}
	return false
}

func (f fields) matches(primary, extra schema) bool {
	for key, v := range f {
		test := primary[key]
		if test == nil {
			test = extra[key]
		}
		if test == nil || !test(v) {
			return false
		}
	}
	return true
}

func (f fields) supported(route string) bool {
	for _, key := range []string{"origin", "integration"} {
		if v, ok := f[key]; ok && !text(v) {
			return false
		}
		delete(f, key)
	}
	if route == "search" {
		q, _ := f["query"].(string)
		if f["scrapeOptions"] != nil && f["sources"] != nil && !list(1, 1, oneOf("web"))(f["sources"]) {
			return false
		}
		return strings.TrimSpace(q) != "" && utf8.RuneCountInString(q) <= 2048 && f.matches(search, nil) && f.localeSupported()
	}
	u, _ := f["url"].(string)
	if strings.TrimSpace(u) == "" {
		return false
	}
	if route == "map" {
		return f.matches(discovery, nil)
	}
	formats, _ := f["formats"].([]any)
	if f["onlyMainContent"] == false && (len(formats) == 0 || slices.Contains(formats, any("markdown"))) {
		return false
	}
	return f.matches(scrape, sdk)
}

// Decode the two option objects key by key. A second occurrence must never
// override an earlier privacy or TLS restriction, even when a key was escaped.
func readFields(raw []byte, root bool) fields {
	d := json.NewDecoder(bytes.NewReader(raw))
	d.UseNumber()
	if token, err := d.Token(); err != nil || token != json.Delim('{') {
		return nil
	}
	f := make(fields)
	for d.More() {
		t, err := d.Token()
		key, ok := t.(string)
		if _, seen := f[key]; err != nil || !ok || seen {
			return nil
		}
		var value any
		if root && strings.EqualFold(key, "scrapeOptions") {
			var raw json.RawMessage
			if d.Decode(&raw) != nil {
				return nil
			}
			if raw[0] == '{' {
				opt := readFields(raw, false)
				if opt == nil {
					return nil
				}
				value = opt
			}
		} else if d.Decode(&value) != nil {
			return nil
		}
		f[key] = value
	}
	if token, err := d.Token(); err != nil || token != json.Delim('}') {
		return nil
	}
	if _, err := d.Token(); err != io.EOF {
		return nil
	}
	return f
}

func (p *proxy) stateless(r *http.Request, route string) (destination, int) {
	const maxBody = 10 << 20
	const maxTranslated = 64 << 10
	if len(r.Header.Values("Content-Encoding")) != 0 {
		return denied, http.StatusUnsupportedMediaType
	}
	if r.ContentLength > maxBody {
		return denied, http.StatusRequestEntityTooLarge
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, maxBody+1))
	r.Body.Close()
	if err != nil {
		return denied, http.StatusBadRequest
	}
	if len(body) > maxBody {
		return denied, http.StatusRequestEntityTooLarge
	}
	r.Body = io.NopCloser(bytes.NewReader(body))
	f := readFields(body, true)
	if f == nil || !utf8.Valid(body) {
		return denied, http.StatusBadRequest
	}
	requiresXYZ := false
	for key, value := range f {
		if strings.EqualFold(key, "mode") {
			requiresXYZ = true
		}
		if strings.EqualFold(key, "skipTlsVerification") && value != false {
			return denied, http.StatusUnprocessableEntity
		}
		if opt, ok := value.(fields); ok {
			for k, v := range opt {
				if strings.EqualFold(k, "mode") || strings.EqualFold(k, "skipTlsVerification") && v != false {
					return denied, http.StatusUnprocessableEntity
				}
			}
		}
	}
	media, _, err := mime.ParseMediaType(r.Header.Get("Content-Type"))
	exact := stateless[r.URL.EscapedPath()] == route && r.URL.RawQuery == "" && !r.URL.ForceQuery
	if exact && len(body) <= maxTranslated && len(r.Header.Values("Content-Type")) == 1 && err == nil && media == "application/json" && p.enabled(r, route, f) && f.supported(route) {
		if !requiresXYZ && !p.ready(r.Context()) {
			return legacy, 0
		}
		return translated, 0
	}
	if requiresXYZ {
		return denied, http.StatusUnprocessableEntity
	}
	return legacy, 0
}
