// SPDX-License-Identifier: AGPL-3.0-or-later
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"io"
	"log"
	"net/http"
	"net/netip"
	"net/url"
	"os"
	"os/signal"
	"strings"
	"syscall"
	"time"
)

func origin(raw string, xyz bool) *url.URL {
	host, ok := strings.CutPrefix(strings.TrimSuffix(raw, "/"), "http://")
	addr, err := netip.ParseAddrPort(host)
	if !ok || err != nil || addr.Port() == 0 || addr.Addr().Zone() != "" {
		return nil
	}
	if !addr.Addr().IsLoopback() && !(xyz && tailnet(addr.Addr())) {
		return nil
	}
	return &url.URL{Scheme: "http", Host: addr.String()}
}

func run(ctx context.Context) error {
	flags := flag.NewFlagSet("cutover", flag.ContinueOnError)
	flags.SetOutput(io.Discard)
	listen := flags.String("listen", "127.0.0.1:13002", "loopback IP:port")
	disableLegacy := flags.Bool("disable-legacy", false, "reject any request which would require Firecrawl")
	old := flags.String("legacy", "http://127.0.0.1:3002", "Firecrawl HTTP origin")
	xyz := flags.String("xyz", "", "XYZSearch HTTP origin")
	tokenFile := flags.String("token-file", "", "restricted token file")
	stageFile := flags.String("stage-file", "", "legacy, canary, search or live")
	standby := flags.String("standby", "", "loopback read-only XYZSearch origin")
	policy := flags.String("standby-grants", "", "verified generation and reader grants")
	standbyKey := flags.String("standby-token-file", "", "local search-only token file")
	canary := flags.String("canary", "", "canary Tailscale address")
	if err := flags.Parse(os.Args[1:]); errors.Is(err, flag.ErrHelp) {
		// The offline command is never a valid server option. Advertise it only in help.
		flags.Bool("check-search", false, "check one synthetic /v2/search body from stdin offline, used alone")
		flags.SetOutput(os.Stderr)
		flags.PrintDefaults()
		return nil
	} else if err != nil || flags.NArg() != 0 {
		return errors.New("invalid flags")
	}
	addr, err := netip.ParseAddrPort(*listen)
	if err != nil || !addr.Addr().IsLoopback() {
		return errors.New("loopback listen address required")
	}
	p := proxy{legacy: origin(*old, false), xyz: origin(*xyz, true), stageFile: *stageFile, disableLegacy: *disableLegacy}
	if p.legacy == nil || p.xyz == nil || *stageFile == "" {
		return errors.New("invalid upstream or missing stage file argument")
	}
	if p.xyz.Host == addr.String() || p.legacy.Host == addr.String() || p.legacy.Host == p.xyz.Host {
		return errors.New("entry and backends must be distinct")
	}
	if *canary != "" {
		p.canary, err = netip.ParseAddr(*canary)
		if err != nil || !tailnet(p.canary) {
			return errors.New("invalid canary address")
		}
	}
	token, err := os.ReadFile(*tokenFile)
	p.token = strings.TrimSpace(string(token))
	if err != nil || p.token == "" || strings.IndexFunc(p.token, func(r rune) bool { return r < '!' || r > '~' }) != -1 {
		return errors.New("invalid token file")
	}
	if *standby != "" || *policy != "" || *standbyKey != "" {
		replica := origin(*standby, false)
		if replica == nil || replica.Host == p.legacy.Host || replica.Host == p.xyz.Host || replica.Host == addr.String() || *policy == "" {
			return errors.New("separate loopback standby and grants required")
		}
		key, err := os.ReadFile(*standbyKey)
		value := strings.TrimSpace(string(key))
		if err != nil || value == "" || value == p.token || strings.IndexFunc(value, func(r rune) bool { return r < '!' || r > '~' }) != -1 {
			return errors.New("invalid standby token file")
		}
		p.replica = &standbySearch{origin: replica, policyPath: *policy, token: value}
	}
	server := &http.Server{Addr: addr.String(), Handler: &p, ErrorLog: quiet,
		ReadHeaderTimeout: 10 * time.Second, ReadTimeout: 90 * time.Second, IdleTimeout: 90 * time.Second}
	done := make(chan error, 1)
	go func() { done <- server.ListenAndServe() }()
	select {
	case <-done:
		return errors.New("listener stopped")
	case <-ctx.Done():
		grace, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		if err := server.Shutdown(grace); err != nil {
			return errors.New("shutdown timed out")
		}
		return nil
	}
}

func main() {
	// Inspect the command before parsing server flags. A string flag could
	// otherwise consume -check-search as a value and start a live gateway.
	for _, arg := range os.Args[1:] {
		name, _, assigned := strings.Cut(arg, "=")
		if name == "-check-search" || name == "--check-search" {
			if len(os.Args) != 2 || assigned {
				os.Exit(1)
			}
			report := checkSearch(os.Stdin)
			if json.NewEncoder(os.Stdout).Encode(report) != nil || report.Result != "compatible" {
				os.Exit(1)
			}
			return
		}
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	if err := run(ctx); err != nil {
		log.Fatal(err)
	}
}
