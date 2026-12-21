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
    let first = server();
    let seen = first.seen.clone();
    let client = connect(first).await;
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
    seen.lock().unwrap().clear();
    assert!(send(&client, "get_evidence", follow).await.is_err());
    assert_eq!(count.load(Ordering::Relaxed), 5);

    stage.store(0, Ordering::Relaxed);
    let mut tiny = args;
    tiny["max_payload_bytes"] = json!(512);
    tiny["tokenizer"] = json!("o200k_base");
    tiny["max_payload_tokens"] = json!(126);
    let mut checked = 0;
    for offset in 0..3 {
        tiny["offset"] = json!(offset);
        let page = send(&client, "search_and_read", tiny.clone())
            .await
            .unwrap();
        let encoded = page.to_string();
        assert!(encoded.len() <= 512);
        assert!(crate::budget::Tokenizer::O200kBase.count(&encoded) <= 126);
        assert_eq!(
            page["next_offset"],
            json!((offset < 2).then_some(offset + 1)),
            "{page}"
        );
        if let Some(id) = page["data"][0]["evidence_id"].as_str() {
            assert!(!encoded.contains("index is public"));
            assert!(page["note"].as_str().unwrap().contains("get_evidence"));
            let more = send(
                &client,
                "get_evidence",
                json!({"evidence_id":id,"context":0}),
            )
            .await
            .unwrap();
            assert_eq!(more["data"][0]["status"], "verified");
            assert_eq!(more["data"][0]["context"], json!([]));
            checked += 1;
        }
    }
    assert_eq!(checked, 2);
}

/// Compare actual MCP calls on two licensed manual snapshots supplied by the operator.
#[tokio::test]
#[ignore = "requires XYZ_EVIDENCE_FIXTURES with en.html and ja.html"]
async fn compare_first_evidence() {
    use std::time::Instant;
    let root = std::path::PathBuf::from(std::env::var_os("XYZ_EVIDENCE_FIXTURES").unwrap());
    for lang in ["en", "ja"] {
        let body = std::fs::read_to_string(root.join(format!("{lang}.html"))).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://example.com:{}/{lang}", addr.port());
        let parsed = crate::content::Selection::html();
        let doc = parsed.parse(&body).unwrap();
        let (markdown, _) = doc.markdown(
            Some(&url.parse().unwrap()),
            crate::evidence::MAX_DOCUMENT_CHARS,
        );
        drop(doc);
        let count = Arc::new(AtomicUsize::new(0));
        let gets = count.clone();
        let robots = Arc::new(AtomicUsize::new(0));
        let policies = robots.clone();
        let site = Router::new()
            .route(
                "/robots.txt",
                get(move || {
                    policies.fetch_add(1, Ordering::Relaxed);
                    async { "User-agent: *\nAllow: /\n" }
                }),
            )
            .route(
                &format!("/{lang}"),
                get(move || {
                    gets.fetch_add(1, Ordering::Relaxed);
                    let doc = body.clone();
                    async move { Html(doc) }
                }),
            );
        let serving = tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let db = LocalIndex::open_for_write(dir.path()).unwrap();
        db.add(&Page {
            url: &url,
            title: "JSON",
            body: &markdown,
            lang,
            snippet: "",
        })
        .unwrap();
        db.commit().unwrap();
        drop(db);
        let mut settings = Settings::defaults();
        settings.search.local_index_path = dir.path().to_string_lossy().into_owned();
        settings.engines.clear();
        let searcher = Arc::new(Searcher::new(settings).unwrap());
        for run in 0..=30 {
            for turn in 0..2 {
                let combined = (turn + run) % 2 == 0;
                let client = connect(
                    McpServer::with_page_overrides(
                        searcher.clone(),
                        &[("example.com".into(), addr)],
                    )
                    .unwrap(),
                )
                .await;
                let started = Instant::now();
                let (elapsed, bytes) = if combined {
                    let row = send(
                        &client,
                        "search_and_read",
                        json!({"query":"JSON","mode":"local","format":"evidence","limit":1}),
                    )
                    .await
                    .unwrap();
                    let elapsed = started.elapsed();
                    assert_eq!(row["search_network"], false);
                    let r = &row["data"][0];
                    assert_eq!(r["url"], url);
                    assert_eq!(r["status"], "verified", "{r}");
                    assert_eq!(r["language"], lang);
                    let quote = &r["excerpt"];
                    let start = quote["start_char"].as_u64().unwrap() as usize;
                    let end = quote["end_char"].as_u64().unwrap() as usize;
                    assert_eq!(
                        markdown
                            .chars()
                            .skip(start)
                            .take(end - start)
                            .collect::<String>(),
                        quote["text"]
                    );
                    assert!(
                        quote["text"]
                            .as_str()
                            .unwrap()
                            .to_lowercase()
                            .contains("json")
                    );
                    (elapsed, row.to_string().len())
                } else {
                    let index = send(
                        &client,
                        "search",
                        json!({"query":"JSON","mode":"local","limit":1}),
                    )
                    .await
                    .unwrap();
                    let page = send(
                        &client,
                        "read_passages",
                        json!({"url":index["results"][0]["url"],"query":"JSON"}),
                    )
                    .await
                    .unwrap();
                    let elapsed = started.elapsed();
                    let passage = &page["grounded_passages"][0];
                    assert_eq!(passage["verified"], true, "{page}");
                    assert!(
                        passage["quote"]
                            .as_str()
                            .unwrap()
                            .to_lowercase()
                            .contains("json")
                    );
                    (elapsed, index.to_string().len() + page.to_string().len())
                };
                let pages = count.swap(0, Ordering::Relaxed);
                let controls = robots.swap(0, Ordering::Relaxed);
                assert_eq!((pages, controls), (1, 1));
                if run != 0 {
                    println!(
                        "evidence-run {lang} {combined} {run} {} {bytes} {pages} {controls}",
                        elapsed.as_micros()
                    );
                }
                client.cancel().await.unwrap();
            }
        }
        serving.abort();
    }
}

