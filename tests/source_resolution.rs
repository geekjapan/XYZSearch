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
    settings::{AgentAccess, EngineConfig, SearchMode, Settings},
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const ARTICLE: &str = r#"<link rel="alternate" type="text/markdown" href="/copy">
    <main><h1>Rust 所有権</h1><p>Each value has one owner.</p></main>
    <script type="application/json" id="__NEXT_DATA__">
    {"props":{"pageProps":{"article":{"title":"Rust 所有権","url":"/article",
    "visibility":"public","status":"published","body":"Each value has one owner. The value drops when that owner goes out of scope. 所有権の例。"},
    "viewer":{"name":"privatecanary"}}}}</script>"#;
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
    reader: PageReader,
    base: String,
    hits: Arc<Mutex<Vec<String>>>,
}

async fn fixture(root: &Path) -> Site {
    let hits = Arc::new(Mutex::new(Vec::new()));
    let log = hits.clone();
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let server = Router::new()
        .route(
            "/robots.txt",
            get(|| async { "User-agent: *\nDisallow: /blocked\n" }),
        )
        .route(
            "/page",
            get(|| async { Html("<article>originalsource</article>") }),
        )
        .route("/article", get(|| async { Html(ARTICLE) }))
        .route("/script-private", get(|| async { Html(r#"<article>Loading</article>
            <script>
              const tag = document.createElement('meta')
              tag.name = 'robots'
              tag.content = 'noindex'
              document.head.appendChild(tag)
              document.querySelector('article').textContent = 'renderedsource'
            </script>"#) }))
        .route("/noindex", get(|| async { Html("<meta name=robots content=noindex><title>ephemeralsource</title><article>ephemeralsource</article>") }))
        .route("/header-private", get(|| async { ([("x-robots-tag", "noindex")], "ephemeralsource") }))
        .route("/alias", get(|| async { Redirect::temporary("/changed") }))
        .route("/changed", get(move || {
            let public = first.swap(false, std::sync::atomic::Ordering::Relaxed);
            async move {
                if public { Html("<article>previouscopy</article>") } else { Html("<meta name=robots content=noindex><article>withdrawncopy</article>") }
            }
        }))
        .route("/to-private", get(|| async { Redirect::temporary("/noindex") }))
        .route("/nofollow", get(|| async { ([("x-robots-tag", "nofollow")], Html("<link rel=alternate href=/copy type=text/markdown><article>nofollowsource</article>")) }))
        .route("/nosnippet", get(|| async { ([("x-robots-tag", "nosnippet")], Html("<article>privatesnippet</article>")) }))
        .route("/login", get(|| async { Html("<form><input type=password>blockedbody</form>") }))
        .route("/check", get(|| async { Html("<title>Just a moment...</title><p>Verify you are human. blockedbody</p>") }))
        .route("/busy", get(|| async { (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], "blockedbody") }))
        .route("/guide.md", get(|| async { "# Live source with `borrow<T>()`" }))
        .route("/mixed", get(|| async { ([(header::CONTENT_TYPE, "text/markdown")],
            "# Published note\n\nVisible words.\n<script type='application/json'>{\"settings\":\"privatecanary\"}</script>\n<span hidden>hiddenvalue</span>"
        ) }))
        .route("/sample", get(|| async { ([(header::CONTENT_TYPE, "text/markdown")],
            "# Code\n\n```html\n<script>example()</script>\n```"
        ) }))
        .route("/copy", get(|| async { ([(header::CONTENT_TYPE, "text/markdown")], "# authorizedcopy") }))
        .route("/bounce", get(|| async { Redirect::temporary("/check") }))
        .route("/published", get(|| async { Redirect::temporary("/copy") }))
        .route("/sources", get(|| async { Html(SOURCES) }))
        .route("/catalog", get(|| async { Html("<link rel=alternate type=text/markdown href=/copy>") }))
        .route("/feed", get(|| async { Redirect::temporary("/rss") }))
        .route("/recent-feed", get(|| async {
            let today = chrono::Utc::now().date_naive();
            let xml = format!("<rss><channel><item><guid>post-1</guid><title>Rust 記事</title>
                <link>/never-follow</link><pubDate>{today}</pubDate>
                <description>hidden-canary</description></item></channel></rss>");
            ([("content-type", "application/rss+xml"), ("x-robots-tag", "noindex,nosnippet")], xml)
        }))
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
    // Even when the host defaults to external search, discovery must stay local.
    let mut external = EngineConfig::new("mwmbl", "mwmbl", "mwm", &["general"]);
    external.base_url = Some(format!("http://{address}/api/v1"));
    settings.engines = vec![external];
    settings.search.mode = Some(SearchMode::ExternalOnly);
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
    settings.mcp.agents.push(AgentAccess {
        name: "fetcher".into(),
        token: "fetcher".into(),
        tools: vec!["resolve_source".into()],
        fetch: true,
        ..Default::default()
    });
    for (role, fetch) in [("feed-reader", true), ("feed-restricted", false)] {
        settings.mcp.agents.push(AgentAccess {
            name: role.into(),
            token: role.into(),
            tools: ["search", "resolve_source", "research_sources"]
                .map(String::from)
                .to_vec(),
            fetch,
            ..Default::default()
        });
    }
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[("example.com".into(), address)],
    )
    .unwrap();
    Site {
        reader: searcher.page_reader.clone(),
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
        self.response(name, request).await
    }

    async fn response(&self, name: &str, request: Request<Body>) -> Value {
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
    let (tx, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let vectors = Router::new().fallback(move |uri: axum::http::Uri| {
        tx.send(uri.path().to_string()).unwrap();
        async { axum::Json(json!({})) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, vectors).await.unwrap() });
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .env("XYZ_ALLOW_FETCH", "1")
        .env("XYZ_ALLOW_INDEX", "1")
        .env("XYZ_TOOLS", "full")
        .env("XYZ_QDRANT_URL", &server)
        .env("XYZ_LLM_URL", &server)
        .env("XYZ_EMBED_MODEL", "fixture")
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
    // Only withdraw a stale vector, never send the page for embedding.
    assert!(calls.try_recv().unwrap().ends_with("/points/delete"));
    assert!(calls.try_recv().is_err());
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
    let missing = site
        .tool(
            "discovery",
            "resolve_source",
            json!({"input":"nouseresults"}),
        )
        .await;
    assert_eq!(missing["error_kind"], "not_found", "{missing}");
    let denied_search = site
        .tool(
            "fetcher",
            "resolve_source",
            json!({"input":"sourcefixture"}),
        )
        .await;
    assert_eq!(
        denied_search["error_kind"], "search_required",
        "{denied_search}"
    );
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
    assert_eq!(copy["body_source"], "markdown");
    assert!(copy["reason"].is_string());
    assert!(copy["text"].as_str().unwrap().contains("authorizedcopy"));
    let hits = site.hits.lock().unwrap().clone();
    println!(
        "alternative: {} ms, GET={hits:?}, documents={}",
        copy["elapsed_ms"],
        index.document_count()
    );
    assert_eq!(hits, ["/published", "/copy"]);
    check_feed_permissions(&site).await;
    check_advertised_sources(&site).await;
    check_reader_provenance(&site).await;
    check_published_article(&site).await;
    check_retention(&site, &root.path().join("index")).await;
}

async fn check_feed_permissions(site: &Site) {
    let input = format!("{}/recent-feed", site.base);
    let args = json!({"query":"Rust","mode":"external","sources":["feed"],"feed_urls":[input]});
    site.hits.lock().unwrap().clear();
    let denied = site
        .tool("feed-restricted", "research_sources", args.clone())
        .await;
    assert_eq!(denied["comparison"]["feed"]["warning"], "access_denied");
    assert!(site.hits.lock().unwrap().is_empty());
    for _ in 0..2 {
        let out = site
            .tool("feed-reader", "research_sources", args.clone())
            .await;
        assert_eq!(out["timeline"][0]["feed_sources"][0]["entry_id"], "post-1");
        assert_eq!(out["timeline"][0]["feed_sources"][0]["source_url"], input);
        assert_eq!(out["timeline"][0]["snippet"], "");
        assert!(!out.to_string().contains("hidden-canary"));
    }
    assert_eq!(*site.hits.lock().unwrap(), ["/recent-feed", "/recent-feed"]);
}

async fn check_published_article(site: &Site) {
    let url = format!("{}/article", site.base);
    site.hits.lock().unwrap().clear();
    let article = site.reader.read(&url, 512).await.unwrap();
    assert!(article.text.contains("所有権の例"));
    assert!(!article.text.contains("privatecanary"));

    for (tool, args, field) in [
        ("read_page", json!({"url":url}), "text"),
        ("resolve_source", json!({"input":url}), "text"),
        (
            "scrape_page",
            json!({"url":url,"formats":"markdown,records,chunks"}),
            "markdown",
        ),
    ] {
        let response = site.tool("direct", tool, args).await;
        assert_eq!(response["body_source"], "next_js", "{tool}");
        assert_eq!(response[field], article.text.as_ref(), "{tool}");
        assert!(!response.to_string().contains("privatecanary"));
    }

    let v2 = Request::post("/v2/scrape")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, "Bearer direct")
        .body(Body::from(
            json!({"url":url,"formats":["markdown","rawHtml"]}).to_string(),
        ))
        .unwrap();
    let page = site.response("/v2/scrape", v2).await;
    assert_eq!(page["data"]["metadata"]["bodySource"], "next_js");
    assert_eq!(page["data"]["metadata"]["sourceURL"], url);
    assert_eq!(page["data"]["rawHtml"], ARTICLE);
    assert_eq!(page["data"]["markdown"], article.text.as_ref());

    let request = Request::get(format!("/crawl?url={url}&max_pages=1"))
        .header(header::AUTHORIZATION, "Bearer direct")
        .body(Body::empty())
        .unwrap();
    let report = site.response("/crawl", request).await;
    let page = &report["pages"][0];
    assert_eq!(page["body_source"], "next_js");
    assert_eq!(page["markdown"], article.text.as_ref());
    assert_eq!(
        page["digest"],
        rustxng::crawl::body_digest(ARTICLE.as_bytes())
    );
    assert!(!page.to_string().contains("privatecanary"));
    assert!(
        site.hits
            .lock()
            .unwrap()
            .iter()
            .all(|path| path == "/article")
    );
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

async fn check_retention(site: &Site, index_path: &Path) {
    let url = format!("{}/noindex", site.base);
    let jobs = std::path::PathBuf::from(std::env::var_os("XYZ_JOB_DIR").unwrap());
    LocalIndex::open_for_write(index_path)
        .unwrap()
        .upsert_page(&Page {
            url: &url,
            title: "previousentry",
            body: "previousentry",
            lang: "en",
            snippet: "",
        })
        .unwrap();
    for write in [true, false] {
        let job = site
            .tool(
                "direct",
                "crawl_site",
                json!({"url":url,"max_pages":1,"index":write}),
            )
            .await;
        let id = job["job_id"].as_str().unwrap();
        let args = json!({"job_id":id});
        for _ in 0..500 {
            let status = site.tool("direct", "get_job_status", args.clone()).await;
            if !matches!(status["status"].as_str(), Some("running" | "queued")) {
                assert_eq!(status["status"], "completed", "{status}");
                assert_eq!(status["indexed"], 0);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let result = site.tool("direct", "get_job_results", args).await;
        let page = &result["page"];
        assert_eq!(page["robots"], "noindex");
        let job_folder = jobs.join(id);
        let data = std::fs::read_to_string(job_folder.join("0")).unwrap();
        let state: Value =
            serde_json::from_slice(&std::fs::read(job_folder.join("state")).unwrap()).unwrap();
        println!(
            "noindex job write={write} stored-body={} digests={}",
            page["markdown"].is_string(),
            state["bodies"].as_object().unwrap().len()
        );
        assert!(
            page["markdown"].is_null() && page["digest"].is_null() && page["fingerprint"].is_null(),
            "{page}"
        );
        assert!(!data.contains("ephemeralsource"));
        assert_eq!(state["frontier"], json!([]));
        assert_eq!(state["bodies"], json!({}));
        let index = LocalIndex::open(index_path).unwrap();
        assert_eq!(index.document_count(), 1);
        assert!(!index.has_url(&url));
    }
    let watch = site
        .tool(
            "direct",
            "monitor_create",
            json!({"urls":[url],"interval_seconds":60}),
        )
        .await;
    let id = watch["monitor_id"].as_str().unwrap();
    let report = site
        .tool("direct", "monitor_check", json!({"monitor_id":id}))
        .await;
    let data = std::fs::read_to_string(jobs.join("monitors").join(id).join("state")).unwrap();
    let state: Value = serde_json::from_str(&data).unwrap();
    assert!(!data.contains("ephemeralsource"));
    assert_eq!(state["pages"], json!({}));
    assert_eq!(report["urls"], json!([]));
    assert_eq!(report["active"], false);
    assert!(report["next_check"].is_null());
    let protected = format!("{}/check", site.base);
    let watch = site
        .tool(
            "direct",
            "monitor_create",
            json!({"urls":[protected],"interval_seconds":60}),
        )
        .await;
    for _ in 0..2 {
        let report = site
            .tool(
                "direct",
                "monitor_check",
                json!({"monitor_id":watch["monitor_id"]}),
            )
            .await;
        assert_eq!(report["paused_urls"], json!([protected]));
        assert_eq!(report["active"], true);
        assert!(report["next_check"].is_null());
    }
}

#[tokio::test]
async fn each_explicit_noindex_read_is_fresh() {
    let root = tempfile::tempdir().unwrap();
    let site = fixture(root.path()).await;
    for path in ["/noindex", "/header-private", "/to-private"] {
        site.hits.lock().unwrap().clear();
        let url = format!("{}{path}", site.base);
        for _ in 0..2 {
            let page = site.reader.read(&url, 4000).await.unwrap();
            assert!(page.text.contains("ephemeralsource"));
        }
        let hits = site.hits.lock().unwrap().clone();
        assert_eq!(hits.iter().filter(|p| *p == path).count(), 2, "{hits:?}");
        assert!(site.reader.page_cache().is_empty());
    }
}

async fn check_reader_provenance(site: &Site) {
    let base = &site.base;
    for (path, final_path, scope, kind) in [
        ("published", "copy", "body", "markdown"),
        ("to-private", "noindex", "body", "page"),
        ("feed", "rss", "metadata", "rss"),
    ] {
        let url = format!("{base}/{path}");
        let doc = site.tool("direct", "read_page", json!({"url":url})).await;
        assert_eq!(doc["url"], url);
        assert_eq!(doc["source_url"], format!("{base}/{final_path}"), "{doc}");
        assert_eq!(doc["scope"], scope);
        assert_eq!(doc["source_kind"], kind);
        if kind == "markdown" {
            assert_eq!(doc["body_source"], "markdown");
        }
        assert!(doc["retrieved_at"].is_string());
        if path == "to-private" {
            assert_eq!(doc["restrictions"], "noindex");
        }
    }
    for (path, source, expected) in [
        ("mixed", "html", "Visible words."),
        ("sample", "markdown", "<script>example()</script>"),
    ] {
        let url = format!("{base}/{path}");
        for (tool, args, field) in [
            ("read_page", json!({"url":url}), "text"),
            ("resolve_source", json!({"input":url}), "text"),
            (
                "scrape_page",
                json!({"url":url,"formats":"markdown,records,chunks"}),
                "markdown",
            ),
        ] {
            let doc = site.tool("direct", tool, args).await;
            let text = doc[field].as_str().unwrap();
            assert!(text.contains(expected), "{tool} {path}");
            assert!(!doc.to_string().contains("privatecanary"), "{tool} {path}");
            assert!(!doc.to_string().contains("hiddenvalue"), "{tool} {path}");
            assert_eq!(doc["body_source"], source, "{tool} {path}");
        }
    }
    let cached = format!("{base}/guide.md");
    let key = rustxng::fetch::PageCache::key(&url::Url::parse(&cached).unwrap(), None);
    site.reader.page_cache().insert(
        &key,
        rustxng::fetch::ServedPage {
            body: rustxng::fetch::ServedPageBody::Text(
                "# Cached Markdown

`fn borrow<T>()`"
                    .into(),
            ),
            etag: None,
            last_modified: None,
            media_type: "text/plain".into(),
            final_url: cached.clone(),
            fetched_at: "2025-01-02T03:04:05Z".into(),
            x_robots_tag: None,
            link_header: None,
            redirect_hops: 0,
        },
    );
    site.hits.lock().unwrap().clear();
    let page = site.reader.read(&cached, 512).await.unwrap();
    assert!(page.text.contains("Cached Markdown"));
    assert_eq!(
        page.provenance.unwrap().body_source,
        Some(rustxng::content::BodySource::Markdown)
    );
    assert!(site.hits.lock().unwrap().is_empty());
    let resolved = site
        .tool("direct", "resolve_source", json!({"input":cached}))
        .await;
    assert_eq!(resolved["source_kind"], "markdown");
    assert_eq!(resolved["body_source"], "markdown");
    assert!(
        resolved["text"]
            .as_str()
            .unwrap()
            .contains("Live source with `borrow<T>()`")
    );
    assert_eq!(&*site.hits.lock().unwrap(), &["/guide.md"]);
    let links = site
        .tool(
            "direct",
            "resolve_source",
            json!({"input":format!("{base}/catalog")}),
        )
        .await;
    assert_eq!(links["scope"], "url_only", "{links}");
    assert_eq!(links["alternatives"][0]["url"], format!("{base}/copy"));
    let scoped = site
        .tool(
            "discovery",
            "resolve_source",
            json!({"input":"site:example.com sourcefixture"}),
        )
        .await;
    assert_eq!(scoped["scope"], "url_only", "{scoped}");
}

#[tokio::test]
#[ignore = "requires tools/page-renderer's Firefox installation"]
async fn rendered_noindex_is_not_cached() {
    let root = tempfile::tempdir().unwrap();
    let site = fixture(root.path()).await;
    let reader = site.reader.with_renderer(
        vec![
            "node".into(),
            format!(
                "{}/tools/page-renderer/render.cjs",
                env!("CARGO_MANIFEST_DIR")
            ),
        ],
        rustxng::settings::PageRendererFallback::None,
    );
    for _ in 0..2 {
        let page = reader
            .read(&format!("{}/script-private", site.base), 100)
            .await
            .unwrap();
        assert_eq!(&*page.text, "renderedsource");
        assert_eq!(
            page.provenance.unwrap().restrictions.as_deref(),
            Some("noindex")
        );
        assert!(reader.page_cache().is_empty());
    }
    assert_eq!(
        site.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.as_str() == "/script-private")
            .count(),
        2
    );
}

#[tokio::test]
async fn noindex_invalidates_a_previous_redirected_extraction() {
    let root = tempfile::tempdir().unwrap();
    let site = fixture(root.path()).await;
    let alias = format!("{}/alias", site.base);
    let actual = format!("{}/changed", site.base);
    for (url, expected) in [
        (&alias, "previouscopy"),
        (&actual, "withdrawncopy"),
        (&alias, "withdrawncopy"),
    ] {
        let page = site.reader.read(url, 4000).await.unwrap();
        assert_eq!(&*page.text, expected, "{url}");
    }
}
