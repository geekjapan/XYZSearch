// SPDX-License-Identifier: AGPL-3.0-or-later
//! One loopback origin and a local stand-in for the bundled capture endpoint.

use axum::{
    Json, Router,
    body::Body,
    http::{Method, Request, StatusCode, Uri, header},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use http_body_util::BodyExt;
use rustxng::{
    aggregator::Searcher,
    fetch::PageReader,
    settings::{PageRendererFallback, Settings},
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::{io::AsyncWriteExt, process::Command};
use tower::ServiceExt;

const TITLE: &str = "Rust ownership 所有権";
const LEAD: &str = "Each value has one owner.";
const ARTICLE: &str = "Each value has one owner. 所有者がスコープを抜けると値は破棄されます。 Rust drops the value at the end of its scope.";
const REQUIRED: &str = "所有者がスコープを抜けると値は破棄されます。";
const MATRIX: &[(&str, &str)] = &[
    ("article", "html"),
    ("markdown", "markdown"),
    ("next", "next_js"),
    ("nuxt", "nuxt"),
    ("svelte", "svelte_kit"),
    ("schema", "json_ld"),
    ("product", "html"),
    ("dynamic", "browser"),
    ("malformed", "browser"),
    ("login", "login_required"),
];

fn fixture(name: &str) -> (&'static str, String) {
    let mime = "text/html; charset=utf-8";
    let article = json!({"url":format!("/{name}"), "title":TITLE, "body":ARTICLE,
        "visibility":"public", "status":"published", "settings":"privatecanary"});
    let shell = |state: String| {
        format!(
            "<main><h1>{TITLE}</h1><p>{LEAD}</p></main>{state}\
         <script>document.querySelector('p').textContent = {};</script>",
            json!(ARTICLE)
        )
    };
    let html = match name {
        "article" => format!("<article><h1>{TITLE}</h1><p>{ARTICLE}</p></article><script></script>"),
        "markdown" => return ("text/markdown; charset=utf-8", format!("# {TITLE}\n\n{ARTICLE}\n\n```rust\nfn borrow<T>() {{}}\n```")),
        "next" => shell(format!(r#"<script id="__NEXT_DATA__" type="application/json">{}</script>"#,
            json!({"props":{"pageProps":{"article":article,"viewer":{"name":"privatecanary"}}}}))),
        "nuxt" => shell(format!(r#"<script id="__NUXT_DATA__" type="application/json">{}</script>"#,
            json!([{"data":1},{"article":2}, {"url":3,"title":4,"body":5,"visibility":6,"status":7},"/nuxt",TITLE,ARTICLE,"public","published","privatecanary"]))),
        "svelte" => shell(format!(r#"<script type="application/json" data-sveltekit-fetched data-url="/svelte">{}</script>"#,
            json!({"status":200,"body":json!({"article":article}).to_string()}))),
        "schema" => shell(format!(r#"<script type="application/ld+json">{}</script>"#,
            json!({"@type":"TechArticle","url":"/schema","headline":TITLE,"articleBody":ARTICLE,
                "isAccessibleForFree":true,"settings":{"theme":"privatecanary"}}))),
        "product" => "<main itemscope itemtype='https://schema.org/Product'><h1>Rust book</h1>\
            <table><tr><th>Product</th><th>Price</th></tr><tr><td>Ownership guide</td><td>¥800</td></tr></table>\
            </main><script></script>".into(),
        "dynamic" => shell(format!("<aside hidden>{}</aside>", "privatecanary".repeat(20))),
        "malformed" => shell(r#"<script id="__NEXT_DATA__" type="application/json">{"props":</script>"#.into()),
        "login" => "<main>ログインしてください。<form><input type='password'></form></main><script></script>".into(),
        _ => panic!("unknown fixture"),
    };
    (mime, html)
}

#[derive(Default)]
struct Counts {
    documents: usize,
    bytes: usize,
    captures: usize,
}

async fn capture(url: &str, name: &str, firefox: bool) -> Value {
    if !firefox {
        let html = if name == "product" {
            fixture(name).1
        } else {
            format!("<article>{ARTICLE}</article>")
        };
        return json!({"url":url, "statusCode":200, "html":html});
    }
    let mut child = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tools/page-renderer/render.cjs"
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let request =
        json!({"url":url, "html":fixture(name).1,"max_bytes":2_000_000}).to_string() + "\n";
    let mut input = child.stdin.take().unwrap();
    input.write_all(request.as_bytes()).await.unwrap();
    let result = child.wait_with_output().await.unwrap();
    let message: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(message["type"], "html");
    let html =
        String::from_utf8(STANDARD.decode(message["body"].as_str().unwrap()).unwrap()).unwrap();
    json!({"url":url,"statusCode":200,"html":html,"layout":message["layout"]})
}

async fn exercise(measure: bool) {
    let firefox = std::env::var_os("XYZ_TEST_JS").is_some();
    let counts = Arc::new(Mutex::new(BTreeMap::<String, Counts>::new()));
    let pages = Arc::clone(&counts);
    let captures = Arc::clone(&counts);
    let site = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route(
            "/session/scrape",
            post(move |Json(args): Json<Value>| {
                let captures = Arc::clone(&captures);
                async move {
                    assert!(args["robotsPolicy"].is_object());
                    let url = args["url"].as_str().unwrap();
                    let name = url.rsplit('/').next().unwrap();
                    captures
                        .lock()
                        .unwrap()
                        .entry(name.to_string())
                        .or_default()
                        .captures += 1;
                    Json(capture(url, name, firefox).await)
                }
            }),
        )
        .fallback(get(move |method: Method, uri: Uri| {
            let name = uri.path().trim_start_matches('/');
            let (mime, body) = fixture(name);
            let mut counts = pages.lock().unwrap();
            let row = counts.entry(name.to_string()).or_default();
            if method == Method::GET {
                row.documents += 1;
                row.bytes += body.len();
            }
            async move {
                (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store"),
                    ],
                    body,
                )
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });
    let repeats = if measure { 6 } else { 1 };
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "auto_worker", "--nocapture"])
        .env("XYZ_RENDER", "auto")
        .env("XYZ_RENDER_PREFIXES", "")
        .env("XYZ_RENDER_URL", format!("http://{addr}"))
        .env("XYZ_TEST_ORIGIN", addr.to_string())
        .env("XYZ_TEST_REPEATS", repeats.to_string())
        .env("XYZ_ALLOW_FETCH", "1")
        .env("XYZ_TOOLS", "full")
        .output()
        .await
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    if measure {
        println!("{stdout}");
    }
    let counts = counts.lock().unwrap();
    for &(name, source) in MATRIX {
        let row = &counts[name];
        println!(
            "fixture={name} requests={} bytes={} captures={}",
            row.documents, row.bytes, row.captures
        );
        assert_eq!(row.documents, repeats, "{name}");
        if !measure {
            assert_eq!(row.captures, usize::from(source == "browser"), "{name}");
        }
    }
}

#[tokio::test]
async fn automatic_render_only_uses_the_browser_for_incomplete_or_unverified_content() {
    exercise(false).await;
}

#[tokio::test]
#[ignore = "local release measurement, set XYZ_TEST_JS=1 to launch Firefox for each capture"]
async fn measure_automatic_render() {
    exercise(true).await;
}

#[tokio::test]
#[ignore = "private environment supplied by exercise"]
async fn auto_worker() {
    let address: std::net::SocketAddr = std::env::var("XYZ_TEST_ORIGIN").unwrap().parse().unwrap();
    assert!(address.ip().is_loopback());
    let repeats: usize = std::env::var("XYZ_TEST_REPEATS").unwrap().parse().unwrap();
    let root = tempfile::tempdir().unwrap();
    let bridge = root.path().join("render.py");
    std::fs::write(&bridge, include_bytes!("../deploy/render.py")).unwrap();
    let mut settings = Settings::defaults();
    settings.engines.clear();
    settings.search.local_index_path.clear();
    settings.search.wikipedia_index_path.clear();
    settings.search.embedding_url.clear();
    settings.mcp.auth_token = "test".into();
    settings.server.secret_key = "test".into();
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[("example.com".into(), address)],
    )
    .unwrap()
    .with_renderer(
        vec!["python3".into(), bridge.to_str().unwrap().into()],
        PageRendererFallback::None,
    );
    let app = router(AppState::new(searcher));
    for &(name, source) in MATRIX {
        let url = format!("http://example.com:{}/{name}", address.port());
        let mut elapsed = Vec::new();
        for _ in 0..repeats {
            let start = Instant::now();
            let req = Request::get(format!(
                "/scrape?url={url}&formats=markdown,raw,records,chunks"
            ))
            .header(header::AUTHORIZATION, "Bearer test")
            .body(Body::empty())
            .unwrap();
            let response = app.clone().oneshot(req).await.unwrap();
            let status = response.status();
            let mut page: Value =
                serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                    .unwrap();
            elapsed.push(start.elapsed().as_micros());
            if name == "login" {
                assert_eq!(status, StatusCode::BAD_GATEWAY);
                assert_eq!(page["error_kind"], source);
                continue;
            }
            assert_eq!(status, StatusCode::OK, "{name}");
            let raw = page["raw"].take();
            let text = page["markdown"].as_str().unwrap();
            let keep = if name == "product" {
                text.contains("Ownership guide") && text.contains("¥800")
            } else {
                text.contains(REQUIRED) && (name != "markdown" || text.contains("fn borrow<T>()"))
            };
            let leaked = page.to_string().contains("privatecanary");
            if repeats == 1 {
                assert_eq!(page["body_source"], source, "{name}");
                assert_eq!(page["url"], url);
                assert!(keep, "{name}");
                assert!(!leaked, "{name}");
                if source != "browser" {
                    assert!(raw == fixture(name).1, "{name}");
                }
                assert_eq!(
                    page["digest"],
                    rustxng::crawl::body_digest(raw.as_str().unwrap().as_bytes())
                );
            } else if elapsed.len() == 1 {
                println!("name={name} retained={keep} secret_leak={leaked}");
            }
        }
        if repeats > 1 {
            elapsed.remove(0);
            elapsed.sort_unstable();
            println!(
                "name={name} p50_us={} p95_us={}",
                elapsed[elapsed.len() / 2],
                elapsed.last().unwrap()
            );
        }
    }
}

// Reuse the identical fixtures for the opt-in timing trial on an isolated host.
#[path = "fixtures/latency.rs"]
mod latency;
