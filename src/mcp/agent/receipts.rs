// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    localindex::{LocalIndex, Page},
    settings::Settings,
};
use axum::{
    Router,
    http::StatusCode,
    response::{Html, IntoResponse},
    routing::get,
};
use std::sync::atomic::{AtomicUsize, Ordering};

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

async fn connect(mut server: McpServer) -> Client {
    server.direct = false;
    server.tool_router = McpServer::profile_router("full").unwrap();
    let (tx, rx) = tokio::io::duplex(131072);
    tokio::spawn(async move { server.serve(tx).await.unwrap().waiting().await.unwrap() });
    ().serve(rx).await.unwrap()
}
async fn send(client: &Client, name: &'static str, args: Value) -> Result<Value, String> {
    let r = client
        .call_tool(
            rmcp::model::CallToolRequestParams::new(name)
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .map_err(|e| e.to_string())?;
    if r.is_error == Some(true) {
        return Err(format!("{:?}", r.content));
    }
    Ok(r.structured_content.unwrap())
}
const JA: &str = "<html lang=ja><article><h1>仕様</h1><p>Atlas には専用の索引があります。</p><h2>例</h2><p>Atlas には専用の索引があります。</p><p>末尾です。</p></article></html>";
const EN: &str = "<html lang=en><article><h1>Instructions</h1><p>The Atlas index is public.</p><p>Follow the rules.</p></article></html>";

#[tokio::test]
async fn evidence_is_scoped_and_detects_new_restricted_and_deleted_documents() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stage = Arc::new(AtomicUsize::new(0));
    let count = Arc::new(AtomicUsize::new(0));
    let step = stage.clone();
    let gets = count.clone();
    let site = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route("/ja", get(|| async { Html(JA) }))
        .route("/fail", get(|| async { StatusCode::NOT_FOUND }))
        .route(
            "/en",
            get(move || {
                gets.fetch_add(1, Ordering::Relaxed);
                let step = step.load(Ordering::Relaxed);
                async move {
                    match step {
                        1 => Html(EN.replace("public", "updated")).into_response(),
                        2 => ([("x-robots-tag", "nosnippet")], Html(EN)).into_response(),
                        3 => StatusCode::GONE.into_response(),
                        _ => Html(EN).into_response(),
                    }
                }
            }),
        );
    tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let db = LocalIndex::open_for_write(dir.path()).unwrap();
    for path in ["en", "ja", "fail"] {
        db.add(&Page {
            url: &format!("http://example.com:{}/{path}", addr.port()),
            title: "Atlas",
            body: "Atlas reference",
            lang: path,
            snippet: "",
        })
        .unwrap();
    }
    db.commit().unwrap();
    drop(db);
    let mut settings = Settings::defaults();
    settings.search.local_index_path = dir.path().to_string_lossy().into_owned();
    settings.engines.clear();
    let searcher = Arc::new(Searcher::new(settings).unwrap());
    let server = || {
        McpServer::with_page_overrides(searcher.clone(), &[("example.com".into(), addr)]).unwrap()
    };
    let client = connect(server()).await;
    let other = connect(server()).await;
    let args = json!({"query":"Atlas","format":"evidence","mode":"local","limit":3});
    let reply = send(&client, "search_and_read", args.clone())
        .await
        .unwrap();
    let rows = reply["data"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{reply}");
    let by_path = |path: &str| {
        rows.iter()
            .find(|v| v["url"].as_str().unwrap().ends_with(path))
            .unwrap()
    };
    let en = by_path("/en");
    let ja = by_path("/ja");
    for item in [en, ja] {
        assert!(item["indexed_at"].is_string(), "{item}");
        assert!(item["retrieved_at"].is_string());
        assert_eq!(item["search_network"], false);
        assert_eq!(item["fetch_network"], true);
        assert!(item["excerpt"]["start_char"].is_number());
        assert_eq!(item["excerpt"]["sha256"].as_str().unwrap().len(), 64);
        assert!(item["excerpt"]["raw_byte_start"].is_null());
    }
    assert_eq!(en["language"], "en");
    assert_eq!(en["excerpt"]["text"], "The Atlas index is public.");
    assert_eq!(en["excerpt"]["headings"], json!(["Instructions"]));
    assert!(
        en["excerpt"]["dom_path"]
            .as_str()
            .is_some_and(|s| s.contains("p:nth-of-type(1)"))
    );
    assert_eq!(ja["language"], "ja");
    assert_eq!(ja["excerpt"]["text"], "Atlas には専用の索引があります。");
    assert!(ja["excerpt"]["dom_path"].is_null());
    assert_eq!(by_path("/fail")["status"], "deleted");
    let id = &en["evidence_id"];
    let follow = json!({"evidence_id":id,"context":1});
    assert!(send(&other, "get_evidence", follow.clone()).await.is_err());
    assert_eq!(count.load(Ordering::Relaxed), 1);
    let again = send(&client, "get_evidence", follow.clone()).await.unwrap();
    assert_eq!(again["data"][0]["excerpt"], en["excerpt"]);
    assert!(again.to_string().contains("Follow the rules."));
    for (n, status) in [(1, "changed"), (2, "restricted"), (3, "deleted")] {
        stage.store(n, Ordering::Relaxed);
        let fresh = send(&client, "get_evidence", follow.clone()).await.unwrap();
        assert_eq!(fresh["data"][0]["status"], status, "{fresh}");
        assert!(!fresh.to_string().contains("Atlas index"));
    }
    assert_eq!(count.load(Ordering::Relaxed), 5);
}
