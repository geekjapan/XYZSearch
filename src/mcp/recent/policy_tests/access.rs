// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end MCP route checks with a single session per named account.
//! The transcript contains labels and counts only, including on failures.
use super::*;
use crate::{
    localindex::{LocalIndex, Page},
    settings::{AgentAccess, EngineConfig},
};
use std::{sync::Mutex, time::Instant};

mod origin;
mod pages;

struct Service {
    key: &'static str,
    domain: &'static str,
    url: &'static str,
    id: &'static str,
    other: &'static str,
    other_kind: &'static str,
    lookup: &'static str,
    search: &'static str,
    evidence: &'static str,
}

const SERVICES: &[Service] = &[
    Service {
        key: "reddit",
        domain: "reddit.com",
        url: "https://www.reddit.com/r/sample/comments/ab123/sample/",
        id: "ab123",
        other: "https://www.reddit.com/r/sample/",
        other_kind: "community",
        lookup: "/oauth.reddit.com/api/info",
        search: "/oauth.reddit.com/search",
        evidence: "provider_body",
    },
    Service {
        key: "x",
        domain: "x.com",
        url: "https://x.com/sample/status/8123",
        id: "8123",
        other: "https://x.com/sample",
        other_kind: "account",
        lookup: "/api.x.com/2/tweets/8123",
        search: "/api.x.com/2/tweets/search/recent",
        evidence: "provider_body",
    },
    Service {
        key: "youtube",
        domain: "youtube.com",
        url: "https://www.youtube.com/watch?v=AbcDef12-_3",
        id: "AbcDef12-_3",
        other: "https://www.youtube.com/@sample",
        other_kind: "channel",
        lookup: "/youtube.googleapis.com/youtube/v3/videos",
        search: "/youtube.googleapis.com/youtube/v3/search",
        evidence: "provider_metadata",
    },
];

struct Session {
    client: Client,
    role: &'static str,
    enabled: bool,
    hits: Arc<Mutex<Vec<String>>>,
}

impl Session {
    async fn invoke(&self, name: &'static str, args: Value) -> Value {
        let Ok(result) = self.client.call_tool(tool(name, args)).await else {
            panic!("MCP transport failed calling {name}")
        };
        let record = serde_json::to_string(&result).unwrap();
        for canary in ["synthetic-", "/u/fixture", "denied-canary"] {
            assert!(!record.contains(canary), "{name} leaked a canary");
        }
        assert!(!result.is_error.unwrap_or(false), "{name} failed");
        result.structured_content.expect("structured tool response")
    }

    fn verify(&self, start: Instant, route: &str, scope: &str, path: Option<&str>) {
        let hits = std::mem::take(&mut *self.hits.lock().unwrap());
        let bodies = hits
            .iter()
            .map(String::as_str)
            .filter(|p| *p != "/robots.txt");
        assert!(
            bodies.eq(path),
            "unexpected target or request count on {route} (observed {})",
            hits.len()
        );
        let robots = hits.len() - usize::from(path.is_some());
        assert!(
            robots <= usize::from(self.enabled && path.is_some()),
            "unexpected robots request on {route}"
        );
        println!(
            "route {} {route} {scope} requests={} robots={robots} elapsed_us={}",
            self.role,
            hits.len() - robots,
            start.elapsed().as_micros()
        );
    }

    async fn capabilities(&self) {
        let start = Instant::now();
        let caps = self.invoke("get_capabilities", json!({})).await;
        assert_eq!(caps["direct_fetch"], self.enabled);
        for service in SERVICES {
            let api = &caps["providers"][service.key];
            assert_eq!(api["available"], self.enabled);
            if !self.enabled {
                assert_eq!(api["reason"], "access_denied");
            }
        }
        self.verify(start, "capabilities", "metadata", None);
    }

    async fn discovery(&self, route: &str, args: Value, expected: &[Service]) {
        let start = Instant::now();
        let search = self.invoke("search", args.clone()).await;
        let items = search["results"].as_array().unwrap();
        assert_eq!(items.len(), expected.len() * 3, "{route}");
        for service in expected {
            let mut kinds = BTreeSet::new();
            for item in items
                .iter()
                .filter(|v| v["social"]["provider"] == service.key)
            {
                let link = &item["social"];
                assert_eq!(link["evidence"], "url_only");
                let kind = link["kind"].as_str().unwrap();
                if matches!(kind, "post" | "video") {
                    assert!(link["id"] == service.id && item["url"] == service.url);
                }
                kinds.insert(kind);
            }
            let item = if service.key == "youtube" {
                "video"
            } else {
                "post"
            };
            assert!(
                kinds == BTreeSet::from([item, "site", service.other_kind]),
                "{route}"
            );
        }
        self.verify(
            start,
            route,
            "url_only",
            (args["mode"] == "external").then_some("/api/v1/search/"),
        );
    }

