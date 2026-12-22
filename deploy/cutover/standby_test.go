// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"context"
	"crypto/sha256"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

func TestOnlyVerifiedLocalSearchCanFailOver(t *testing.T) {
	gen := strings.Repeat("a", 64)
	var primary, standby, legacyCalls, probes atomic.Int32
	server := func(fn http.HandlerFunc) *url.URL {
		s := httptest.NewServer(fn)
		t.Cleanup(s.Close)
		u, _ := url.Parse(s.URL)
		return u
	}
	old := server(func(w http.ResponseWriter, r *http.Request) { legacyCalls.Add(1); t.Error("request leaked to legacy") })
	main := server(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/readyz" {
			probes.Add(1)
			io.WriteString(w, `{"ready":true,"local_index":true}`)
			return
		}
		primary.Add(1)
		if r.Header.Get("Authorization") == "Bearer xyz_wrong" {
			w.WriteHeader(401)
			return
		}
		io.WriteString(w, "primary")
	})
	down := httptest.NewServer(http.NotFoundHandler())
	offline, _ := url.Parse(down.URL)
	down.Close()
	replica := server(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/readyz" {
			if r.Header.Get("Authorization") != "" || r.Header.Get("Cookie") != "" {
				t.Error("credentials in health probe")
			}
			fmt.Fprintf(w, `{"ready":true,"local_index":true,"generation":"%s"}`, gen)
			return
		}
		standby.Add(1)
		body, _ := io.ReadAll(r.Body)
		if r.URL.Path != "/v2/search" || r.Method != "POST" || r.Header.Get("Cookie") != "" ||
			r.Header.Get("Authorization") != "Bearer replica-only" || r.Header.Get("X-Forwarded-For") != "" ||
			!strings.Contains(string(body), `"mode":"local"`) {
			t.Error("unsafe standby request")
		}
		io.WriteString(w, "replica")
	})
	state := t.TempDir() + "/binding"
	write := func(age time.Duration, id string) {
		data := fmt.Sprintf(`{"generation":"%s","verified_at":%d,"readers":["%x","%x"]}`,
			id, time.Now().Add(-age).Unix(), sha256.Sum256([]byte("xyz_reader")), sha256.Sum256([]byte("xyz_translation")))
		if err := os.WriteFile(state, []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
	}
	write(0, gen)
	p := proxy{legacy: old, xyz: main, token: "xyz_translation", stageFile: t.TempDir() + "/stage",
		replica: &standbySearch{origin: replica, policyPath: state, token: "replica-only"}}
	if err := os.WriteFile(p.stageFile, []byte("live"), 0600); err != nil {
		t.Fatal(err)
	}
	check := func(path, body, token string, code int, backend string) {
		t.Helper()
		r := httptest.NewRequest("POST", path, strings.NewReader(body))
		r.RemoteAddr = "127.0.0.1:1234"
		r.Header.Set("Content-Type", "application/json")
		r.Header.Set("X-Forwarded-For", "100.64.0.11")
		r.Header.Set("Tailscale-User-Login", "fixture")
		if token != "" {
			r.Header.Set("Authorization", "Bearer "+token)
		}
		w := httptest.NewRecorder()
		p.ServeHTTP(w, r)
		if w.Code != code || w.Header().Get(backendHeader) != backend {
			t.Fatalf("%s: %d %s", path, w.Code, w.Header().Get(backendHeader))
		}
	}
	const local = `{"mode":"local","query":"term"}`
	const reader = "xyz_reader"
	check("/v2/search", local, reader, 200, "xyzsearch")
	check("/v2/search", local, "xyz_wrong", 401, "xyzsearch")
	if primary.Load() != 2 || standby.Load() != 0 || probes.Load() != 0 {
		t.Fatal("unnecessary failover or preflight")
	}
	p.xyz = offline
	check("/v2/search", local, reader, 200, "standby")
	check("/v2/search", local, "", 200, "standby")
	check("/v2/search", `{"mode":"local","query":"q","sources":[{"type":"web"}]}`, reader, 200, "standby")
	check("/v2/search", local, "xyz_unknown", 502, "xyzsearch")
	for _, body := range []string{
		`{"mode":"auto","query":"term"}`, `{"mode":"external","query":"term"}`,
		`{"mode":"local","query":"q","scrapeOptions":{}}`,
		`{"mode":"local","query":"q","sources":[{"type":"news"}]}`,
		`{"mode":"local","query":"q","sources":["web","alexandria"]}`,
		`{"mode":"local","mode":"external","query":"term"}`,
		`{"mode":"local","query":"term","unknown":true}`, `{"query":"term"}`,
	} {
		check("/v2/search", body, reader, 502, "xyzsearch")
	}
	for _, path := range []string{"/v2/crawl", "/v2/scrape", "/v2/browser", "/agents/test/mcp", "/v2/search?x=1"} {
		check(path, local, reader, 502, "xyzsearch")
	}
	for _, age := range []time.Duration{25 * time.Hour, -time.Hour} {
		write(age, gen)
		check("/v2/search", local, reader, 502, "xyzsearch")
	}
	write(0, strings.Repeat("b", 64))
	check("/v2/search", local, reader, 502, "xyzsearch")
	write(0, gen)
	p.replica.origin = offline
	check("/v2/search", local, reader, 502, "xyzsearch")
	p.replica.origin = replica
	p.xyz = main
	check("/v2/search", local, reader, 200, "xyzsearch")
	if primary.Load() != 3 || standby.Load() != 3 || probes.Load() != 1 || legacyCalls.Load() != 0 {
		t.Fatalf("primary %d standby %d probes %d legacy %d", primary.Load(), standby.Load(), probes.Load(), legacyCalls.Load())
	}
}

// An unresponsive primary must not kill all subsequent standby reads. A
// connection accepted by the primary with a delayed response is different.
func TestHealthProbeDistinguishesSilentDialAndSilentResponse(t *testing.T) {
	old := upstream
	defer func() { upstream = old }()
	hanging := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		<-r.Context().Done()
	}))
	defer hanging.Close()
	origin, _ := url.Parse(hanging.URL)
	if ready, offline := probe(context.Background(), origin, ""); ready || offline {
		t.Fatal("a connected but slow primary was treated as unreachable")
	}
	done := make(chan struct{})
	defer close(done)
	transport := old.Clone()
	transport.DialContext = func(ctx context.Context, network, addr string) (net.Conn, error) {
		<-done
		return nil, context.DeadlineExceeded
	}
	upstream = transport
	if ready, offline := probe(context.Background(), origin, ""); ready || !offline {
		t.Fatal("an unresponsive dial ended standby search")
	}
	canceled, cancel := context.WithCancel(context.Background())
	cancel()
	if ready, offline := probe(canceled, origin, ""); ready || offline {
		t.Fatal("client cancellation became a failover")
	}
}
