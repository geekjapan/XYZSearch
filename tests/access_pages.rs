// SPDX-License-Identifier: AGPL-3.0-or-later
//! A successful HTTP response can still be a request for verification.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    response::Html,
    routing::get,
};
use http_body_util::BodyExt;
use rustxng::{
    aggregator::Searcher,
    fetch::{PageCache, PageReader},
    localindex::LocalIndex,
    settings::{AgentAccess, Settings},
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

const VISIBILITY: &str = include_str!("fixtures/extraction/visibility.html");
const EXPECTED: &[&str] = &[
    "Rust ownership gives each value one owner.",
    "語句の解説。",
    "U+200B",
    "👩‍💻",
    "✈️",
    "می‌روم",
    "क्षि",
    "é",
    "press Enter.",
    "Visible override",
    "Normal flow",
    "Positioned text",
    "名前",
    "Version history",
    "Current release",
    r#"let z = "\u{200b}";"#,
    "    assert!(x < 3);",
    "x+1",
    "borrow",
    "OK",
];

const ARTICLE: &str = r#"
    <title>CAPTCHA の仕組み</title>
    <article><p>captchaexample explains what "Verify you are human" means.</p></article>
    <aside><form><input type="password"><button>Login</button></form></aside>"#;
const CHECK: &str =
    "<title>Just a moment...</title><main>Verify you are human to continue. blockedexample</main>";
const LOGIN: &str =
    r#"<main>ログインしてください。blockedexample<form><input type="password"></form></main>"#;

struct Fixture {
    app: Router,
    base: String,
    hits: Arc<AtomicUsize>,
    reader: PageReader,
}

async fn fixture(index: &Path, js: bool) -> Fixture {
    fixture_with_agents(index, js, Vec::new()).await
}

async fn fixture_with_agents(index: &Path, js: bool, agents: Vec<AgentAccess>) -> Fixture {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&hits);
    let html = move |body: &'static str| {
        Html(if js {
            format!(
                "<body>Loading<script>document.body.innerHTML={}</script>",
                json!(body)
            )
        } else {
            body.to_owned()
        })
    };
    let archived = Arc::new(AtomicUsize::new(0));
    let site = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route("/article", get(move || async move { html(ARTICLE) }))
        .route("/catalog", get(|| async {
            Html(r#"<a href="/item?id=1">First</a><a href="/item?id=2">Second</a>"#)
        }))
        .route("/visibility", get(|| async { Html(VISIBILITY) }))
        .route("/visibility-updated", get(|| async { Html(
            VISIBILITY.replace("maskedexample", "maskedrevision")
        ) }))
        .route("/layout", get(|| async { Html(
            r#"<style>.secret{display:none}.review{display:block!important}.away{position:absolute;left:-3500px}</style>
            <main><p class="secret">maskedexample css</p>
            <p style="display:none" class="review">Visible after CSS</p>
            <div class="away"><p>maskedexample position</p></div>
            <p style="margin-top:2200px">Below the fold</p>
            <p>Visible 日本語 👩‍💻</p>
            <script>document.querySelector('.secret').textContent += ' dynamic';</script></main>"#
        ) }))
        .route("/check", get(move || async move { html(CHECK) }))
        .route(
            "/markdown",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/markdown")],
                    "# Security check\n\nVerify you are human to continue.",
                )
            }),
        )
        .route(
            "/header",
            get(|| async {
                (
                    [("cf-mitigated", "challenge")],
                    Html("<p>blockedexample</p>"),
                )
            }),
        )
        .route(
            "/retry-challenge",
            get(|| async {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [("cf-mitigated", "Challenge"), ("retry-after", "0")],
                    Html("<p>blockedexample</p>"),
                )
            }),
        )
        .route("/members", get(move || async move { html(LOGIN) }))
        .route(
            "/unclear",
            get(
                move || async move { html("<main><div class='cf-turnstile'></div>Waiting</main>") },
            ),
        )
        .route(
            "/archive",
            get(move || {
                let first = archived.fetch_add(1, Ordering::Relaxed) == 0;
                async move {
                    if first {
                        html("<p>savedarticle</p>")
                    } else {
                        html("<main>Verify you are human. blockedexample</main>")
                    }
                }
            }),
        )
        .route("/denied", get(|| async { StatusCode::FORBIDDEN }))
        .route("/busy", get(|| async { StatusCode::TOO_MANY_REQUESTS }))
        .layer(axum::middleware::from_fn(
            move |request: Request<Body>, next: axum::middleware::Next| {
                if request.uri().path() != "/robots.txt" {
                    count.fetch_add(1, Ordering::Relaxed);
                }
                async move { next.run(request).await }
            },
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });

    let mut settings = Settings::defaults();
    settings.engines.clear();
    if std::env::var("XYZ_TEST_VECTOR_MODE").as_deref() == Ok("configured") {
        let mut engine =
            rustxng::settings::EngineConfig::new("mwmbl", "mwmbl", "mwm", &["general"]);
        engine.base_url = Some(format!("http://{address}/api/v1"));
        settings.engines.push(engine);
    }
    settings.search.wikipedia_index_path.clear();
    settings.search.local_index_path = index.display().to_string();
    settings.search.embedding_url.clear();
    settings.server.secret_key = "test".into();
    settings.mcp.auth_token = "test".into();
    settings.mcp.agents = agents;
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[("example.com".into(), address)],
    )
    .unwrap();
    if js {
        searcher.page_reader = searcher.page_reader.with_renderer(
            vec![
                "node".into(),
                format!(
                    "{}/tools/page-renderer/render.cjs",
                    env!("CARGO_MANIFEST_DIR")
                ),
            ],
            rustxng::settings::PageRendererFallback::None,
        );
    }
    Fixture {
        reader: searcher.page_reader.clone(),
        app: router(AppState::new(searcher)),
        base: format!("http://example.com:{}", address.port()),
        hits,
    }
}