    async fn provider(&self, service: &Service) {
        let key = service.key;
        let base = json!({"mode":"external", "sources":[key]});
        for (route, value) in [
            ("url", Some(service.url)),
            ("id", Some(service.id)),
            ("api", None),
        ] {
            let mut args = base.clone();
            if let Some(value) = value {
                args["lookup"] = json!([value]);
            } else {
                args["query"] = json!("sample");
                args["days"] = json!(1);
            }
            let start = Instant::now();
            let report = self.invoke("research_sources", args).await;
            let stats = &report["comparison"][key];
            assert_eq!(stats["requests"], usize::from(self.enabled));
            assert!(stats["elapsed_ms"].is_u64());
            let entries = report["timeline"].as_array().unwrap();
            assert_eq!(entries.len(), usize::from(self.enabled));
            let scope = if self.enabled {
                assert_eq!(stats["status"], "ok");
                assert!(stats["warning"].is_null());
                assert!(entries[0]["url"] == service.url);
                assert_eq!(entries[0]["evidence"], service.evidence);
                service.evidence
            } else {
                assert_eq!(stats["warning"], "access_denied");
                "access_denied"
            };
            let path = if value.is_some() {
                service.lookup
            } else {
                service.search
            };
            self.verify(
                start,
                &format!("{key}-{route}"),
                scope,
                self.enabled.then_some(path),
            );
        }
    }

    async fn provider_errors(&self) {
        for (key, route, mut args, failure) in [
            (
                "reddit",
                "auth",
                json!({"query":"revoked"}),
                "authentication_failed",
            ),
            ("x", "busy", json!({"query":"busy"}), "rate_limited"),
            (
                "youtube",
                "deleted",
                json!({"lookup":["Deleted1234"]}),
                "deleted",
            ),
            (
                "youtube",
                "captions",
                json!({"lookup":["AbcDef12-_3"],"caption_language":"ja"}),
                "missing_credentials",
            ),
        ] {
            args["mode"] = json!("external");
            args["sources"] = json!([key]);
            let service = SERVICES.iter().find(|s| s.key == key).unwrap();
            let path = match route {
                "captions" => None,
                "deleted" => Some(service.lookup),
                _ => Some(service.search),
            }
            .filter(|_| self.enabled);
            let start = Instant::now();
            let report = self.invoke("research_sources", args).await;
            let stats = &report["comparison"][key];
            let reason = if self.enabled {
                failure
            } else {
                "access_denied"
            };
            assert_eq!(stats["warning"], reason);
            assert_eq!(stats["status"], "error");
            assert!(report["timeline"].as_array().unwrap().is_empty());
            assert_eq!(stats["requests"], usize::from(path.is_some()));
            self.verify(start, &format!("{key}-{route}"), reason, path);
        }
    }

    async fn export(&self, service: &Service, base: &str) {
        let path = format!("/exports/{}.json", service.key);
        let selected = format!("{base}{path}");
        let start = Instant::now();
        let report = self
            .invoke(
                "resolve_source",
                json!({"input":service.url,"alternative_url":selected}),
            )
            .await;
        assert!(report["discovery_url"] == service.url);
        let scope = if self.enabled {
            assert_eq!(report["scope"], "alternative");
            assert_eq!(report["source_kind"], "distribution");
            assert!(report["source_url"] == selected);
            assert!(report["text"].as_str().unwrap().contains(service.id));
            assert!(report["reason"].is_string() && report["retrieved_at"].is_string());
            "alternative"
        } else {
            assert_eq!(report["error_kind"], "fetch_required");
            assert!(report["text"].is_null() && report["source_url"].is_null());
            "fetch_required"
        };
        self.verify(
            start,
            &format!("{}-export", service.key),
            scope,
            self.enabled.then_some(&path),
        );
    }

