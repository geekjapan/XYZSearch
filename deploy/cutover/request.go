// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"bytes"
	"encoding/json"
	"io"
	"maps"
	"math"
	"mime"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"
)

const maxTranslated = 64 << 10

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
	searchScrape = schema{
		"onlyMainContent": oneOf(true), "skipTlsVerification": oneOf(false),
		"formats": nameList(0, 1, oneOf("markdown")), "waitFor": unsigned(0, 0),
		"actions": list(0, 0, nil),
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
		"ignoreQueryParameters": oneOf(false),
	}
	search = schema{
		"query": text, "limit": unsigned(1, 10), "lang": text, "mode": mode,
		"country": text, "timeout": unsigned(1, 300000),
		"tbs":               oneOf("qdr:d", "qdr:w", "qdr:m", "qdr:y"),
		"ignoreInvalidURLs": oneOf(false), "asyncScraping": oneOf(false), "highlights": oneOf(false),
		"toolDetail": oneOf("compact"), "domainTools": oneOf(false), "enrichment": oneOf(false),
		"includeDomains": list(0, math.MaxInt, text), "excludeDomains": list(0, math.MaxInt, text),
		"sources":       nameList(1, 3, oneOf("web", "images", "news")),
		"scrapeOptions": func(v any) bool { _, ok := v.(fields); return ok },
	}
)

func nameList(min, max int, name check) check {
	names := list(min, max, name)
	objects := list(min, max, func(v any) bool {
		object, _ := v.(fields)
		return len(object) == 1 && name(object["type"])
	})
	return func(v any) bool { return names(v) || objects(v) }
}

func (f fields) exchangePreflight() bool {
	sources, _ := f["sources"].([]any)
	if !nameList(2, 4, text)(sources) {
		return false
	}
	ordinary := make([]any, 0, len(sources))
	for _, source := range sources {
		if object, ok := source.(fields); ok {
			source = object["type"]
		}
		if source == "alexandria" {
			continue
		}
		if slices.Contains(ordinary, source) {
			return false
		}
		ordinary = append(ordinary, source)
	}
	if len(ordinary) != len(sources)-1 {
		return false
	}
	if tools, present := f["domainTools"]; present && !boolean(tools) {
		return false
	}
	// CLI and MCP can retry without implicit discovery. Check that shape
	// against the ordinary policy, but send the primary the original body.
	retry := maps.Clone(f)
	retry["sources"] = ordinary
	retry["domainTools"] = false
	return retry.unsupported("search") == ""
}

func (f fields) webOnly() bool {
	sources, set := f["sources"]
	return !set || nameList(1, 1, oneOf("web"))(sources)
}

// The primary answers tbs from SearXNG, with web hits only. It never sends a
// search pinned to local data there.
func (f fields) recentSupported() bool {
	mode, pinned := f["mode"]
	for _, key := range []string{"includeDomains", "excludeDomains"} {
		if domains, _ := f[key].([]any); len(domains) != 0 {
			return false
		}
	}
	return f.webOnly() && f["scrapeOptions"] == nil &&
		(!pinned || oneOf("auto", "external", "external_only")(mode))
}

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

func (f fields) mismatch(primary, extra schema) routeReason {
	var reason routeReason
	for key, v := range f {
		test := primary[key]
		if test == nil {
			test = extra[key]
		}
		if test == nil {
			return reasonUnknownField
		}
		if !test(v) {
			reason = reasonUnsupportedValue
		}
	}
	return reason
}

func (f fields) unsupported(route string) routeReason {
	reason, _ := f.validate(route)
	return reason
}

func (f fields) validate(route string) (reason routeReason, scope string) {
	for _, key := range []string{"origin", "integration"} {
		if v, ok := f[key]; ok && !text(v) {
			return reasonUnsupportedValue, route
		}
		delete(f, key)
	}
	if route == "search" {
		q, _ := f["query"].(string)
		if strings.TrimSpace(q) == "" || utf8.RuneCountInString(q) > 2048 {
			return reasonUnsupportedValue, route
		}
		if reason := f.mismatch(search, nil); reason != "" {
			return reason, route
		}
		if f["tbs"] != nil && !f.recentSupported() {
			return reasonUnsupportedValue, route
		}
		if !f.localeSupported() {
			return reasonUnsupportedLocale, route
		}
		if opt, ok := f["scrapeOptions"].(fields); ok {
			if !f.webOnly() {
				return reasonSourceCombination, route
			}
			if reason := opt.mismatch(searchScrape, sdk); reason != "" {
				return reason, "scrapeOptions"
			}
		}
		return "", route
	}
	u, _ := f["url"].(string)
	if strings.TrimSpace(u) == "" {
		return reasonUnsupportedValue, route
	}
	if route == "map" {
		return f.mismatch(discovery, nil), route
	}
	formats, _ := f["formats"].([]any)
	if f["onlyMainContent"] == false && (len(formats) == 0 || slices.Contains(formats, any("markdown"))) {
		return reasonUnsupportedValue, route
	}
	return f.mismatch(scrape, sdk), route
}

type parseScope uint8

const (
	requestRoot parseScope = iota
	searchRoot
	flatObject
	searchOptions
	sourceTree
)

func readFields(raw []byte, route string) fields {
	scope := requestRoot
	if route == "search" {
		scope = searchRoot
	}
	return readObject(raw, scope)
}

