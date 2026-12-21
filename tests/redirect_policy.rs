//! Redirects must not bypass robots.txt or a crawl's seed origin.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    routing::get,
};
use http_body_util::BodyExt;
use rustxng::{
    aggregator::Searcher,
    fetch::PageReader,
    settings::Settings,
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

async fn serve(app: Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

fn app(overrides: &[(String, std::net::SocketAddr)]) -> Router {
    indexed_app(overrides, "")
}

fn indexed_app(overrides: &[(String, std::net::SocketAddr)], index: &str) -> Router {
    configured_app(overrides, index, vec![])
}

fn configured_app(
    overrides: &[(String, std::net::SocketAddr)],
    index: &str,
    renderer: Vec<String>,
) -> Router {
    let mut settings = Settings::defaults();
    settings.engines.clear();
    settings.search.wikipedia_index_path.clear();
    settings.search.local_index_path = index.into();
    settings.mcp.auth_token = "mock-agent".into();
    settings.server.secret_key = "test".into();
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(&searcher.settings.outgoing, overrides).unwrap();
    if !renderer.is_empty() {
        searcher.page_reader = searcher
            .page_reader
            .with_renderer(renderer, rustxng::settings::PageRendererFallback::None);
    }
    router(AppState::new(searcher))
}

async fn get_response(app: Router, route: &str, url: &str) -> (StatusCode, serde_json::Value) {
    let encoded: String = url::form_urlencoded::byte_serialize(url.as_bytes()).collect();
    let separator = if route.contains('?') { '&' } else { '?' };
    let uri = format!("{route}{separator}url={encoded}");
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn redirected_page_obeys_destination_robots() {
    let site = Router::new()
        .route(
            "/robots.txt",
            get(|| async { "User-agent: *\nDisallow: /blocked\n" }),
        )
        .route(
            "/start",
            get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/blocked")]) }),
        )
        .route("/blocked", get(|| async { "blocked content" }));
    let address = serve(site).await;
    let base = format!("http://example.com:{}", address.port());
    let app = app(&[("example.com".into(), address)]);

    for route in ["/scrape", "/crawl"] {
        let (status, result) = get_response(app.clone(), route, &format!("{base}/start")).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{route}: {result}");
        assert!(
            result["error"]
                .as_str()
                .is_some_and(|error| error.contains("robots.txt")),
            "{route}: {result}"
        );
    }
}

#[tokio::test]
async fn allowed_same_origin_redirect_keeps_final_page_url() {
    let site = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route(
            "/start",
            get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/final")]) }),
        )
        .route("/final", get(|| async { "final content" }));
    let address = serve(site).await;
    let base = format!("http://example.com:{}", address.port());
    let app = app(&[("example.com".into(), address)]);

    for route in ["/scrape", "/crawl"] {
        let (status, result) = get_response(app.clone(), route, &format!("{base}/start")).await;
        assert_eq!(status, StatusCode::OK, "{route}: {result}");
        let page = if route == "/crawl" {
            &result["pages"][0]
        } else {
            &result
        };
        assert_eq!(page["url"], format!("{base}/final"), "{route}: {result}");
    }
}

#[tokio::test]
async fn crawl_rejects_foreign_redirect_before_fetching_destination() {
    let foreign = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route("/page", get(|| async { "foreign content" }));
    let foreign_address = serve(foreign).await;
    let destination = format!("http://foreign.example:{}/page", foreign_address.port());
    let source = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route(
            "/",
            get(move || {
                let destination = destination.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, destination)]) }
            }),
        );
    let source_address = serve(source).await;
    let seed = format!("http://source.example:{}/", source_address.port());
    let app = app(&[
        ("source.example".into(), source_address),
        ("foreign.example".into(), foreign_address),
    ]);

    let (status, result) = get_response(app, "/crawl", &seed).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{result}");
    assert!(
        result["error"]
            .as_str()
            .is_some_and(|error| error.contains("origin")),
        "{result}"
    );
}