#[tokio::test]
async fn huge_tables_or_code_do_not_create_unusable_ids() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let code = format!(
        "<html lang=en><article><h1>Case</h1><pre>Atlas\n{}</pre>",
        "Example data\n".repeat(5500)
    );
    let both = format!("{code}<p>Atlas small complete block.</p></article></html>");
    let site = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .route(
            "/one",
            get(move || async move { Html(format!("{code}</article></html>")) }),
        )
        .route("/both", get(move || async move { Html(both) }));
    tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let db = LocalIndex::open_for_write(dir.path()).unwrap();
    for path in ["one", "both"] {
        db.add(&Page {
            url: &format!("http://example.com:{}/{path}", addr.port()),
            title: "Atlas",
            body: "Atlas",
            lang: "en",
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
    let client =
        connect(McpServer::with_page_overrides(searcher, &[("example.com".into(), addr)]).unwrap())
            .await;
    let report = send(
        &client,
        "search_and_read",
        json!({"query":"Atlas","mode":"local","format":"evidence","limit":2}),
    )
    .await
    .unwrap();
    let rows = report["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{report}");
    for row in rows {
        if row["url"].as_str().unwrap().ends_with("one") {
            assert_eq!(row["status"], "block_too_large", "{row}");
            assert!(row["document_sha256"].is_string());
            assert!(row["excerpt"]["start_char"].is_number());
            assert!(row["excerpt"]["end_char"].as_u64().unwrap() > 64000);
            assert!(row["excerpt"]["text"].is_null() && row["evidence_id"].is_null());
        } else {
            assert_eq!(row["excerpt"]["text"], "Atlas small complete block.");
            let check = send(
                &client,
                "get_evidence",
                json!({"evidence_id":row["evidence_id"],"context":0}),
            )
            .await
            .unwrap();
            assert_eq!(check["data"][0]["excerpt"], row["excerpt"]);
        }
    }
}
