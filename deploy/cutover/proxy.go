// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"context"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/netip"
	"net/url"
	"os"
	"path"
	"regexp"
	"strings"
	"time"
)

type proxy struct {
	disableLegacy    bool
	legacy, xyz      *url.URL
	token, stageFile string
	canary           netip.Addr
	replica          *standbySearch
}

type destination uint8

const (
	denied destination = iota
	legacy
	native
	translated
	answered
)

type routeReason string

const (
	reasonBlocked            routeReason = "blocked"
	reasonNative             routeReason = "native"
	reasonStandby            routeReason = "primary_unreachable"
	reasonTranslated         routeReason = "translated"
	reasonLegacyOnly         routeReason = "legacy_only"
	reasonNoncanonical       routeReason = "noncanonical"
	reasonUnsupportedContent routeReason = "content"
	reasonUnverifiedIdentity routeReason = "unverified_identity"
	reasonRolloutStage       routeReason = "rollout_stage"
	reasonUnknownField       routeReason = "unknown_field"
	reasonUnsupportedValue   routeReason = "unsupported_value"
	reasonUnsupportedLocale  routeReason = "unsupported_locale"
	reasonSourceCombination  routeReason = "source_combination"
	reasonNotReady           routeReason = "not_ready"
	reasonStatic             routeReason = "static"
)

type decision struct {
	dest   destination
	status int
	reason routeReason
}

func block(status int) decision {
	return decision{denied, status, reasonBlocked}
}

var (
	nativeAuth   = regexp.MustCompile(`^Bearer xyz_[^ \t,]+$`)
	nativePath   = regexp.MustCompile(`^(/v2/[a-zA-Z0-9_./~-]+|/v1/scrape|/agents/[a-zA-Z0-9_-]+/mcp)$`)
	reservedPath = regexp.MustCompile(`^/(agents|mcp|api/v1|admin|metrics|stats|healthz|readyz|config)(/|$)`)
	quiet        = log.New(io.Discard, "", 0)
	// A fresh HTTP connection disables Transport retries on reused connections.
	upstream = &http.Transport{
		DialContext:           (&net.Dialer{Timeout: 5 * time.Second}).DialContext,
		DisableCompression:    true,
		DisableKeepAlives:     true,
		ResponseHeaderTimeout: 5 * time.Minute,
	}
)

const backendHeader = "X-XYZSearch-Backend"

// The body Firecrawl v2.11.162 returns for GET /.
const rootReply = `{"message":"Firecrawl API","documentation_url":"https://docs.firecrawl.dev"}`

var stateless = map[string]string{
	"/v2/search": "search", "/v2/map": "map", "/v2/scrape": "scrape", "/v1/scrape": "scrape_v1",
}

var (
	tailscale4 = netip.MustParsePrefix("100.64.0.0/10")
	tailscale6 = netip.MustParsePrefix("fd7a:115c:a1e0::/48")
)

func tailnet(ip netip.Addr) bool {
	return tailscale4.Contains(ip) || tailscale6.Contains(ip)
}

func (p *proxy) translationRestriction(r *http.Request, route string, f fields) routeReason {
	peer, err := netip.ParseAddrPort(r.RemoteAddr)
	xff := r.Header.Values("X-Forwarded-For")
	if err != nil || !peer.Addr().IsLoopback() || len(xff) == 0 {
		return reasonUnverifiedIdentity
	}
	final := xff[len(xff)-1]
	ip, err := netip.ParseAddr(strings.TrimSpace(final[strings.LastIndexByte(final, ',')+1:]))
	if err != nil || !tailnet(ip) || (ip != p.canary && strings.TrimSpace(r.Header.Get("Tailscale-User-Login")) == "") {
		return reasonUnverifiedIdentity
	}
	stage, err := os.ReadFile(p.stageFile)
	if err != nil {
		return reasonRolloutStage
	}
	plain := route == "search" && f["scrapeOptions"] == nil
	switch strings.TrimSpace(string(stage)) {
	case "canary":
		if ip != p.canary || !plain || !f.webOnly() {
			return reasonRolloutStage
		}
	case "search":
		if !plain && route != "map" {
			return reasonRolloutStage
		}
	case "live":
		if p.disableLegacy && route == "search" && f.exchangePreflight() {
			return ""
		}
	default:
		return reasonRolloutStage
	}
	return f.unsupported(route)
}

// Only a fresh, anonymous GET may influence dispatch. Never try another
// backend after the client's POST, even if the connection breaks.
func (p *proxy) ready(ctx context.Context) bool {
	ready, _ := probe(ctx, p.xyz, "")
	return ready
}