#[tokio::test]
async fn access_checks_instead_of_robots_are_unavailable_and_not_cached() {
    for (mitigation, mime, body) in [
        ("challenge", "text/plain", "User-agent: *\nAllow: /\n"),
        ("", "text/plain", "<form><input type=password></form>"),
        ("", "text/plain", "Sign in to continue"),
        (
            "",
            "text/plain",
            "Login required. <form><input type=password></form>",
        ),
        (
            "",
            "text/html; charset=UTF-8",
            "<html><title>Waiting</title></html>",
        ),
        (
            "",
            "text/plain",
            "\u{feff} <!DOCTYPE html><title>Waiting</title>",
        ),
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let log = reads.clone();
        let site = Router::new()
            .route(
                "/robots.txt",
                get(move || {
                    let first = attempts.fetch_add(1, Ordering::SeqCst) == 0;
                    async move {
                        if first {
                            ([("cf-mitigated", mitigation), ("content-type", mime)], body)
                        } else {
                            (
                                [("cf-mitigated", ""), ("content-type", "text/html")],
                                "# <comment>\nUser-agent: *\nAllow: /",
                            )
                        }
                    }
                }),
            )
            .route(
                "/page",
                get(move || {
                    log.fetch_add(1, Ordering::SeqCst);
                    async { "article" }
                }),
            );
        let address = serve(site).await;
        let url = format!("http://example.com:{}/page", address.port());
        let reader =
            PageReader::new(&Default::default(), &[("example.com".into(), address)]).unwrap();
        let result = reader.read(&url, 100).await;
        assert_eq!(reads.load(Ordering::SeqCst), 0, "{body}");
        assert!(result.unwrap_err().contains("robots.txt is unavailable"));
        assert_eq!(&*reader.read(&url, 100).await.unwrap().text, "article");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn access_checks_preserve_retry_after_for_sibling_requests() {
    for (status, wait) in [
        (StatusCode::TOO_MANY_REQUESTS, "3600"),
        (StatusCode::SERVICE_UNAVAILABLE, "3600"),
        (StatusCode::TOO_MANY_REQUESTS, "1"),
    ] {
        let hits = Arc::new(AtomicUsize::new(0));
        let records = hits.clone();
        let site = Router::new()
            .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /" }))
            .fallback(get(move || {
                records.fetch_add(1, Ordering::SeqCst);
                async move {
                    (
                        status,
                        [("cf-mitigated", "challenge"), ("retry-after", wait)],
                        "wait",
                    )
                }
            }));
        let address = serve(site).await;
        let reader =
            PageReader::new(&Default::default(), &[("example.com".into(), address)]).unwrap();
        let base = format!("http://example.com:{}", address.port());
        let start = std::time::Instant::now();
        let first = reader
            .read(&format!("{base}/first"), 100)
            .await
            .unwrap_err();
        assert_eq!(rustxng::fetch::classify_fetch_error(&first), "challenge");
        let later = reader.read(&format!("{base}/next"), 100).await.unwrap_err();
        if wait == "1" {
            assert_eq!(rustxng::fetch::classify_fetch_error(&later), "challenge");
            assert!(start.elapsed() >= std::time::Duration::from_secs(1));
            assert_eq!(hits.load(Ordering::SeqCst), 2);
        } else {
            assert_eq!(hits.load(Ordering::SeqCst), 1, "{status}");
            assert!(later.contains("retry after"), "{later}");
        }
    }
}

#[tokio::test]
async fn unreachable_robots_defers_page_until_policy_can_be_checked() {
    let hits = Arc::new(AtomicUsize::new(0));
    let page_hits = hits.clone();
    let site = Router::new()
        .route(
            "/robots.txt",
            get(|| async {
                Body::from_stream(futures::stream::once(async {
                    Err::<axum::body::Bytes, _>(std::io::Error::from(
                        std::io::ErrorKind::ConnectionReset,
                    ))
                }))
            }),
        )
        .route(
            "/page",
            get(move || {
                page_hits.fetch_add(1, Ordering::Relaxed);
                async { "page content" }
            }),
        );
    let address = serve(site).await;
    let page = format!("http://example.com:{}/page", address.port());
    let app = app(&[("example.com".into(), address)]);
    for route in ["/crawl", "/scrape"] {
        let (status, result) = get_response(app.clone(), route, &page).await;
        assert_eq!(hits.load(Ordering::Relaxed), 0, "{route}: {status}");
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{route}: {result}");
        assert!(result["error"].as_str().unwrap().contains("robots.txt"));
    }
}

async fn post_response(app: &Router, uri: &str, data: Value) -> (StatusCode, Value) {
    let request = Request::post(uri)
        .header(header::AUTHORIZATION, "Bearer mock-agent")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(data.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn post(app: &Router, uri: &str, data: Value) -> Value {
    let (status, value) = post_response(app, uri, data).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {value}");
    value
}

async fn run_job(app: &Router, tool: &str, args: Value) -> Value {
    let job = post(app, &format!("/api/v1/tools/{tool}"), args).await;
    for _ in 0..200 {
        let status = post(
            app,
            "/api/v1/tools/get_job_status",
            json!({"job_id":job["job_id"]}),
        )
        .await;
        if status["status"] != "running" && status["status"] != "queued" {
            return status;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("job did not finish: {job}");
}

#[test]
fn crawl_site_respects_snippet_changes_and_withdrawal_in_local_search() {
    isolated_jobs("robots_job_worker");
}

#[test]
fn robots_matrix_across_direct_rest_rendering_and_indexed_jobs() {
    isolated_jobs("robots_matrix_worker");
}

fn isolated_jobs(worker: &str) {
    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env("XYZ_ALLOW_FETCH", "1")
        .env("XYZ_ALLOW_INDEX", "1")
        .env("XYZ_TOOLS", "full")
        .env("XYZ_JOB_DIR", dir.path())
        .env("XYZ_TEST_ROBOTS", "1")
        .env_remove("XYZ_EMBED_MODEL")
        .env_remove("XYZ_QDRANT_URL")
        .args(["--ignored", "--nocapture", "--exact", worker])
        .output()
        .unwrap();
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "uses a private job directory in the parent test"]
async fn robots_job_worker() {
    assert!(std::env::var_os("XYZ_TEST_ROBOTS").is_some());
    let root = std::path::PathBuf::from(std::env::var("XYZ_JOB_DIR").unwrap());
    let index = root.join("index");
    let index = index.to_str().unwrap();
    let version = Arc::new(AtomicUsize::new(0));
    let current = version.clone();
    let hits = Arc::new(AtomicUsize::new(0));
    let child_hits = hits.clone();
    let site = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route("/page", get(move || {
            let stage = current.load(Ordering::SeqCst);
            async move {
                use axum::response::IntoResponse;
                if stage == 4 {
                    return axum::response::Redirect::temporary("/withdrawn").into_response();
                }
                let tag = ["all", "nosnippet", "none", "all"][stage];
                ([("x-robots-tag", tag)], axum::response::Html(
                  "<meta name=robots content=nofollow><title>Guide</title><article>documentkeyword is searchable.<a href='/child'>Next</a></article>")).into_response()
            }
        }))
        .route("/withdrawn", get(|| async {
            axum::response::Html("<meta name=robots content=none><p>documentkeyword</p>")
        }))
        .route("/child", get(move || {
            child_hits.fetch_add(1, Ordering::SeqCst);
            async { "child content" }
        }));
    let address = serve(site).await;
    let overrides = [("example.com".into(), address)];
    let page = format!("http://example.com:{}/page", address.port());
    let folder = root.join("themes/guide");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("theme.json"),
        json!({
            "name":"guide","keywords":["documentkeyword"],"seeds":[page],
            "max_pages":2,"max_depth":1,"per_host":2,
        })
        .to_string(),
    )
    .unwrap();
    let running = indexed_app(&overrides, index);
    for stage in 0..5 {
        version.store(stage, Ordering::SeqCst);
        let status = run_job(
            &running,
            "crawl_site",
            json!({"url":page, "max_depth":1, "index":true}),
        )
        .await;
        assert_eq!(status["status"], "completed", "{status}");
        assert_eq!(status["processed"], 1);
        assert_eq!(status["indexed"], usize::from(!matches!(stage, 2 | 4)));
        let result = post(
            &indexed_app(&overrides, index),
            "/v2/search",
            json!({"query":"documentkeyword", "mode":"local"}),
        )
        .await;
        let web = &result["data"]["web"];
        let live = post(
            &running,
            "/v2/search",
            json!({"query":"documentkeyword", "mode":"local"}),
        )
        .await;
        assert_eq!(live["data"]["web"], *web, "live search at stage {stage}");
        if matches!(stage, 2 | 4) {
            assert_eq!(*web, json!([]));
        } else {
            assert_eq!(web[0]["url"], page, "{result}");
            if matches!(stage, 0 | 3) {
                assert!(
                    web[0]["description"]
                        .as_str()
                        .unwrap()
                        .contains("documentkeyword")
                );
            } else {
                assert_eq!(web[0]["description"], "");
            }
        }
        let app = indexed_app(&overrides, index);
        let theme = run_job(&app, "crawl_theme", json!({"name":"guide"})).await;
        assert_eq!(theme["processed"], 1, "{theme}");
        assert_eq!(theme["indexed"], status["indexed"]);
        let found = post(
            &app,
            "/api/v1/tools/search_theme",
            json!({
                "name":"guide", "query":"documentkeyword"
            }),
        )
        .await;
        if matches!(stage, 2 | 4) {
            assert_eq!(found["results"], json!([]));
        } else {
            assert_eq!(found["results"][0]["url"], page);
            assert_eq!(found["results"][0]["snippet"], web[0]["description"]);
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        if stage == 0 {
            // Another theme may see a new restriction before the original job.
            let other = root.join("themes/unrelated");
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(
                other.join("theme.json"),
                json!({
                    "name":"unrelated","keywords":["otherkeyword"],"seeds":[page],
                    "max_pages":1,"max_depth":0,"per_host":1,
                })
                .to_string(),
            )
            .unwrap();
            version.store(1, Ordering::SeqCst);
            let fresh = indexed_app(&overrides, index);
            let job = run_job(&fresh, "crawl_theme", json!({"name":"unrelated"})).await;
            assert_eq!(job["indexed"], 0, "{job}");
            let result = post(
                &fresh,
                "/v2/search",
                json!({"query":"documentkeyword", "mode":"local"}),
            )
            .await;
            assert_eq!(result["data"]["web"][0]["url"], page);
            assert_eq!(result["data"]["web"][0]["description"], "");
            let existing = post(
                &fresh,
                "/api/v1/tools/search_theme",
                json!({"name":"guide", "query":"documentkeyword"}),
            )
            .await;
            assert_eq!(existing["results"][0]["snippet"], "");
        }
    }
}

#[tokio::test]
async fn exclusions_apply_before_every_redirect_request() {
    let hits = Arc::new(AtomicUsize::new(0));
    let blocked = hits.clone();
    let site = Router::new()
        .route(
            "/",
            get(|| async { axum::response::Html("<a href='/public'>start</a>") }),
        )
        .route(
            "/public",
            get(|| async { axum::response::Redirect::temporary("/secret") }),
        )
        .route(
            "/secret",
            get(move || {
                blocked.fetch_add(1, Ordering::SeqCst);
                async { axum::response::Redirect::temporary("/allowed") }
            }),
        )
        .route("/allowed", get(|| async { "article" }));
    let address = serve(site).await;
    let app = app(&[("example.com".into(), address)]);
    let seed = format!("http://example.com:{}/", address.port());
    let (status, result) = get_response(app, "/crawl?depth=1&exclude_paths=secret", &seed).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "{result}");
    assert_eq!(result["pages"][1]["status"], "error");
}

#[tokio::test]
async fn nofollow_blocks_refresh_and_map_discovery_without_hiding_the_page() {
    let page =
        "<meta http-equiv=refresh content='0;url=/hidden'><p>Door</p><a href='/hidden'>hidden</a>";
    let hits = Arc::new(AtomicUsize::new(0));
    let hidden = hits.clone();
    let site = Router::new()
        .route(
            "/door",
            get(
                move || async move { ([("x-robots-tag", "nofollow")], axum::response::Html(page)) },
            ),
        )
        .route(
            "/anchor",
            get(|| async {
                axum::response::Html(
                    "<a href='/visible'>yes</a><a href='/hidden' rel='nofollow'>no</a>",
                )
            }),
        )
        .route(
            "/hidden",
            get(move || {
                hidden.fetch_add(1, Ordering::SeqCst);
                async { "hidden page" }
            }),
        );
    let address = serve(site).await;
    let app = app(&[("example.com".into(), address)]);
    let base = format!("http://example.com:{}", address.port());
    let door = format!("{base}/door");
    let (_, scrape) = get_response(app.clone(), "/scrape", &door).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(scrape["url"], door);
    assert_eq!(scrape["robots"], "nofollow");
    let (_, map) = get_response(app.clone(), "/map", &door).await;
    assert_eq!(map["urls"], json!([]));
    let (_, map) = get_response(app, "/map", &format!("{base}/anchor")).await;
    assert_eq!(map["urls"].as_array().unwrap().len(), 1);
    assert_eq!(map["urls"][0]["url"], format!("{base}/visible"));
}

#[tokio::test]
async fn revalidation_retains_nofollow_but_discards_noindex_bodies_and_validators() {
    for (rules, expected, hits) in [
        ("nofollow", "nofollow", vec![false, true]),
        ("none", "noindex,nofollow", vec![false, true, false]),
    ] {
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let site = Router::new().route(
            "/doc",
            get(move |headers: axum::http::HeaderMap| {
                let conditional = headers.contains_key(header::IF_NONE_MATCH);
                let mut log = recorded.lock().unwrap();
                let initial = log.is_empty();
                log.push(conditional);
                async move {
                    if initial {
                        (
                            StatusCode::OK,
                            [("etag", "\"1\""), ("cache-control", "max-age=0")],
                            "article",
                        )
                    } else {
                        let (status, body) = if conditional {
                            (StatusCode::NOT_MODIFIED, "")
                        } else {
                            (StatusCode::OK, "fresh")
                        };
                        (
                            status,
                            [("x-robots-tag", rules), ("cache-control", "max-age=60")],
                            body,
                        )
                    }
                }
            }),
        );
        let address = serve(site).await;
        let app = app(&[("example.com".into(), address)]);
        let url = format!("http://example.com:{}/doc", address.port());
        for (i, label) in [Value::Null, json!(expected), json!(expected)]
            .iter()
            .enumerate()
        {
            let (status, result) = get_response(app.clone(), "/scrape", &url).await;
            assert_eq!(status, StatusCode::OK, "{result}");
            assert_eq!(&result["robots"], label, "{result}");
            let body = if i == 2 && rules == "none" {
                "fresh"
            } else {
                "article"
            };
            assert_eq!(result["markdown"], body, "{result}");
        }
        assert_eq!(*requests.lock().unwrap(), hits);
    }
}

#[tokio::test]
async fn excessive_retry_after_defers_the_host_without_a_shortened_retry() {
    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let hits = Arc::new(AtomicUsize::new(0));
        let records = hits.clone();
        let site = Router::new()
            .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /" }))
            .fallback(get(move || {
                records.fetch_add(1, Ordering::SeqCst);
                async move { (status, [(header::RETRY_AFTER, "3600")], "wait") }
            }));
        let address = serve(site).await;
        let app = app(&[("example.com".into(), address)]);
        for path in ["first", "next"] {
            let url = format!("http://example.com:{}/{path}", address.port());
            let (code, result) = get_response(app.clone(), "/scrape", &url).await;
            assert_eq!(code, StatusCode::BAD_GATEWAY, "{result}");
            assert_eq!(hits.load(Ordering::SeqCst), 1, "{status} {path}: {result}");
            assert!(result["error"].as_str().unwrap().contains("retry after"));
        }
    }
}

#[tokio::test]
async fn crawl_delay_applies_to_redirects_and_to_the_single_allowed_retry() {
    use std::time::{Duration, Instant};
    let hits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let records = hits.clone();
    let site = Router::new()
        .route(
            "/robots.txt",
            get(|| async { "User-agent: *\nCrawl-delay: 0.15" }),
        )
        .fallback(get(move |uri: axum::http::Uri| {
            let mut log = records.lock().unwrap();
            log.push((uri.path().to_owned(), Instant::now()));
            async move {
                if uri.path() == "/start" {
                    (StatusCode::FOUND, [(header::LOCATION, "/limited")], "")
                } else {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(header::RETRY_AFTER, "0")],
                        "slow",
                    )
                }
            }
        }));
    let address = serve(site).await;
    let app = app(&[("example.com".into(), address)]);
    let page = format!("http://example.com:{}/start", address.port());
    let (status, _) = get_response(app, "/scrape", &page).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let log = hits.lock().unwrap();
    let paths: Vec<_> = log.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, ["/start", "/limited", "/limited"]);
    let gaps: Vec<_> = log.windows(2).map(|pair| pair[1].1 - pair[0].1).collect();
    eprintln!("example.com: {paths:?} gaps {gaps:?}");
    assert!(gaps.iter().all(|gap| *gap >= Duration::from_millis(140)));
}

#[tokio::test]
async fn a_changed_robots_file_blocks_cached_pages_and_redirects() {
    for path in ["/article", "/start"] {
        let deny = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let switched = deny.clone();
        let hits = Arc::new(AtomicUsize::new(0));
        let calls = hits.clone();
        let site = Router::new()
            .route(
                "/robots.txt",
                get(move || {
                    let body = if switched.load(Ordering::SeqCst) {
                        "User-agent: *\nDisallow: /article"
                    } else {
                        "User-agent: *\nAllow: /"
                    };
                    async move { ([(header::CACHE_CONTROL, "no-store")], body) }
                }),
            )
            .route(
                "/start",
                get(|| async { axum::response::Redirect::temporary("/article") }),
            )
            .route(
                "/article",
                get(move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { "article content" }
                }),
            );
        let address = serve(site).await;
        let url = format!("http://example.com:{}{path}", address.port());
        let reader =
            PageReader::new(&Default::default(), &[("example.com".into(), address)]).unwrap();
        assert_eq!(
            &*reader.read(&url, 100).await.unwrap().text,
            "article content"
        );
        deny.store(true, Ordering::SeqCst);
        assert!(
            reader
                .read(&url, 100)
                .await
                .unwrap_err()
                .contains("robots.txt")
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}

fn mock_renderer() -> Vec<String> {
    vec![
        "python3".into(),
        "-c".into(),
        r#"
import base64, json, sys, urllib.parse
page = json.loads(input())
path = urllib.parse.urlparse(page['url']).path
if path != '/document':
    target = urllib.parse.urljoin(page['url'], path[1:] + '.js')
    print(json.dumps(dict(type='fetch', id=1, url=target, method='GET')), flush=True)
    assert json.loads(input())['status'] == 200
markup = b'<meta name="robots" content="nofollow"><main>Rendered text</main>'
print(json.dumps(dict(type='html', body=base64.b64encode(markup).decode(),
                      xRobotsTag=['unrelated-bot: none', 'nosnippet'])))
"#
        .into(),
    ]
}

#[tokio::test]
async fn rendering_cannot_discard_static_meta_or_navigation_response_directives() {
    let site = Router::new().route(
        "/document",
        get(|| async { axum::response::Html("<meta name=robots content=noindex><p>Original</p>") }),
    );
    let address = serve(site).await;
    let app = configured_app(&[("example.com".into(), address)], "", mock_renderer());
    let url = format!("http://example.com:{}/document", address.port());
    let (status, result) = get_response(app, "/scrape", &url).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert!(
        result["markdown"]
            .as_str()
            .unwrap()
            .contains("Rendered text")
    );
    assert_eq!(result["robots"], "noindex,nofollow,nosnippet");
}

#[tokio::test]
async fn rendering_stops_before_disallowed_resources_redirects_and_excluded_paths() {
    let hits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = hits.clone();
    let site = Router::new()
        .route(
            "/robots.txt",
            get(|| async { "User-agent: *\nDisallow: /blocked.js" }),
        )
        .route(
            "/jump.js",
            get(|| async { axum::response::Redirect::temporary("/blocked.js") }),
        )
        .fallback(get(move |uri: axum::http::Uri| {
            let path = uri.path().to_owned();
            if path.ends_with(".js") {
                observed.lock().unwrap().push(path);
            }
            async { axum::response::Html("<p>Static</p>") }
        }));
    let address = serve(site).await;
    let app = configured_app(&[("example.com".into(), address)], "", mock_renderer());
    for path in ["allowed", "blocked", "jump", "excluded"] {
        let url = format!("http://example.com:{}/{path}", address.port());
        let (status, result) =
            get_response(app.clone(), "/crawl?exclude_paths=excluded%5C.js", &url).await;
        assert_eq!(*hits.lock().unwrap(), ["/allowed.js"], "{path}");
        assert_eq!(
            status,
            if path == "allowed" {
                StatusCode::OK
            } else {
                StatusCode::BAD_GATEWAY
            },
            "{result}"
        );
    }
}

#[tokio::test]
async fn a_single_page_crawl_checks_uncacheable_rules_only_once() {
    let count = Arc::new(AtomicUsize::new(0));
    let policies = count.clone();
    let site = Router::new()
        .route(
            "/robots.txt",
            get(move || {
                policies.fetch_add(1, Ordering::Relaxed);
                async { ([("cache-control", "no-store")], "User-agent: *\nAllow: /") }
            }),
        )
        .route("/page", get(|| async { "Read this page." }));
    let address = serve(site).await;
    let app = app(&[("example.com".into(), address)]);
    let url = format!("http://example.com:{}/page", address.port());
    let (status, body) = get_response(app, "/crawl?depth=0", &url).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[tokio::test]
#[ignore = "uses a private job directory in the parent test"]
async fn robots_matrix_worker() {
    use axum::response::{Html, IntoResponse, Redirect};
    assert!(std::env::var_os("XYZ_TEST_ROBOTS").is_some());
    let root = std::path::PathBuf::from(std::env::var("XYZ_JOB_DIR").unwrap());
    for (case, (status, rules, allowed)) in [
        (
            200,
            "User-agent: *\nDisallow: /doc\nAllow: /document$",
            true,
        ),
        (200, "User-agent: *\nDisallow: /doc", false),
        (404, "", true),
        (0, "", false),
        (429, "", false),
        (500, "", false),
        (503, "", false),
    ]
    .into_iter()
    .enumerate()
    {
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = requests.clone();
        let site = Router::new().fallback(get(move |uri: axum::http::Uri| {
            log.lock().unwrap().push(uri.path().to_owned());
            async move {
                match uri.path() {
                    "/robots.txt" if status == 0 => {
                        Body::from_stream(futures::stream::once(async {
                            Err::<axum::body::Bytes, _>(std::io::Error::from(
                                std::io::ErrorKind::ConnectionReset,
                            ))
                        }))
                        .into_response()
                    }
                    "/robots.txt" => (StatusCode::from_u16(status).unwrap(), rules).into_response(),
                    "/start" => Redirect::temporary("/document").into_response(),
                    "/document" => {
                        Html("<title>Guide</title><p>documentkeyword</p>").into_response()
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }));
        let address = serve(site).await;
        let host = format!("case{case}.example");
        let url = format!("http://{host}:{}/start", address.port());
        let overrides = [(host.clone(), address)];
        let index = root.join(format!("index{case}"));
        let index = index.to_str().unwrap();
        let client = indexed_app(&overrides, index);
        let read = PageReader::new(&Settings::defaults().outgoing, &overrides).unwrap();
        assert_eq!(read.read(&url, 1000).await.is_ok(), allowed);
        for route in ["/scrape", "/crawl?depth=0"] {
            let (code, result) = get_response(client.clone(), route, &url).await;
            assert_eq!(code.is_success(), allowed, "{route} {status}: {result}");
        }
        for route in ["/v2/scrape", "/api/v1/tools/scrape_page"] {
            let (code, result) = post_response(&client, route, json!({"url":url})).await;
            assert_eq!(code.is_success(), allowed, "{route} {status}: {result}");
        }
        let rendered = configured_app(&overrides, index, mock_renderer());
        let (code, result) = get_response(rendered, "/scrape", &url).await;
        assert_eq!(code.is_success(), allowed, "{status}: {result}");
        if allowed {
            assert!(
                result["markdown"]
                    .as_str()
                    .unwrap()
                    .contains("Rendered text")
            );
        }
        let name = format!("guide{case}");
        let folder = root.join("themes").join(&name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("theme.json"),
            json!({
                "name":name,"keywords":["documentkeyword"],"seeds":[url],
                "max_pages":1,"max_depth":0,"per_host":1
            })
            .to_string(),
        )
        .unwrap();
        for (tool, args) in [
            ("crawl_site", json!({"url":url,"index":true,"max_depth":0})),
            ("crawl_theme", json!({"name":name})),
        ] {
            let report = run_job(&client, tool, args).await;
            assert_eq!(report["processed"], 1, "{tool} {status}: {report}");
            assert_eq!(
                report["indexed"],
                usize::from(allowed),
                "{tool} {status}: {report}"
            );
            assert_eq!(
                report["errors"],
                usize::from(!allowed),
                "{tool} {status}: {report}"
            );
        }
        let seen = requests.lock().unwrap();
        let count = |path| seen.iter().filter(|p| *p == path).count();
        eprintln!(
            "{host} robots={status} allowed={allowed} checks={} redirects={} pages={}",
            count("/robots.txt"),
            count("/start"),
            count("/document")
        );
        assert_eq!(count("/document"), if allowed { 8 } else { 0 }, "{seen:?}");
        if !matches!(status, 200 | 404) {
            assert_eq!(count("/start"), 0, "{seen:?}");
        }
    }
}

#[tokio::test]
async fn bundled_bridge_rechecks_a_changed_policy_before_capture() {
    let policies = Arc::new(AtomicUsize::new(0));
    let checks = policies.clone();
    let captures = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = captures.clone();
    let site = Router::new()
        .route(
            "/robots.txt",
            get(move || {
                let rules = if checks.fetch_add(1, Ordering::SeqCst) == 0 {
                    "User-agent: *\nAllow: /"
                } else {
                    "User-agent: *\nDisallow: /changed"
                };
                async move { ([("cache-control", "no-store")], rules) }
            }),
        )
        .route(
            "/session/scrape",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let url = body["url"].clone();
                recorded.lock().unwrap().push(body);
                async move {
                    axum::Json(json!({
                        "url":url, "html":"<main>Captured</main>", "statusCode":200,
                        "xRobotsTag":["other: none", "nosnippet"]
                    }))
                }
            }),
        )
        .fallback(get(|| async {
            axum::response::Html("<script></script><main>Loading</main>")
        }));
    let address = serve(site).await;
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .env("XYZ_RENDER", "auto")
        .env("XYZ_RENDER_PREFIXES", "")
        .env("XYZ_RENDER_URL", format!("http://{address}"))
        .env("XYZ_TEST_BRIDGE", address.to_string())
        .args(["--ignored", "--exact", "robots_bridge_worker"])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(policies.load(Ordering::SeqCst), 4);
    let seen = captures.lock().unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(
        seen[0]["url"],
        format!("http://example.com:{}/safe", address.port())
    );
    assert_eq!(
        seen[0]["robotsPolicy"]["rules"],
        json!([{"allow":false, "pattern":"/changed"}])
    );
}

#[tokio::test]
#[ignore = "runs with a private capture URL in the parent test"]
async fn robots_bridge_worker() {
    let address: std::net::SocketAddr = std::env::var("XYZ_TEST_BRIDGE").unwrap().parse().unwrap();
    assert!(address.ip().is_loopback());
    let app = configured_app(
        &[("example.com".into(), address)],
        "",
        vec![
            "python3".into(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/deploy/render.py").into(),
        ],
    );
    let base = format!("http://example.com:{}", address.port());
    let (status, error) = get_response(app.clone(), "/scrape", &format!("{base}/changed")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{error}");
    assert!(error["error"].as_str().unwrap().contains("robots.txt"));
    let (status, page) = get_response(app, "/scrape", &format!("{base}/safe")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["markdown"], "Captured");
    assert_eq!(page["robots"], "nosnippet");
}
