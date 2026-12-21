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
    fetch::PageReader,
    localindex::LocalIndex,
    settings::Settings,
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

const ARTICLE: &str = r#"
    <title>CAPTCHA の仕組み</title>
    <article><p>captchaexample explains what "Verify you are human" means.</p></article>
    <aside><form><input type="password"><button>Login</button></form></aside>"#;
const CHECK: &str =
    "<title>Just a moment...</title><main>Verify you are human to continue. blockedexample</main>";
const LOGIN: &str =
    r#"<main>ログインしてください。blockedexample<form><input type="password"></form></main>"#;

async fn fixture(index: &Path, js: bool) -> (Router, String, Arc<AtomicUsize>) {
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
    let site = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route("/article", get(move || async move { html(ARTICLE) }))
        .route("/check", get(move || async move { html(CHECK) }))
        .route(
            "/header",
            get(|| async {
                (
                    [("cf-mitigated", "challenge")],
                    Html("<p>blockedexample</p>"),
                )
            }),
        )
        .route("/members", get(move || async move { html(LOGIN) }))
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
    settings.search.wikipedia_index_path.clear();
    settings.search.local_index_path = index.display().to_string();
    settings.search.embedding_url.clear();
    settings.server.secret_key = "test".into();
    settings.mcp.auth_token = "test".into();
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
    (
        router(AppState::new(searcher)),
        format!("http://example.com:{}", address.port()),
        hits,
    )
}

async fn post(app: &Router, path: &str, args: Value) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header(header::AUTHORIZATION, "Bearer test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(args.to_string()))
        .unwrap();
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
    let args = json!({"job_id":job["job_id"]});
    for _ in 0..150 {
        let state = tool(app, "get_job_status", args.clone()).await;
        if !matches!(state["status"].as_str(), Some("queued" | "running")) {
            let result = tool(app, "get_job_results", args).await;
            return (state, result["page"].clone());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("job timed out for {url}");
}

#[test]
fn scrape_and_crawl_only_accept_the_article() {
    run_access_test(false);
}

#[test]
#[ignore = "requires tools/page-renderer's Firefox installation"]
fn js_scrape_and_crawl_only_accept_the_article() {
    run_access_test(true);
}

fn run_access_test(js: bool) {
    // Tool permissions and job paths are process-wide.
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .env("XYZ_ALLOW_FETCH", "1")
        .env("XYZ_ALLOW_INDEX", "1")
        .env("XYZ_TOOLS", "full")
        .env("XYZ_JOB_DIR", root.path())
        .env("XYZ_TEST_ACCESS", if js { "js" } else { "static" })
        .args(["--ignored", "--exact", "access_worker", "--nocapture"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "run in a private process via scrape_and_crawl_only_accept_the_article"]
async fn access_worker() {
    assert!(std::env::var_os("XYZ_TEST_ACCESS").is_some());
    let index = std::path::PathBuf::from(std::env::var_os("XYZ_JOB_DIR").unwrap()).join("index");
    let (app, base, hits) =
        fixture(&index, std::env::var("XYZ_TEST_ACCESS").unwrap() == "js").await;
    let mut outcomes = vec![];
    for path in ["article", "check", "header", "members", "denied", "busy"] {
        let url = format!("{base}/{path}");
        let (status, response) = post(
            &app,
            "/v2/scrape",
            json!({"url":url,"formats":["markdown"]}),
        )
        .await;
        let (job, page) = crawl(&app, &url).await;
        outcomes.push((path, status.as_u16(), job["indexed"].as_u64().unwrap()));
        if path == "article" {
            assert!(
                response["data"]["markdown"]
                    .as_str()
                    .unwrap()
                    .contains("captchaexample")
            );
            assert_eq!(page["status"], "ok");
        }
    }
    let db = LocalIndex::open(&index).unwrap();
    assert_eq!(db.search("captchaexample", 10).unwrap().len(), 1);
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
        ],
        "blocked pages indexed: {}",
        leaked.len()
    );
    assert!(leaked.is_empty());
    assert_eq!(hits.load(Ordering::Relaxed), 12);
}

#[tokio::test]
#[ignore = "local release benchmark, see docs/access-pages.md"]
async fn measure_access_scrapes() {
    let root = tempfile::tempdir().unwrap();
    let js = std::env::var_os("XYZ_TEST_JS").is_some();
    let (app, base, hits) = fixture(root.path(), js).await;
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