func (p *proxy) route(r *http.Request) decision {
	if len(r.Header.Values("X-XYZSearch-Firecrawl")) != 0 {
		return decision{denied, http.StatusLoopDetected, "cycle"}
	}
	raw := r.URL.EscapedPath()
	decoded := strings.ReplaceAll(r.URL.Path, "\\", "/")
	cleaned := path.Clean(decoded)
	auth := r.Header.Values("Authorization")
	if len(auth) == 1 && nativeAuth.MatchString(auth[0]) {
		if raw == cleaned && nativePath.MatchString(raw) {
			return decision{native, 0, reasonNative}
		}
		return block(http.StatusForbidden)
	}
	for _, k := range []string{"Authorization", "Proxy-Authorization", "X-Api-Key", "X-Auth-Token", "Cookie"} {
		if _, declared := r.Trailer[k]; declared {
			return block(http.StatusForbidden)
		}
		for _, v := range r.Header.Values(k) {
			if strings.Contains(strings.ToLower(v), "xyz_") {
				return block(http.StatusForbidden)
			}
		}
	}
	if reservedPath.MatchString(strings.ToLower(decoded)) || reservedPath.MatchString(strings.ToLower(cleaned)) {
		return block(http.StatusForbidden)
	}
	route := stateless[strings.ToLower(cleaned)]
	for key, values := range r.URL.Query() {
		switch strings.ToLower(key) {
		case "token", "access_token", "apikey", "api_key", "key", "authorization":
			for _, v := range values {
				if strings.Contains(strings.ToLower(v), "xyz_") {
					return block(http.StatusForbidden)
				}
			}
		case "mode", "skiptlsverification":
			if strings.EqualFold(key, "skipTlsVerification") && len(values) == 1 && values[0] == "false" {
				continue
			}
			if route != "" {
				return block(http.StatusUnprocessableEntity)
			}
		}
	}
	if route != "" && r.Method == http.MethodPost {
		return p.stateless(r, route)
	}
	if r.Method == http.MethodGet && raw == "/" {
		return decision{answered, http.StatusOK, reasonStatic}
	}
	return decision{legacy, 0, reasonLegacyOnly}
}

func (p *proxy) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	started := time.Now()
	d := p.route(r)
	backend := "none"
	if p.disableLegacy {
		d = withoutLegacy(d)
	}
	route := operation(r, d.reason)
	defer func() {
		log.Printf("backend=%s route=%s status=%d ms=%d reason=%s", backend, route, d.status, time.Since(started).Milliseconds(), d.reason)
	}()
	if d.dest == denied {
		http.Error(w, http.StatusText(d.status), d.status)
		return
	}
	if d.dest == answered {
		backend = "edge"
		w.Header().Set(backendHeader, backend)
		w.Header().Set("Access-Control-Allow-Origin", "*")
		w.Header().Set("Content-Type", "application/json; charset=utf-8")
		io.WriteString(w, rootReply)
		return
	}
	target := p.legacy
	backend = "firecrawl"
	if d.dest != legacy {
		target = p.xyz
		backend = "xyzsearch"
	}
	relay := httputil.ReverseProxy{
		Transport: upstream, ErrorLog: quiet, FlushInterval: -1,
		Rewrite: func(pr *httputil.ProxyRequest) {
			pr.Out.URL.Scheme, pr.Out.URL.Host = target.Scheme, target.Host
			pr.Out.URL.RawQuery = pr.In.URL.RawQuery
			if d.dest == legacy {
				for _, name := range []string{"Forwarded", "X-Forwarded-For", "X-Forwarded-Proto", "X-Forwarded-Host"} {
					if v := pr.In.Header.Values(name); len(v) > 0 {
						pr.Out.Header[name] = v
					}
				}
				return
			}
			pr.Out.Header = make(http.Header)
			pr.Out.Trailer = nil
			if d.dest == translated {
				pr.Out.Header.Set("Content-Type", "application/json")
				pr.Out.Header.Set("Authorization", "Bearer "+p.token)
				return
			}
			for _, name := range []string{"Authorization", "Content-Type", "Content-Encoding", "Accept", "Mcp-Session-Id", "Mcp-Protocol-Version", "Last-Event-Id", "Origin"} {
				if v := pr.In.Header.Values(name); len(v) > 0 {
					pr.Out.Header[name] = v
				}
			}
		},
		ModifyResponse: func(resp *http.Response) error {
			resp.Header.Set(backendHeader, backend)
			d.status = resp.StatusCode
			return nil
		},
		ErrorHandler: func(w http.ResponseWriter, _ *http.Request, _ error) {
			d.status = http.StatusBadGateway
			w.Header().Set(backendHeader, backend)
			http.Error(w, "upstream unavailable", d.status)
		},
	}
	if p.replica != nil && (d.dest == native || d.dest == translated) && route == "search" {
		relay.Transport = standbyTransport{primary: p.xyz, replica: p.replica, used: func() {
			backend = "standby"
			d.reason = reasonStandby
		}}
	}
	relay.ServeHTTP(w, r)
}