    async fn social_routes(&self, base: &str) {
        self.discovery(
            "local",
            json!({"query":"sample","mode":"local","limit":10}),
            SERVICES,
        )
        .await;
        self.discovery(
            "general",
            json!({"query":"sample","mode":"external","limit":10}),
            SERVICES,
        )
        .await;
        for service in SERVICES {
            // A distinct query avoids reusing the general engine result cache.
            let scoped = json!({
                "query":format!("sample {}", service.key),
                "mode":"external","limit":10,"include_domains":[service.domain]
            });
            self.discovery(
                &format!("{}-domain", service.key),
                scoped,
                std::slice::from_ref(service),
            )
            .await;
            self.provider(service).await;
            self.export(service, base).await;
        }
    }
}

// Run with no inherited provider keys, services, proxies, callbacks or job state.
fn isolated(mode: &str) {
    let root = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .env_clear()
        .env("HOME", root.path())
        .env("XYZ_JOB_DIR", root.path())
        .env("XYZ_TOOLS", "full")
        .env("XYZ_TEST_SOURCE_MODE", mode);
    for key in [
        "PATH",
        "TMPDIR",
        "PLAYWRIGHT_BROWSERS_PATH",
        "NODE_PATH",
        "LD_LIBRARY_PATH",
    ] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    // Playwright normally finds its binaries under the operator's home.
    // Preserve only the browser directory when using an isolated test home.
    if mode == "firefox" && std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").is_none() {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::home_dir().map(|p| {
                    p.join(if cfg!(target_os = "macos") {
                        "Library/Caches"
                    } else {
                        ".cache"
                    })
                })
            });
        if let Some(cache) = cache {
            child.env("PLAYWRIGHT_BROWSERS_PATH", cache.join("ms-playwright"));
        }
    }
    for key in [
        "XYZ_ALLOW_FETCH",
        "XYZ_ALLOW_INDEX",
        "XYZ_ALLOW_X",
        "XYZ_ALLOW_REDDIT",
        "XYZ_ALLOW_YOUTUBE",
        "XYZ_ALLOW_YOUTUBE_CAPTIONS",
        "XYZ_X_BEARER_TOKEN",
        "XYZ_REDDIT_TOKEN",
        "XYZ_REDDIT_USER_AGENT",
        "XYZ_YOUTUBE_API_KEY",
    ] {
        child.env(key, approved(key).unwrap());
    }
    let result = child
        .args([
            "--exact",
            "mcp::recent::policy_tests::access::source_worker",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&result.stdout);
    for line in log.lines().filter(|line| line.starts_with("route ")) {
        println!("{line}");
    }
    if !result.status.success() {
        // A dependency can include a body or header in its diagnostics.
        for line in String::from_utf8_lossy(&result.stderr).lines() {
            if let Some((_, location)) = line.split_once("panicked at src/") {
                eprintln!("MCP fixture assertion at src/{location}");
            }
        }
        panic!("source route fixture failed");
    }
    assert!(
        log.contains("route fetch"),
        "worker did not exercise the MCP"
    );
}

#[test]
fn source_routes_share_a_session() {
    isolated("static");
}

#[test]
#[ignore = "requires tools/page-renderer's Firefox installation"]
fn rendered_routes_share_a_session() {
    isolated("firefox");
}

#[tokio::test]
#[ignore = "called in a process with isolated configuration"]
async fn source_worker() {
    let Ok(mode) = std::env::var("XYZ_TEST_SOURCE_MODE") else {
        return;
    };
    let rendered = mode == "firefox";
    let mut site = origin::Site::new().await;
    if rendered {
        site.searcher.page_reader = site.searcher.page_reader.with_renderer(
            vec![
                "node".into(),
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tools/page-renderer/render.cjs"
                )
                .into(),
            ],
            crate::settings::PageRendererFallback::None,
        );
    }
    for (role, enabled) in [("search_only", false), ("fetch", true)] {
        let access = AgentAccess {
            name: role.into(),
            tools: [
                "search",
                "research_sources",
                "resolve_source",
                "crawl_site",
                "get_job_status",
                "get_job_results",
            ]
            .map(String::from)
            .to_vec(),
            providers: if enabled {
                vec![Provider::Reddit, Provider::X, Provider::Youtube]
            } else {
                vec![]
            },
            youtube_captions: enabled,
            fetch: enabled,
            index: enabled,
            ..Default::default()
        };
        let mut server =
            McpServer::http_session(Arc::new(site.searcher.for_agent()), Some(&access)).unwrap();
        server.providers.origin = Some(site.api.clone());
        let session = Session {
            client: connect(server).await,
            role,
            enabled,
            hits: site.hits.clone(),
        };
        session.capabilities().await;
        if !rendered {
            session.social_routes(&site.base).await;
            session.provider_errors().await;
        }
        session.pages(&site, rendered).await;
    }
}
