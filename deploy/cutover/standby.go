// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"mime"
	"net"
	"net/http"
	"net/http/httptrace"
	"net/url"
	"os"
	"slices"
	"strings"
	"sync/atomic"
	"time"
	"unicode/utf8"
)

// The standby gets a different, local search-only credential. The grant
// snapshot carries fingerprints of explicitly authorized primary readers.
type standbySearch struct {
	origin            *url.URL
	policyPath, token string
	disconnected      atomic.Bool
}

type grants struct {
	Generation string   `json:"generation"`
	VerifiedAt int64    `json:"verified_at"`
	Readers    []string `json:"readers"`
}

func (s *standbySearch) permitted(authorization string) string {
	token, ok := strings.CutPrefix(authorization, "Bearer ")
	if !ok || token == "" {
		return ""
	}
	f, err := os.Open(s.policyPath)
	if err != nil {
		return ""
	}
	defer f.Close()
	stat, err := f.Stat()
	if err != nil || !stat.Mode().IsRegular() || stat.Mode().Perm()&0022 != 0 || stat.Size() > 65536 {
		return ""
	}
	var grant grants
	raw, err := io.ReadAll(io.LimitReader(f, 65537))
	if err != nil || len(raw) > 65536 || json.Unmarshal(raw, &grant) != nil {
		return ""
	}
	age := time.Since(time.Unix(grant.VerifiedAt, 0))
	if age < 0 || age >= 24*time.Hour || len(grant.Generation) != 64 {
		return ""
	}
	if _, err := hex.DecodeString(grant.Generation); err != nil {
		return ""
	}
	fingerprint := fmt.Sprintf("%x", sha256.Sum256([]byte(token)))
	if !slices.Contains(grant.Readers, fingerprint) {
		return ""
	}
	return grant.Generation
}

func dialFailure(err error) bool {
	var op *net.OpError
	return errors.As(err, &op) && op.Op == "dial"
}

// Only a connection failure can start failover. Received HTTP errors, a
// broken response or a timeout after sending a request are never replayed.
func probe(ctx context.Context, base *url.URL, generation string) (ready, disconnected bool) {
	parent := ctx
	ctx, cancel := context.WithTimeout(parent, time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, base.String()+"/readyz", nil)
	if err != nil {
		return false, false
	}
	// The probe deadline is shorter than the normal dial timeout. A deadline
	// while still connecting preserves failover. After TCP connected, an
	// unanswered health check is a live but unready primary.
	var connected atomic.Bool
	trace := &httptrace.ClientTrace{GotConn: func(httptrace.GotConnInfo) { connected.Store(true) }}
	resp, err := upstream.RoundTrip(req.WithContext(httptrace.WithClientTrace(ctx, trace)))
	if err != nil {
		dialTimeout := !connected.Load() && errors.Is(ctx.Err(), context.DeadlineExceeded)
		return false, parent.Err() == nil && (dialFailure(err) || dialTimeout)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return false, false
	}
	var state struct {
		Ready      bool   `json:"ready"`
		Index      bool   `json:"local_index"`
		Generation string `json:"generation"`
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, 65537))
	return err == nil && len(body) <= 65536 && json.Unmarshal(body, &state) == nil && state.Ready && state.Index &&
		(generation == "" || state.Generation == generation), false
}

type standbyTransport struct {
	primary *url.URL
	replica *standbySearch
	used    func()
}

func (s standbyTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	const maxBody = 64 << 10
	media, _, err := mime.ParseMediaType(req.Header.Get("Content-Type"))
	if req.Method != http.MethodPost || req.URL.EscapedPath() != "/v2/search" || req.URL.RawQuery != "" || req.URL.ForceQuery ||
		req.ContentLength <= 0 || req.ContentLength > maxBody || len(req.Header.Values("Content-Encoding")) != 0 ||
		len(req.Header.Values("Content-Type")) != 1 || media != "application/json" || err != nil {
		return upstream.RoundTrip(req)
	}
	body, err := io.ReadAll(io.LimitReader(req.Body, maxBody+1))
	req.Body.Close()
	if err != nil || int64(len(body)) != req.ContentLength {
		return nil, errors.New("incomplete request body")
	}
	req = req.Clone(req.Context())
	req.Body = io.NopCloser(bytes.NewReader(body))
	f := readFields(body, "search")
	if f == nil || !utf8.Valid(body) || !oneOf("local", "local_only")(f["mode"]) ||
		!f.webOnly() || f["scrapeOptions"] != nil || f.unsupported("search") != "" {
		return upstream.RoundTrip(req)
	}
	if s.replica.disconnected.Load() {
		ready, offline := probe(req.Context(), s.primary, "")
		if !ready {
			req.Body.Close()
			if offline {
				return s.local(req, body)
			}
			return nil, errors.New("primary not ready")
		}
		s.replica.disconnected.Store(false)
	}
	resp, err := upstream.RoundTrip(req)
	if !dialFailure(err) || req.Context().Err() != nil {
		return resp, err
	}
	s.replica.disconnected.Store(true)
	return s.local(req, body)
}

func (s standbyTransport) local(req *http.Request, body []byte) (*http.Response, error) {
	unavailable := errors.New("no verified standby")
	generation := s.replica.permitted(req.Header.Get("Authorization"))
	if generation == "" {
		return nil, unavailable
	}
	ready, _ := probe(req.Context(), s.replica.origin, generation)
	if !ready {
		return nil, unavailable
	}
	alt, err := http.NewRequestWithContext(req.Context(), http.MethodPost, s.replica.origin.String()+"/v2/search", bytes.NewReader(body))
	if err != nil {
		return nil, unavailable
	}
	alt.Header.Set("Content-Type", "application/json")
	alt.Header.Set("Authorization", "Bearer "+s.replica.token)
	s.used()
	return upstream.RoundTrip(alt)
}
