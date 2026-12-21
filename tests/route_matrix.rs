// SPDX-License-Identifier: AGPL-3.0-or-later
//! Use one bilingual site over all surfaces. Origin pinning exists only in this test.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    response::Html,
    routing::get,
};
use http_body_util::BodyExt;
use rmcp::{RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService};
use rustxng::{
    aggregator::Searcher,
    fetch::PageReader,
    localindex::{LocalIndex, Page},
    mcp::McpServer,
    settings::{SearchMode, Settings},
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::{
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};
use tower::ServiceExt as TowerServiceExt;

const CASES: [(&str, &str, &str); 2] = [
    ("ja", "天文台", "Atlas の観測時間は 30 分です。"),
    ("en", "Observatory", "Atlas observes for 30 minutes."),
];

#[test]
fn same_documents_over_rest_and_one_mcp_connection() {
    run("current", 1);
}

/// Copy the unchanged driver into both checkouts to compare common operations.
/// Historical versions lack the evidence format, so use the common routes only.
#[test]
#[ignore = "manual paired benchmark for the pre-integration checkout"]
fn compare_common_routes() {
    run("common", 30);
}

#[test]
#[ignore = "manual benchmark with provenance enabled"]
fn compare_all_routes() {
    run("current", 30);
}

fn run(mode: &str, repetitions: usize) {
    let root = tempfile::tempdir().unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("XYZ_MATRIX", mode)
        .env("XYZ_MATRIX_COUNT", repetitions.to_string())
        .env("XYZ_JOB_DIR", root.path())
        .env("XYZ_TOOLS", "full")
        .env("XYZ_ALLOW_FETCH", "1")
        .args(["--ignored", "--exact", "route_matrix_worker", "--nocapture"])
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&result.stdout));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

async fn rest(app: &Router, path: &str, params: Value) -> Value {
    let req = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, "Bearer fixture")
        .body(Body::from(params.to_string()))
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let value: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status, StatusCode::OK, "{path} {value}");
    value
}

async fn tool(client: &RunningService<RoleClient, ()>, name: &'static str, params: Value) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name).with_arguments(params.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    result.structured_content.unwrap()
}

