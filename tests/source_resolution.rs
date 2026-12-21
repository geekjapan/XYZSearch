// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real authenticated tool requests against a pinned test origin.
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
}