async fn post(app: &Router, path: &str, args: Value) -> (StatusCode, Value) {
    post_as(app, "test", path, args).await
}

async fn post_as(app: &Router, token: &str, path: &str, args: Value) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(args.to_string()))
        .unwrap();
    request_json(app, token, request).await
}

async fn get_json(app: &Router, path: &str) -> (StatusCode, Value) {
    request_json(app, "test", Request::get(path).body(Body::empty()).unwrap()).await
}

async fn request_json(
    app: &Router,
    token: &str,
    mut request: Request<Body>,
) -> (StatusCode, Value) {
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn tool(app: &Router, name: &str, args: Value) -> Value {
    let (status, value) = post(app, &format!("/api/v1/tools/{name}"), args).await;
    assert_eq!(status, StatusCode::OK, "{name}: {value}");
    value
}

async fn crawl(app: &Router, url: &str) -> (Value, Value) {
    let job = tool(
        app,
        "crawl_site",
        json!({"url":url,"max_pages":1,"index":true}),
    )
    .await;
    job_results(app, &job).await
}

async fn job_results(app: &Router, job: &Value) -> (Value, Value) {
    let args = json!({"job_id":job["job_id"]});
    for _ in 0..750 {
        let state = tool(app, "get_job_status", args.clone()).await;
        if !matches!(state["status"].as_str(), Some("queued" | "running")) {
            let result = tool(app, "get_job_results", args).await;
            return (state, result["page"].clone());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("job timed out for {job}");
}

#[tokio::test]
async fn raw_reads_and_extraction_do_not_publish_or_cache_confirmation_screens() {
    let root = tempfile::tempdir().unwrap();
    let Fixture {
        app,
        base,
        reader,
        hits,
    } = fixture(root.path(), false).await;
    let cache = reader.page_cache();
    let url = format!("{base}/check");
    let key = PageCache::key(&url.parse().unwrap(), None);
    assert!(
        reader
            .read(&url, 2)
            .await
            .unwrap_err()
            .contains("[challenge]")
    );
    assert!(reader.raw(&url).await.unwrap_err().contains("[challenge]"));
    for route in ["/scrape", "/crawl", "/extract"] {
        let (status, response) = get_json(&app, &format!("{route}?url={url}")).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{route}: {response}");
        assert_eq!(response["error_kind"], "challenge");
        assert!(!response.to_string().contains("blockedexample"));
    }
    assert!(cache.get_stale(&key).is_none());
    let markdown = format!("{base}/markdown");
    assert!(
        reader
            .read(&markdown, 2)
            .await
            .unwrap_err()
            .ends_with("[challenge]")
    );
    let before = hits.load(Ordering::Relaxed);
    let error = reader
        .raw(&format!("{base}/retry-challenge"))
        .await
        .unwrap_err();
    assert!(error.ends_with("[challenge]"), "{error}");
    assert_eq!(hits.load(Ordering::Relaxed), before + 1);

    let good = format!("{base}/article");
    assert!(reader.raw(&good).await.unwrap().contains("captchaexample"));
    assert!(
        cache
            .get(&PageCache::key(&good.parse().unwrap(), None))
            .is_some()
    );
}

#[tokio::test]
async fn scrape_and_crawl_only_accept_the_article() {
    run_access_test(false, false).await;
}

#[tokio::test]
async fn local_only_never_sends_embeddings_on_crawl_or_query() {
    run_access_test(false, true).await;
}

#[tokio::test]
#[ignore = "requires tools/page-renderer's Firefox installation"]
async fn js_scrape_and_crawl_only_accept_the_article() {
    run_access_test(true, false).await;
}

async fn run_access_test(js: bool, local: bool) {
    // An unexpected embedding, delete or LLM call is an observable failure,
    // even if a later operation would have repaired the lexical index.
    let (calls, mut recorded) = tokio::sync::mpsc::unbounded_channel();
    let vectors = Router::new().fallback(
        move |uri: axum::http::Uri, axum::Json(body): axum::Json<Value>| {
            calls.send((uri.path().to_owned(), body)).unwrap();
            async { axum::Json(json!({"data":[{"embedding":[1.0,0.0]}]})) }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, vectors).await.unwrap() });

    // Tool permissions and job paths are process-wide.
    let root = tempfile::tempdir().unwrap();
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .env("XYZ_ALLOW_FETCH", "1")
        .env("XYZ_ALLOW_INDEX", "1")
        .env("XYZ_TOOLS", "full")
        .env("XYZ_QDRANT_URL", &server)
        .env("XYZ_LLM_URL", &server)
        .env("XYZ_EMBED_MODEL", "fixture")
        .env_remove("XYZ_WEBHOOK_URL")
        .env_remove("XYZ_BROWSER_URL")
        .env("XYZ_JOB_DIR", root.path())
        .env(
            "XYZ_TEST_VECTOR_MODE",
            if local { "local" } else { "configured" },
        )
        .env("XYZ_TEST_ACCESS", if js { "js" } else { "static" })
        .args(["--ignored", "--exact", "access_worker", "--nocapture"])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if local {
        assert!(
            recorded.try_recv().is_err(),
            "local-only sent an embedding or Qdrant request"
        );
        return;
    }
    for expected in ["captchaexample", "savedarticle"] {
        let (path, request) = recorded.try_recv().unwrap();
        assert_eq!(path, "/embeddings");
        assert!(request["input"].as_str().unwrap().contains(expected));
        let (path, request) = recorded.try_recv().unwrap();
        assert!(path.ends_with("/points"), "{path}");
        let payload = &request["points"][0]["payload"];
        assert!(payload["snippet"].as_str().unwrap().contains(expected));
    }
    assert!(recorded.try_recv().is_err());
}

#[tokio::test]
#[ignore = "run in a private process via scrape_and_crawl_only_accept_the_article"]
async fn access_worker() {
    assert!(std::env::var_os("XYZ_TEST_ACCESS").is_some());
    let index = std::path::PathBuf::from(std::env::var_os("XYZ_JOB_DIR").unwrap()).join("index");
    let Fixture {
        app,
        base,
        hits,
        reader,
    } = fixture(&index, std::env::var("XYZ_TEST_ACCESS").unwrap() == "js").await;
    let mut outcomes = vec![];
    for (path, expected) in [
        ("article", None),
        ("check", Some("challenge")),
        ("header", Some("challenge")),
        ("members", Some("login_required")),
        ("denied", Some("access_denied")),
        ("busy", Some("rate_limited")),
        ("unclear", Some("indeterminate")),
    ] {
        let url = format!("{base}/{path}");
        let (status, response) = post(
            &app,
            "/v2/scrape",
            json!({"url":url,"formats":["markdown"]}),
        )
        .await;
        let (job, page) = crawl(&app, &url).await;
        outcomes.push((path, status.as_u16(), job["indexed"].as_u64().unwrap()));
        if let Some(kind) = expected {
            assert_eq!(response["errorKind"], kind, "{path}: {response}");
            assert_eq!(response["success"], false);
            assert!(response["error"].as_str().unwrap().contains("official API"));
            assert!(response["data"].is_null());
            assert_eq!(page["error_kind"], kind, "{path}: {page}");
            assert_eq!(job["status"], "failed");
            assert_eq!(job["unique_bodies"], 0);
            assert!(page["markdown"].is_null() && page["digest"].is_null());
            let id = job["job_id"].as_str().unwrap();
            let (_, report) = get_json(&app, &format!("/v2/crawl/{id}")).await;
            assert_eq!(report["data"][0]["metadata"]["errorKind"], kind, "{report}");
            assert_eq!(report["completed"], 0);
        } else {
            assert!(
                response["data"]["markdown"]
                    .as_str()
                    .unwrap()
                    .contains("captchaexample")
            );
            assert_eq!(page["status"], "ok");
        }
    }
    let url = format!("{base}/archive");
    assert_eq!(crawl(&app, &url).await.0["indexed"], 1);
    assert_eq!(crawl(&app, &url).await.0["indexed"], 0);
    let db = LocalIndex::open(&index).unwrap();
    assert_eq!(db.search("savedarticle", 10).unwrap().len(), 1);
    assert_eq!(db.search("captchaexample", 10).unwrap().len(), 1);
    let local = std::env::var("XYZ_TEST_VECTOR_MODE").as_deref() == Ok("local");
    let args = if local {
        json!({"query":"savedarticle"})
    } else {
        json!({"query":"savedarticle","mode":"local"})
    };
    let semantic = tool(&app, "semantic_search", args).await;
    assert!(
        semantic["warning"]
            .as_str()
            .unwrap()
            .starts_with("Keyword results only.")
    );
    assert_eq!(semantic["results"][0]["url"], url);
    let leaked = db.search("blockedexample", 10).unwrap();
    assert_eq!(
        outcomes,
        [
            ("article", 200, 1),
            ("check", 422, 0),
            ("header", 422, 0),
            ("members", 422, 0),
            ("denied", 422, 0),
            ("busy", 422, 0),
            ("unclear", 422, 0),
        ],
        "blocked pages indexed: {}",
        leaked.len()
    );
    assert!(leaked.is_empty());
    assert_eq!(hits.load(Ordering::Relaxed), 16);

    // A batch deduplicates its URL even when no successful body can be cached.
    let gate = format!("{base}/check");
    let job = tool(
        &app,
        "batch_scrape",
        json!({"urls":[gate,gate],"index":true}),
    )
    .await;
    let (status, page) = job_results(&app, &job).await;
    assert_eq!(status["processed"], 1);
    assert_eq!(page["error_kind"], "challenge");
    assert_eq!(hits.load(Ordering::Relaxed), 17);

    // A fresh read with success caching enabled must reject the rendered DOM
    // before even the initial JavaScript shell can enter the page cache.
    assert!(
        reader
            .read(&gate, 2)
            .await
            .unwrap_err()
            .ends_with("[challenge]")
    );
    let key = PageCache::key(&gate.parse().unwrap(), None);
    assert!(reader.page_cache().get_stale(&key).is_none());
    assert_eq!(hits.load(Ordering::Relaxed), 18);

    // A PDF or Office link can be answered with an HTML login wall.
    if std::env::var("XYZ_TEST_ACCESS").unwrap() == "static" {
        for (path, kind) in [("members", "login_required"), ("denied", "access_denied")] {
            let (status, error) = post(
                &app,
                "/api/v1/tools/parse_document",
                json!({"url":format!("{base}/{path}")}),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
            assert!(error.to_string().contains(&format!("[{kind}]")), "{error}");
        }
    }

    let reopened = fixture(&index, false).await;
    for (query, count) in [
        ("blockedexample", 0),
        ("captchaexample", 1),
        ("savedarticle", 1),
    ] {
        let (status, reply) = post(
            &reopened.app,
            "/v2/search",
            json!({"query":query,"mode":"local"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(
            reply["data"]["web"].as_array().unwrap().len(),
            count,
            "{reply}"
        );
    }

    // This token can fetch. Omitting formats must still leave the origin alone.
    for (options, fetch) in [
        (json!({}), false),
        (json!({"formats": []}), false),
        (
            json!({"formats": ["markdown"], "skipTlsVerification": false, "waitFor": 0}),
            true,
        ),
        (json!({"formats": [{"type": "markdown"}]}), true),
    ] {
        let before = hits.load(Ordering::Relaxed);
        let (status, reply) = post(
            &app,
            "/v2/search",
            json!({"query": "captchaexample", "mode": "local", "scrapeOptions": options}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let hit = &reply["data"]["web"][0];
        assert_eq!(hit["url"], format!("{base}/article"));
        assert_eq!(
            hits.load(Ordering::Relaxed) - before,
            usize::from(fetch),
            "{options}"
        );
        assert_eq!(hit["markdown"].is_string(), fetch);
    }
    let (status, mapped) = post(
        &app,
        "/v2/map",
        json!({"url":format!("{base}/catalog"),"sitemap":"include",
               "includeSubdomains":false,"ignoreQueryParameters":false,"origin":"cli"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mapped}");
    assert_eq!(
        mapped["links"],
        json!([{"url":format!("{base}/item?id=1")},{"url":format!("{base}/item?id=2")}])
    );
    check_single_scrape_permissions().await;
}

async fn check_single_scrape_permissions() {
    let root = tempfile::tempdir().unwrap();
    let reader = AgentAccess {
        name: "reader".into(),
        token: "reader".into(),
        tools: vec!["scrape_page".into()],
        fetch: true,
        ..Default::default()
    };
    let Fixture {
        app, base, hits, ..
    } = fixture_with_agents(root.path(), false, vec![reader]).await;
    let url = format!("{base}/article");
    for route in ["/v1/scrape", "/v2/scrape"] {
        let args = json!({"url": url, "waitFor": 0});
        let (status, page) = post_as(&app, "reader", route, args).await;
        assert_eq!(status, StatusCode::OK, "{route}: {page}");
        assert!(
            page["data"]["markdown"]
                .as_str()
                .unwrap()
                .contains("captchaexample")
        );
        let (status, error) = post(&app, route, json!({"url": url, "waitFor": 1})).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{route}: {error}");

        let before = hits.load(Ordering::Relaxed);
        for args in [
            json!({"url": url, "formats": ["markdown", "screenshot"]}),
            json!({"url": url, "formats": ["screenshot", "links"], "waitFor": 0}),
            json!({"url": "invalid", "formats": ["markdown", "screenshot"]}),
        ] {
            let (status, error) = post_as(&app, "reader", route, args).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route}: {error}");
            assert_eq!(error["success"], false);
        }
        assert_eq!(
            hits.load(Ordering::Relaxed),
            before,
            "{route} fetched the article despite a denied screenshot"
        );
    }
}

#[tokio::test]
#[ignore = "local release benchmark, see docs/access-pages.md"]
async fn measure_access_scrapes() {
    let root = tempfile::tempdir().unwrap();
    let js = std::env::var_os("XYZ_TEST_JS").is_some();
    let Fixture {
        app, base, hits, ..
    } = fixture(root.path(), js).await;
    let n = if js { 20 } else { 200 };
    for path in ["article", "check"] {
        let mut times = vec![];
        let mut statuses = std::collections::BTreeMap::new();
        let before = hits.load(Ordering::Relaxed);
        for _ in 0..=n {
            let args = json!({"url":format!("{base}/{path}"), "formats":["markdown"]});
            let started = Instant::now();
            let (status, page) = post(&app, "/v2/scrape", args).await;
            times.push(started.elapsed().as_micros());
            match (path, status.as_u16()) {
                ("article", 200) => assert!(
                    page["data"]["markdown"]
                        .as_str()
                        .unwrap()
                        .contains("captchaexample")
                ),
                ("check", 200) => assert!(
                    page["data"]["markdown"]
                        .as_str()
                        .unwrap()
                        .contains("blockedexample")
                ),
                ("check", 422) => assert!(page["error"].as_str().unwrap().contains("challenge")),
                _ => panic!("{path}: {status} {page}"),
            }
            *statuses.entry(status.as_u16()).or_insert(0) += 1;
        }
        times.remove(0);
        times.sort_unstable();
        let requests = hits.load(Ordering::Relaxed) - before;
        println!(
            "js={js} path={path} samples={n} p95_us={} requests_with_warmup={requests} statuses={statuses:?}",
            times[n * 95 / 100 - 1]
        );
        assert_eq!(requests, n + 1);
    }
}

#[test]
fn visibility_preserves_prose_code_and_math_in_both_formats() {
    use rustxng::content::{main_markdown, main_text, parse_html};
    let page = parse_html(VISIBILITY).unwrap();
    for text in [main_text(&page), main_markdown(&page, None, usize::MAX)] {
        assert_eq!(missing(&text), 0);
        assert!(!text.contains("maskedexample"));
        assert!(!text.contains("Accessible label"));
        assert!(!text.contains('\u{200b}'));
    }
}

fn missing(text: &str) -> usize {
    EXPECTED
        .iter()
        .filter(|expected| !text.contains(**expected))
        .count()
}

#[tokio::test]
#[ignore = "release benchmark for the local visibility fixture"]
async fn measure_visibility() {
    use rustxng::content::{main_markdown, parse_html};
    let root = tempfile::tempdir().unwrap();
    let js = std::env::var_os("XYZ_TEST_JS").is_some();
    let Fixture {
        app, base, hits, ..
    } = fixture(root.path(), js).await;
    let n = if js { 5 } else { 250 };
    let mut scrape = Vec::new();
    let mut extraction = Vec::new();
    let args = json!({"url":format!("{base}/visibility"), "formats":["markdown"]});
    for i in 0..=n {
        let started = Instant::now();
        let document = parse_html(VISIBILITY).unwrap();
        let markdown = main_markdown(&document, None, usize::MAX);
        extraction.push(started.elapsed().as_micros());
        let started = Instant::now();
        let (status, page) = post(&app, "/v2/scrape", args.clone()).await;
        scrape.push(started.elapsed().as_micros());
        assert_eq!(status, StatusCode::OK);
        let output = page["data"]["markdown"].as_str().unwrap();
        assert!(output.contains("visibleexample"));
        for text in [markdown.as_str(), output] {
            if i == 0 {
                println!(
                    "missing={} excluded_hits={}",
                    missing(text),
                    text.matches("maskedexample").count()
                );
            } else {
                assert_eq!(missing(text), missing(output));
                assert_eq!(
                    text.matches("maskedexample").count(),
                    output.matches("maskedexample").count()
                );
            }
        }
    }
    assert_eq!(hits.load(Ordering::Relaxed), n + 1);
    for (name, mut times) in [("parse_markdown", extraction), ("scrape", scrape)] {
        times.remove(0);
        times.sort_unstable();
        println!(
            "js={js} name={name} samples={n} p50_us={} p95_us={} page_requests={n}",
            times[n / 2],
            times[(n * 95).div_ceil(100) - 1]
        );
    }
}

#[tokio::test]
async fn visibility_keeps_the_served_body_separate_from_all_readable_outputs() {
    let root = tempfile::tempdir().unwrap();
    let Fixture {
        app, base, hits, ..
    } = fixture(root.path(), false).await;
    let (status, mut page) = get_json(&app, &format!(
        "/scrape?url={base}/visibility&formats=markdown,chunks,records,raw&include_fingerprint=1"
    )).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    let raw = page["raw"].take();
    assert!(raw == VISIBILITY);
    assert_eq!(
        page["digest"],
        rustxng::crawl::body_digest(VISIBILITY.as_bytes())
    );
    assert_eq!(missing(page["markdown"].as_str().unwrap()), 0);
    assert!(page["chunks"].to_string().contains("visibleexample"));
    assert!(page["records"].to_string().contains("borrow"));
    assert!(!page.to_string().contains("maskedexample"));
    assert_eq!(page["visibility"], "html_only");
    let (status, revised) = get_json(
        &app,
        &format!("/scrape?url={base}/visibility-updated&include_fingerprint=1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits.load(Ordering::Relaxed), 2);
    assert!(revised.get("raw").is_none());
    assert!(!revised.to_string().contains("maskedrevision"));
    assert_ne!(page["digest"], revised["digest"]);
    assert!(page["fingerprint"].is_string());
    assert_eq!(page["fingerprint"], revised["fingerprint"]);
}

#[tokio::test]
#[ignore = "requires tools/page-renderer's Firefox installation"]
async fn visibility_uses_computed_styles_without_rewriting_a_rendered_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let Fixture {
        app,
        base,
        hits,
        reader,
    } = fixture(root.path(), true).await;
    let url = format!("{base}/layout");
    let (status, mut page) = get_json(
        &app,
        &format!("/scrape?url={url}&formats=markdown,chunks,records,raw&include_fingerprint=1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let raw = page["raw"].take();
    let html = raw.as_str().unwrap();
    assert!(html.contains("maskedexample css dynamic"));
    assert!(!html.contains(" hidden"));
    assert_eq!(page["digest"], rustxng::crawl::body_digest(html.as_bytes()));
    assert!(!page.to_string().contains("maskedexample"));
    assert_eq!(page["visibility"], "computed_styles");
    // Use distinct cache keys to count each of the three explicit reads.
    let read = reader.read(&format!("{url}?read"), 4096).await.unwrap();
    let (status, crawl) = get_json(&app, &format!("/crawl?url={url}?crawl&max_pages=1")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(crawl["pages"][0]["visibility"], "computed_styles");
    for text in [
        &*read.text,
        page["markdown"].as_str().unwrap(),
        crawl["pages"][0]["markdown"].as_str().unwrap(),
    ] {
        assert!(text.contains("Below the fold"));
        assert!(text.contains("Visible after CSS"));
        assert!(text.contains("Visible 日本語 👩‍💻"));
        assert!(!text.contains("maskedexample"));
    }
    assert_eq!(hits.load(Ordering::Relaxed), 3);
}