#[tokio::test]
#[ignore = "internal child with isolated environment"]
async fn route_matrix_worker() {
    let Ok(mode) = std::env::var("XYZ_MATRIX") else {
        return;
    };
    let repetitions: usize = std::env::var("XYZ_MATRIX_COUNT").unwrap().parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let index = LocalIndex::open_for_write(dir.path()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://example.com:{}", addr.port());
    let pages = Arc::new(AtomicUsize::new(0));
    let policies = Arc::new(AtomicUsize::new(0));
    let controls = policies.clone();
    let mut site = Router::new().route(
        "/robots.txt",
        get(move || {
            controls.fetch_add(1, Ordering::SeqCst);
            async { "User-agent: *\nAllow: /\n" }
        }),
    );
    for (lang, title, text) in CASES {
        let path = format!("/{lang}");
        let html = format!(
            "<html lang='{lang}'><title>{title}</title><body><article><h1>{title}</h1><p>{text}</p><div hidden>HIDDEN_MARKER</div><p>End.</p></article></body></html>"
        );
        let hits = pages.clone();
        site = site.route(
            &path,
            get(move || {
                hits.fetch_add(1, Ordering::SeqCst);
                let html = html.clone();
                async move { ([(header::CACHE_CONTROL, "no-store")], Html(html)) }
            }),
        );
        index
            .add(&Page {
                url: &format!("{origin}{path}"),
                title,
                body: text,
                lang,
                snippet: "",
            })
            .unwrap();
    }
    index.commit().unwrap();
    drop(index);
    let task = tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });
    let mut settings = Settings::defaults();
    settings.engines.clear();
    settings.search.local_index_path = dir.path().display().to_string();
    settings.search.wikipedia_index_path.clear();
    settings.search.mode = Some(SearchMode::LocalOnly);
    settings.mcp.auth_token = "fixture".into();
    settings.server.secret_key = "test".into();
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader =
        PageReader::new(&searcher.settings.outgoing, &[("example.com".into(), addr)]).unwrap();
    let state = AppState::new(searcher);
    let server = McpServer::new(state.searcher.clone()).unwrap();
    let app = router(state);
    let (tx, rx) = tokio::io::duplex(131072);
    tokio::spawn(async move { server.serve(tx).await.unwrap().waiting().await.unwrap() });
    let client = ().serve(rx).await.unwrap();
    let mut expected = std::collections::BTreeMap::new();
    for n in 0..=repetitions {
        let mut routes = vec!["v2", "rest", "mcp"];
        if mode == "current" {
            routes.extend([
                "rest_evidence",
                "mcp_evidence",
                "rest_compare",
                "mcp_compare",
                "rest_verify",
                "mcp_verify",
            ]);
        }
        if n % 2 == 1 {
            routes.reverse();
        }
        for route in routes {
            let before = pages.load(Ordering::SeqCst);
            let policies_before = policies.load(Ordering::SeqCst);
            let mut args = json!({"mode":"local","query":"Atlas","limit":2});
            let comparison = route.ends_with("compare") || route.ends_with("verify");
            let evidence = route.ends_with("evidence") || comparison;
            if evidence {
                args["format"] = json!("evidence");
            }
            let start = Instant::now();
            let mut results = vec![];
            if route == "v2" {
                for (lang, _, _) in CASES {
                    let url = format!("{origin}/{lang}");
                    let result = rest(
                        &app,
                        "/v2/scrape",
                        json!({"url":url,"formats":["markdown"]}),
                    )
                    .await;
                    let mut row = result["data"].clone();
                    row["url"] = json!(url);
                    results.push(row);
                }
            } else if comparison {
                let method = if route.ends_with("compare") {
                    "search_and_compare"
                } else {
                    "search_and_verify"
                };
                let params = json!({"question":"Atlas","max_queries":1,"max_sources":2});
                let reply = if route.starts_with("rest") {
                    rest(&app, &format!("/api/v1/tools/{method}"), params).await
                } else {
                    tool(&client, method, params).await
                };
                assert_eq!(reply["search_network"], false);
                assert_eq!(reply["model_status"], "not_requested");
                assert_eq!(reply["items"][0]["assessment"], "undetermined");
                assert_eq!(reply["unresolved"], json!([1]));
                assert_eq!(reply["source_attempts"], 2);
                assert_eq!(reply["query_attempts"], 1);
                assert!(!reply.to_string().contains("HIDDEN_MARKER"));
                for source in reply["sources"].as_array().unwrap() {
                    let mut row = source.clone();
                    row["excerpt"] = source["blocks"][0]["excerpt"].clone();
                    row["evidence_id"] = source["blocks"][0]["evidence_id"].clone();
                    results.push(row);
                }
            } else {
                let result = if route.starts_with("rest") {
                    rest(&app, "/api/v1/tools/search_and_read", args).await
                } else {
                    tool(&client, "search_and_read", args).await
                };
                assert_eq!(result["fallback_used"], false);
                if evidence {
                    assert_eq!(result["search_network"], false);
                }
                results = result["data"].as_array().unwrap().clone();
            }
            let us = start.elapsed().as_micros();
            let gets = pages.load(Ordering::SeqCst) - before;
            assert_eq!(gets, 2, "{route}: {results:?}");
            assert_eq!(results.len(), 2);
            for (lang, title, text) in CASES {
                let url = format!("{origin}/{lang}");
                let row = results.iter().find(|r| r["url"] == url).unwrap();
                assert!(!row.to_string().contains("HIDDEN_MARKER"));
                if evidence {
                    assert_eq!(row["status"], "verified", "{row}");
                    assert_eq!(row["language"], lang);
                    assert_eq!(row["evidence_id"].is_string(), route.starts_with("mcp"));
                    assert_eq!(row["source_url"], url);
                    assert_eq!(row["excerpt"]["text"], text);
                    assert_eq!(row["excerpt"]["headings"], json!([title]));
                    assert_eq!(row["fetch_network"], true);
                    if route == "mcp_evidence" && n == repetitions {
                        let reply = tool(
                            &client,
                            "get_evidence",
                            json!({"evidence_id":row["evidence_id"]}),
                        )
                        .await;
                        assert_eq!(reply["data"][0]["excerpt"], row["excerpt"]);
                    }
                } else {
                    let md = row["markdown"].as_str().unwrap();
                    assert!(md.contains(title) && md.contains(text), "{row}");
                    assert_eq!(expected.entry(lang).or_insert_with(|| md.to_owned()), md);
                }
            }
            if n > 0 {
                let robots = policies.load(Ordering::SeqCst) - policies_before;
                println!("matrix {route} {n} {us} {gets} {robots}");
            }
        }
    }
    let current = mode == "current";
    assert_eq!(
        pages.load(Ordering::SeqCst),
        if current {
            18 * (repetitions + 1) + 2
        } else {
            6 * (repetitions + 1)
        }
    );
    // One policy per isolated REST invocation, shared across the two
    // sources in a workflow. One further policy covers the MCP session.
    let rest_calls = if current { 6 } else { 3 };
    assert_eq!(
        policies.load(Ordering::SeqCst),
        1 + rest_calls * (repetitions + 1)
    );
    client.cancel().await.unwrap();
    task.abort();
}