func readObject(raw []byte, scope parseScope) fields {
	if !json.Valid(raw) {
		return nil
	}
	d := json.NewDecoder(bytes.NewReader(raw))
	d.UseNumber()
	value, ok := readValue(d, scope)
	if !ok {
		return nil
	}
	f, _ := value.(fields)
	return f
}

// Check only the immediate format objects. Unsupported values, including
// non-lists and nested legacy options, retain their normal fallback policy.
func readSearchFormats(d *json.Decoder) (any, bool) {
	var items []json.RawMessage
	if d.Decode(&items) != nil || items == nil {
		return nil, true
	}
	formats := make([]any, len(items))
	for i, raw := range items {
		switch raw[0] {
		case '{':
			object := readObject(raw, flatObject)
			if object == nil {
				return nil, false
			}
			formats[i] = object
		case '"':
			if json.Unmarshal(raw, &formats[i]) != nil {
				return nil, false
			}
		}
	}
	return formats, true
}

// Reject duplicate keys in the request, its scrapeOptions object, search
// format objects and the entire search sources tree, including escaped copies.
func readValue(d *json.Decoder, scope parseScope) (any, bool) {
	token, err := d.Token()
	if err != nil {
		return nil, false
	}
	switch token {
	case json.Delim('{'):
		f := make(fields)
		for d.More() {
			t, err := d.Token()
			key, ok := t.(string)
			if _, seen := f[key]; err != nil || !ok || seen {
				return nil, false
			}
			var value any
			switch {
			case scope == sourceTree || scope == searchRoot && strings.EqualFold(key, "sources"):
				value, ok = readValue(d, sourceTree)
			case scope == searchOptions && key == "formats":
				value, ok = readSearchFormats(d)
			case (scope == requestRoot || scope == searchRoot) && strings.EqualFold(key, "scrapeOptions"):
				// Rollout eligibility has always distinguished an options
				// object from an unsupported scalar or list.
				var raw json.RawMessage
				ok = d.Decode(&raw) == nil
				if ok && raw[0] == '{' {
					nested := flatObject
					if scope == searchRoot && key == "scrapeOptions" {
						nested = searchOptions
					}
					options := readObject(raw, nested)
					value, ok = options, options != nil
				}
			default:
				ok = d.Decode(&value) == nil
			}
			if !ok {
				return nil, false
			}
			f[key] = value
		}
		token, err = d.Token()
		return f, err == nil && token == json.Delim('}')
	case json.Delim('['):
		if scope != sourceTree {
			return nil, false
		}
		var items []any
		for d.More() {
			value, ok := readValue(d, scope)
			if !ok {
				return nil, false
			}
			items = append(items, value)
		}
		token, err = d.Token()
		return items, err == nil && token == json.Delim(']')
	}
	return token, true
}

type bodyPolicy uint8

const (
	allowLegacy bodyPolicy = iota
	requireXYZ
	rejectBody
)

// Only an unpinned request may go to the old server, even during an outage.
func (p bodyPolicy) canFallback() bool { return p == allowLegacy }

func (f fields) policy() bodyPolicy {
	policy := allowLegacy
	for key, value := range f {
		if strings.EqualFold(key, "mode") {
			policy = requireXYZ
		}
		if strings.EqualFold(key, "skipTlsVerification") && value != false {
			return rejectBody
		}
		if opt, ok := value.(fields); ok && strings.EqualFold(key, "scrapeOptions") {
			for k, v := range opt {
				if strings.EqualFold(k, "mode") || strings.EqualFold(k, "skipTlsVerification") && v != false {
					return rejectBody
				}
			}
		}
	}
	return policy
}

func (p *proxy) fallbackReason(r *http.Request, route string, f fields, size int) routeReason {
	if stateless[r.URL.EscapedPath()] != route || r.URL.RawQuery != "" || r.URL.ForceQuery {
		return reasonNoncanonical
	}
	media, _, err := mime.ParseMediaType(r.Header.Get("Content-Type"))
	if size > maxTranslated || len(r.Header.Values("Content-Type")) != 1 || err != nil || media != "application/json" {
		return reasonUnsupportedContent
	}
	return p.translationRestriction(r, route, f)
}

func (p *proxy) stateless(r *http.Request, route string) decision {
	const maxBody = 10 << 20
	if len(r.Header.Values("Content-Encoding")) != 0 {
		return block(http.StatusUnsupportedMediaType)
	}
	if r.ContentLength > maxBody {
		return block(http.StatusRequestEntityTooLarge)
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, maxBody+1))
	r.Body.Close()
	if err != nil {
		return block(http.StatusBadRequest)
	}
	if len(body) > maxBody {
		return block(http.StatusRequestEntityTooLarge)
	}
	r.Body = io.NopCloser(bytes.NewReader(body))
	f := readFields(body, route)
	if f == nil || !utf8.Valid(body) {
		return block(http.StatusBadRequest)
	}
	policy := f.policy()
	if policy == rejectBody {
		return block(http.StatusUnprocessableEntity)
	}
	if reason := p.fallbackReason(r, route, f, len(body)); reason != "" {
		if !policy.canFallback() {
			return block(http.StatusUnprocessableEntity)
		}
		return decision{legacy, 0, reason}
	}
	if policy.canFallback() && !p.ready(r.Context()) {
		return decision{legacy, 0, reasonNotReady}
	}
	return decision{translated, 0, reasonTranslated}
}
