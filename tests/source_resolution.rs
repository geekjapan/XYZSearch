// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real authenticated tool requests against a pinned test origin.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    response::{Html, Redirect},
    routing::get,
};
use http_body_util::BodyExt;
use rustxng::{
    aggregator::Searcher,
    fetch::PageReader,
    localindex::{LocalIndex, Page},
    settings::{AgentAccess, Settings},
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const SOURCES: &str = r#"<head>
    <base href="/records/">
    <link rel="alternate" type="text/markdown; charset=UTF-8" href="/copy">
    <link rel="alternate" type="application/rss+xml" href="/feed">
    <link rel="alternate" type="application/atom+xml" href="/atom">
    <link rel="alternate" type="application/pdf" href="paper.pdf">
    <link rel="alternate" type="text/markdown" href="/copy#fragment">
    <link rel="alternate nofollow" type="application/pdf" href="/excluded">
    <link rel="alternate" type="application/pdf" href="http://127.0.0.1/invalid">
    <link rel="alternate" type="application/pdf" href="https://other.example/foo?token=secret">
    <link rel="alternate" type="application/pdf" href="https://user:password@other.example/foo">
    </head><article>Publisher</article>"#;
const RSS: &str = r#"<rss><channel><item><title>Overview</title>
    <link>/post</link><description>summaryonly</description>
    </item></channel></rss>"#;
const ATOM: &str = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom">
    <entry><title>Overview</title><link rel="self" href="/atom"/>
    <link href="/post"/><summary>summaryonly</summary></entry></feed>"#;

struct Site {
    app: Router,
    base: String,
    hits: Arc<Mutex<Vec<String>>>,
}

async fn fixture(root: &Path) -> Site {
    let hits = Arc::new(Mutex::new(Vec::new()));
    let log = hits.clone();
    let server = Router::new()
        .route(
            "/robots.txt",
            get(|| async { "User-agent: *\nDisallow: /blocked\n" }),
        )
        .route(
            "/page",
            get(|| async { Html("<article>originalsource</article>") }),
        )
        .route("/noindex", get(|| async { Html("<meta name=robots content=noindex><article>ephemeralsource</article>") }))
        .route("/nofollow", get(|| async { ([("x-robots-tag", "nofollow")], Html("<link rel=alternate href=/copy type=text/markdown><article>nofollowsource</article>")) }))
        .route("/nosnippet", get(|| async { ([("x-robots-tag", "nosnippet")], Html("<article>privatesnippet</article>")) }))
        .route("/login", get(|| async { Html("<form><input type=password>blockedbody</form>") }))
        .route("/check", get(|| async { Html("<title>Just a moment...</title><p>Verify you are human. blockedbody</p>") }))
        .route("/busy", get(|| async { (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], "blockedbody") }))
        .route("/copy", get(|| async { ([(header::CONTENT_TYPE, "text/markdown")], "# authorizedcopy") }))
        .route("/bounce", get(|| async { Redirect::temporary("/check") }))
        .route("/published", get(|| async { Redirect::temporary("/copy") }))
        .route("/sources", get(|| async { Html(SOURCES) }))
        .route("/feed", get(|| async { Redirect::temporary("/rss") }))
        .route("/rss", get(|| async { ([(header::CONTENT_TYPE, "application/rss+xml")], RSS) }))
        .route("/atom", get(|| async { ([(header::CONTENT_TYPE, "application/xml")], ATOM) }))
        .layer(axum::middleware::from_fn(
            move |request: Request<Body>, next: axum::middleware::Next| {
                if request.uri().path() != "/robots.txt" {
                    log.lock().unwrap().push(request.uri().path().to_owned());
                }
                async move { next.run(request).await }
            },
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let base = format!("http://example.com:{}", address.port());
    let index = root.join("index");
    LocalIndex::open_for_write(&index)
        .unwrap()
        .upsert_page(&Page {
            url: &format!("{base}/page"),
            title: "sourcefixture",
            body: "localexcerpt",
            lang: "en",
            snippet: "",
        })
        .unwrap();
    let mut settings = Settings::defaults();
    settings.engines.clear();
    settings.search.wikipedia_index_path.clear();
    settings.search.local_index_path = index.display().to_string();
    settings.search.embedding_url = format!("http://{address}");
    settings.server.secret_key = "test".into();
    settings.mcp.auth_token = "direct".into();
    settings.mcp.agents.push(AgentAccess {
        name: "discovery".into(),
        token: "discovery".into(),
        tools: vec!["search".into(), "resolve_source".into()],
        ..Default::default()
    });
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[("example.com".into(), address)],
    )
    .unwrap();
    Site {
        app: router(AppState::new(searcher)),
        base,
        hits,
    }
}

impl Site {
    async fn tool(&self, token: &str, name: &str, args: Value) -> Value {
        let request = Request::post(format!("/api/v1/tools/{name}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(args.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status, StatusCode::OK, "{name}: {value}");
        value
    }
}

#[tokio::test]
async fn source_resolution() {
    // Tool profiles, direct fetch permission and job paths are process-wide.
    let root = tempfile::tempdir().unwrap();
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .env("XYZ_ALLOW_FETCH", "1")
        .env("XYZ_ALLOW_INDEX", "1")
        .env("XYZ_TOOLS", "full")
        .env_remove("XYZ_QDRANT_URL")
        .env_remove("XYZ_WEBHOOK_URL")
        .env("XYZ_JOB_DIR", root.path())
        .args(["--ignored", "--exact", "resolution_worker", "--nocapture"])
        .output()
        .await
        .unwrap();
    print!("{}", String::from_utf8_lossy(&output.stdout));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "run by source_resolution with isolated settings"]
async fn resolution_worker() {
    let root = tempfile::tempdir().unwrap();
    let site = fixture(root.path()).await;
    let url = format!("{}/page", site.base);
    let found = site
        .tool(
            "discovery",
            "resolve_source",
            json!({"input":"sourcefixture"}),
        )
        .await;
    assert_eq!(found["scope"], "url_only", "{found}");
    assert_eq!(found["alternatives"][0]["url"], url);
    assert!(!found.to_string().contains("localexcerpt"));
    let denied = site
        .tool("discovery", "resolve_source", json!({"input":url}))
        .await;
    assert_eq!(denied["scope"], "unavailable", "{denied}");
    assert_eq!(denied["error_kind"], "fetch_required");
    assert!(site.hits.lock().unwrap().is_empty());
    let source = site
        .tool("direct", "resolve_source", json!({"input":url}))
        .await;
    assert_eq!(source["scope"], "body", "{source}");
    assert_eq!(source["discovery_url"], url);
    assert_eq!(source["source_url"], url);
    assert!(source["retrieved_at"].is_string());
    assert_eq!(source["text"], "originalsource");
    assert_eq!(&*site.hits.lock().unwrap(), &["/page"]);
    let index = LocalIndex::open(&root.path().join("index")).unwrap();
    let base = &site.base;
    for (path, scope, kind, rules) in [
        ("page", "body", None, None),
        ("noindex", "body", None, Some("noindex")),
        ("nofollow", "body", None, Some("nofollow")),
        ("nosnippet", "body", None, Some("nosnippet")),
        ("blocked", "unavailable", Some("robots"), None),
        ("check", "unavailable", Some("challenge"), None),
        ("login", "unavailable", Some("login_required"), None),
        ("missing", "unavailable", Some("not_found"), None),
        ("busy", "unavailable", Some("rate_limited"), None),
    ] {
        site.hits.lock().unwrap().clear();
        let input = format!("{base}/{path}");
        let output = site
            .tool("direct", "resolve_source", json!({"input":input}))
            .await;
        let hits = site.hits.lock().unwrap().clone();
        index.reload().unwrap();
        println!(
            "{path}: {} ms, GET={hits:?}, documents={}",
            output["elapsed_ms"],
            index.document_count()
        );
        assert_eq!(index.document_count(), 1);
        assert_eq!(output["scope"], scope, "{path}: {output}");
        assert_eq!(output["error_kind"], json!(kind), "{path}: {output}");
        assert_eq!(output["restrictions"], json!(rules));
        assert_eq!(output["alternatives"], json!([]));
        assert!(output["checked_at"].is_string());
        if kind.is_some() {
            assert!(output["source_url"].is_null());
            assert!(output["text"].is_null());
            assert!(
                output["suggestions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("authorized_export"))
            );
            assert!(!output.to_string().contains("blockedbody"));
        } else {
            assert!(output["text"].is_string());
            assert_eq!(output["source_url"], input);
        }
        if path == "busy" {
            assert_eq!(output["retry_after_seconds"], 0);
        }
        let expected = if path == "blocked" {
            vec![]
        } else {
            vec![format!("/{path}")]
        };
        assert_eq!(hits, expected);
    }
    let input = format!("{base}/check");
    for (target, kind, expected) in [
        (
            "http://127.0.0.1/prohibited".to_string(),
            "invalid_url",
            vec![],
        ),
        (
            "http://user:password@example.com/".into(),
            "invalid_url",
            vec![],
        ),
        (format!("{input}#again"), "invalid_url", vec![]),
        (format!("{base}/blocked"), "robots", vec![]),
        (format!("{base}/bounce"), "redirect", vec!["/bounce"]),
    ] {
        site.hits.lock().unwrap().clear();
        let output = site
            .tool(
                "direct",
                "resolve_source",
                json!({"input":input, "alternative_url":target}),
            )
            .await;
        assert_eq!(output["error_kind"], kind, "{output}");
        assert!(!output.to_string().contains("password"));
        assert_eq!(*site.hits.lock().unwrap(), expected);
    }
    site.hits.lock().unwrap().clear();
    let copy = site
        .tool(
            "direct",
            "resolve_source",
            json!({"input":input,"alternative_url":format!("{base}/published")}),
        )
        .await;
    assert_eq!(copy["scope"], "alternative", "{copy}");
    assert_eq!(copy["discovery_url"], input);
    assert_eq!(copy["source_url"], format!("{base}/copy"));
    assert_eq!(copy["source_kind"], "markdown");
    assert!(copy["reason"].is_string());
    assert!(copy["text"].as_str().unwrap().contains("authorizedcopy"));
    let hits = site.hits.lock().unwrap().clone();
    println!(
        "alternative: {} ms, GET={hits:?}, documents={}",
        copy["elapsed_ms"],
        index.document_count()
    );
    assert_eq!(hits, ["/published", "/copy"]);
    check_advertised_sources(&site).await;
}

async fn check_advertised_sources(site: &Site) {
    let base = &site.base;
    let source = format!("{base}/sources");
    for (tool, args) in [
        ("map_site", json!({"url":source,"sitemap":"skip"})),
        ("resolve_source", json!({"input":source})),
    ] {
        site.hits.lock().unwrap().clear();
        let output = site.tool("direct", tool, args).await;
        let doc = if tool == "map_site" {
            &output["data"][0]
        } else {
            &output
        };
        let alternatives = &doc["alternatives"];
        assert_eq!(alternatives.as_array().unwrap_or(&vec![]).len(), 4, "{doc}");
        for (i, (path, kind)) in [
            ("/copy", "markdown"),
            ("/feed", "rss"),
            ("/atom", "atom"),
            ("/records/paper.pdf", "distribution"),
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(alternatives[i]["kind"], *kind);
            assert_eq!(alternatives[i]["url"], format!("{base}{path}"));
        }
        assert!(!doc.to_string().contains("secret"));
        assert_eq!(*site.hits.lock().unwrap(), ["/sources"]);
    }
    for (path, kind, hits) in [
        ("feed", "rss", vec!["/feed", "/rss"]),
        ("atom", "atom", vec!["/atom"]),
    ] {
        let input = format!("{base}/{path}");
        for (tool, args) in [
            (
                "resolve_source",
                json!({"input":source, "alternative_url":input}),
            ),
            ("get_feed", json!({"url":input})),
        ] {
            site.hits.lock().unwrap().clear();
            let feed = site.tool("direct", tool, args).await;
            assert_eq!(feed["scope"], "metadata", "{feed}");
            assert_eq!(feed["source_url"], format!("{base}/{kind}"));
            assert_eq!(feed["source_kind"], kind);
            assert!(feed["retrieved_at"].is_string());
            assert!(!feed.to_string().contains("summaryonly"));
            assert!(feed["text"].is_null());
            let rows = if tool == "get_feed" {
                &feed["data"]
            } else {
                &feed["entries"]
            };
            assert_eq!(rows[0]["title"], "Overview");
            assert_eq!(rows[0]["url"], format!("{base}/post"));
            assert_eq!(*site.hits.lock().unwrap(), hits);
        }
    }
}
