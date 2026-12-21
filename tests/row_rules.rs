// SPDX-License-Identifier: AGPL-3.0-or-later
//! Full authenticated MCP tool path with the optional local Python worker.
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
    settings::{AgentAccess, Settings},
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;

async fn call(app: &Router, owner: &str, args: &Value, expected: StatusCode) -> Value {
    let request = Request::post("/api/v1/tools/extract_rows")
        .header(header::AUTHORIZATION, format!("Bearer {owner}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(args.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), expected);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let data: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(data.get("model").is_none());
    data
}

#[tokio::test]
#[ignore = "requires the optional Python worker listening on loopback port 8090"]
async fn row_rules() {
    let Some(directory) = std::env::var_os("XYZ_TEST_ROW_RULES") else {
        let root = tempfile::tempdir().unwrap();
        let status = tokio::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("XYZ_JOB_DIR", root.path())
            .env("XYZ_TEST_ROW_RULES", root.path())
            .env("XYZ_ALLOW_FETCH", "1")
            .env("XYZ_ALLOW_INDEX", "1")
            .env("XYZ_TOOLS", "full")
            .env("XYZ_EXTRACTOR_URL", "http://127.0.0.1:8090")
            .args(["--ignored", "--exact", "row_rules", "--nocapture"])
            .status()
            .await
            .unwrap();
        assert!(status.success());
        return;
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let root = format!("http://origin.example:{}", addr.port());
    let base = format!("http://store.example:{}", addr.port());
    let final_url = format!("{base}/initial");
    let destination = final_url.clone();
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let source = "<li data-sku='public-product' data-token='secret-token'><input value='private-input'><a href='/item'>Tea</a><b itemprop='price' class='price'>¥190</b></li>";
    let changed = "<li data-sku='public-product'><a href='/item'>Tea</a><div><b itemprop='price'>¥240</b></div></li>";
    let pages = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route(
            "/start",
            get(move || async move { Redirect::temporary(&destination) }),
        )
        .route("/initial", get(move || async move { Html(source) }))
        .route(
            "/private",
            get(move || async move { ([("x-robots-tag", "noindex")], Html(source)) }),
        )
        .route(
            "/meta",
            get(move || async move { Html(format!("<meta name=robots content=noindex>{source}")) }),
        )
        .route("/changed", get(move || async move { Html(changed) }))
        .layer(axum::middleware::from_fn(
            move |req: Request<Body>, next: axum::middleware::Next| {
                if req.uri().path() != "/robots.txt" {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                async move { next.run(req).await }
            },
        ));
    let service = tokio::spawn(async move { axum::serve(listener, pages).await.unwrap() });
    let mut settings = Settings::defaults();
    settings.engines.clear();
    settings.search.local_index_path.clear();
    settings.search.wikipedia_index_path.clear();
    settings.search.embedding_url.clear();
    settings.server.secret_key = "fixture".into();
    for (owner, fetch, index) in [
        ("first", true, true),
        ("second", true, true),
        ("reader", true, false),
        ("limited", false, true),
    ] {
        settings.mcp.agents.push(AgentAccess {
            name: owner.into(),
            token: owner.into(),
            tools: vec!["extract_rows".into()],
            fetch,
            index,
            ..Default::default()
        });
    }
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[
            ("origin.example".into(), addr),
            ("store.example".into(), addr),
        ],
    )
    .unwrap();
    let app = router(AppState::new(searcher));
    let mut args = json!({
        "url":format!("{root}/start"),"syntax":"css","selector":"li",
        "fields":{"price":".price","link":"a"},"attributes":{"link":"href"},"generate":true,
        "schema":{"properties":{"price":{"type":"string"}}},
        "rule":{"action":"save","id":"catalog","version":1,"ttl_seconds":60}
    });
    let ok = StatusCode::OK;
    let denied = StatusCode::UNPROCESSABLE_ENTITY;
    for owner in ["reader", "limited"] {
        call(&app, owner, &args, denied).await;
    }
    let mut credentialed = args.clone();
    credentialed["url"] = json!(format!("{base}/initial?token=fixture"));
    call(&app, "first", &credentialed, denied).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let legacy = json!({
        "url":final_url,"syntax":"xpath","selector":"//li","fields":{"price":".//b"},
        "schema":{"properties":{"price":{"type":"string"}}}
    });
    let plain = call(&app, "reader", &legacy, ok).await;
    assert_eq!(
        plain["rows"][0],
        json!({"values":{"price":"¥190"},"position":1,"valid":true})
    );
    assert!(plain.get("rule").is_none());
    assert!(!std::path::Path::new(&directory).join("row-rules").exists());
    let baseline = hits.load(Ordering::SeqCst);
    let answer = call(&app, "first", &args, ok).await;
    assert_eq!(answer["source_url"], final_url);
    assert_eq!(
        answer["rows"][0]["values"],
        json!({"price":"¥190","link":"/item"})
    );
    assert!(answer["rows"][0]["selectors"]["row"]["css"].is_string());
    assert!(answer["rule"]["expires_at_ms"].is_number());
    assert_eq!(hits.load(Ordering::SeqCst), baseline + 2);
    let folder = std::path::PathBuf::from(directory).join("row-rules");
    let files: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
        .collect();
    assert_eq!(files.len(), 1);
    let stored = std::fs::read_to_string(files[0].path()).unwrap();
    for text in [
        "¥190",
        "private-input",
        "public-product",
        "secret-token",
        "price",
        "store.example",
        "catalog",
    ] {
        assert!(!stored.contains(text));
    }
    let mut restricted = args.clone();
    restricted["url"] = json!(format!("{base}/private"));
    restricted["rule"]["version"] = json!(2);
    call(&app, "first", &restricted, denied).await;
    restricted["url"] = json!(format!("{base}/meta"));
    call(&app, "first", &restricted, denied).await;
    args["rule"] = json!({"action":"apply","id":"catalog","version":1});
    args["url"] = json!(format!("{base}/changed"));
    let answer = call(&app, "first", &args, ok).await;
    assert_eq!(answer["rows"][0]["values"]["price"], "¥240");
    assert_eq!(answer["rows"][0]["decisions"]["price"], "relocated");
    call(&app, "second", &args, denied).await;
    for (member, value) in [("version", json!(2)), ("id", json!("foreign"))] {
        let mut wrong = args.clone();
        wrong["rule"][member] = value;
        call(&app, "first", &wrong, denied).await;
    }
    let mut wrong = args.clone();
    wrong["url"] = json!(format!("{root}/changed"));
    call(&app, "first", &wrong, denied).await;
    wrong = args.clone();
    wrong["fields"]["price"] = json!(".other");
    call(&app, "first", &wrong, denied).await;
    restricted["url"] = json!(final_url);
    restricted["rule"]["ttl_seconds"] = json!(1);
    call(&app, "first", &restricted, ok).await;
    tokio::time::sleep(Duration::from_millis(1050)).await;
    wrong = args.clone();
    wrong["rule"]["version"] = json!(2);
    call(&app, "first", &wrong, denied).await;

    let delete = json!({"url":base,"rule":{"action":"delete","id":"catalog","version":1}});
    call(&app, "reader", &delete, denied).await;
    call(&app, "second", &delete, ok).await;
    call(&app, "first", &args, ok).await;
    let before = hits.load(Ordering::SeqCst);
    service.abort();
    for _ in 0..2 {
        call(&app, "first", &delete, ok).await;
    }
    assert_eq!(hits.load(Ordering::SeqCst), before);
    assert!(!files[0].path().exists());
}
