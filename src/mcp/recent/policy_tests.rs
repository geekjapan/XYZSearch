// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::settings::Settings;
use rmcp::model::CallToolRequestParams;

use axum::{
    Router,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use std::sync::atomic::{AtomicUsize, Ordering};

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

fn server(profile: &str) -> McpServer {
    let mut settings = Settings::defaults();
    let mut engine =
        crate::settings::EngineConfig::new("forum", "discourse", "forum", &["general"]);
    engine.base_url = Some("http://127.0.0.1:9".into());
    settings.engines = vec![engine];
    settings.search.local_index_path.clear();
    settings.search.wikipedia_index_path.clear();
    settings.search.embedding_url.clear();
    let mut server = McpServer::new(Arc::new(Searcher::new(settings).unwrap())).unwrap();
    server.tool_router = McpServer::profile_router(profile).unwrap();
    server
}

async fn connect(server: McpServer) -> Client {
    let (a, b) = tokio::io::duplex(65536);
    tokio::spawn(async move { server.serve(a).await.unwrap().waiting().await.unwrap() });
    ().serve(b).await.unwrap()
}

fn tool(name: &'static str, args: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone())
}

async fn call(client: &Client, name: &'static str, args: Value) -> Value {
    let result = client.call_tool(tool(name, args)).await.unwrap();
    assert!(!result.is_error.unwrap_or(false), "{:?}", result.content);
    let output = result.structured_content.unwrap();
    if let Some(comparison) = output["comparison"].as_object() {
        for (source, stats) in comparison {
            if !matches!(source.as_str(), "x" | "reddit" | "youtube") {
                continue;
            }
            eprintln!(
                "fixture {source} {} {} requests={} pages={} articles={} elapsed_ms={}",
                stats["operation"],
                stats["status"],
                stats["requests"],
                stats["pages"],
                stats["articles"],
                stats["elapsed_ms"]
            );
        }
    }
    output
}

#[tokio::test]
async fn capabilities_describe_the_current_router_and_provider_limits() {
    for profile in ["essential", "search", "research", "full"] {
        let client = connect(server(profile)).await;
        let caps = call(&client, "get_capabilities", json!({})).await;
        let tools: BTreeSet<_> = client
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        assert_eq!(
            tools,
            serde_json::from_value(caps["tools"].clone()).unwrap()
        );
        let research = matches!(profile, "research" | "full");
        for name in [
            "research_sources",
            "compare_sources",
            "get_timeline",
            "get_trends",
            "verify_claim",
        ] {
            assert_eq!(tools.contains(name), research);
            if !research {
                let params = json!({"mode":"external","sources":["x"],"query":"topic"});
                assert!(client.call_tool(tool(name, params)).await.is_err());
            }
        }
        assert_eq!(caps["discovery"]["general_search"], true);
        assert_eq!(caps["discovery"]["domain_search"], true);
        assert_eq!(caps["discovery"]["social_evidence"], "url_only");
        assert_eq!(caps["providers"]["x"]["max_search_days"], 7);
        for key in ["x", "reddit", "youtube"] {
            let api = &caps["providers"][key];
            assert!(api["configured"].is_boolean());
            assert_eq!(api["page_limit"], 1);
            assert_eq!(api["result_limit"], 10);
            if !research {
                assert_eq!(api["available"], false);
                assert_eq!(api["reason"], "tool_denied");
            }
        }
    }
}

const TEST_AGENT: &str = "linux:test.research:v1 (by /u/fixture)";
fn credentials(key: &str) -> Option<String> {
    match key {
        "XYZ_X_BEARER_TOKEN" => Some("synthetic-x-secret".into()),
        "XYZ_REDDIT_TOKEN" => Some("synthetic-reddit-secret".into()),
        "XYZ_REDDIT_USER_AGENT" => Some(TEST_AGENT.into()),
        "XYZ_YOUTUBE_API_KEY" => Some("synthetic-youtube-secret".into()),
        _ => None,
    }
}

#[tokio::test]
async fn credentials_alone_are_insufficient_to_send_queries() {
    let mut server = server("research");
    server.providers = Providers::read(credentials);
    let client = connect(server).await;
    let caps = call(&client, "get_capabilities", json!({})).await;
    let report = call(
        &client,
        "research_sources",
        json!({
            "query":"topic","sources":["x","reddit","youtube"],"mode":"external"
        }),
    )
    .await;
    for value in [&caps, &report] {
        assert!(!value.to_string().contains("synthetic-"));
        assert!(!value.to_string().contains("/u/fixture"));
    }
    for key in ["x", "reddit", "youtube"] {
        assert_eq!(caps["providers"][key]["configured"], true);
        assert_eq!(caps["providers"][key]["reason"], "approval_required");
        assert_eq!(report["comparison"][key]["warning"], "approval_required");
        assert_eq!(report["comparison"][key]["requests"], 0);
    }
}

fn approved(key: &str) -> Option<String> {
    if key.starts_with("XYZ_ALLOW_") {
        Some("1".into())
    } else {
        credentials(key)
    }
}

async fn fixture(
    handler: impl Fn(Uri, HeaderMap) -> Response + Send + Sync + 'static,
) -> (McpServer, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let handler = Arc::new(handler);
    let app = Router::new().fallback(get(move |uri: Uri, headers: HeaderMap| {
        count.fetch_add(1, Ordering::SeqCst);
        let handler = handler.clone();
        async move { handler(uri, headers) }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut server = server("research");
    server.providers = Providers::read(approved);
    server.providers.origin = Some(format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (server, requests)
}

fn query(uri: &Uri) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}

#[tokio::test]
async fn external_calls_report_provider_scope_partial_failure_and_empty_samples() {
    let today = Utc::now().date_naive();
    let first = today - chrono::Duration::days(6);
    let (server, requests) = fixture(move |uri, headers|{
        let params = query(&uri);
        assert!(!uri.to_string().contains("synthetic-"));
        match uri.path() {
            "/api.x.com/2/tweets/search/recent" => {
                assert_eq!(headers["authorization"], "Bearer synthetic-x-secret");
                assert_eq!(params["query"],"sample topic");
                let data = json!({"meta":{"result_count":3, "next_token":"next"},"data":[
                    {"id":"102","created_at":format!("{today}T00:01:00Z"),"text":"today"},
                    {"id":"103","created_at":format!("{first}T00:00:00Z"),"text":"first day"},
                    {"id":"104","created_at":format!("{}T23:59:59Z",first.pred_opt().unwrap()),"text":"excluded"}
                ]});
                axum::Json(data).into_response()
            },
            "/oauth.reddit.com/search" => {
                assert_eq!(headers["authorization"], "Bearer synthetic-reddit-secret");
                assert_eq!(headers["user-agent"], TEST_AGENT);
                assert_eq!(params["q"], "sample topic");
                (StatusCode::UNAUTHORIZED,"synthetic-reddit-secret").into_response()
            },
            "/youtube.googleapis.com/youtube/v3/search" => {
                assert_eq!(headers["x-goog-api-key"], "synthetic-youtube-secret");
                assert!(!headers.contains_key("authorization"));
                assert_eq!(params["q"], "sample topic");
                assert_eq!(params["type"],"video");
                axum::Json(json!({"items":[]})).into_response()
            },
            _ => StatusCode::NOT_FOUND.into_response()
        }
    }).await;
    let client = connect(server).await;
    let caps = call(&client, "get_capabilities", json!({})).await;
    assert_eq!(caps["providers"]["x"]["available"], true);
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    let report=call(&client,"research_sources",json!({"query":"sample topic","mode":"external","days":30,"sources":["x","reddit","youtube"]})).await;
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    assert!(!report.to_string().contains("synthetic-"));
    let comparison = &report["comparison"];
    assert_eq!(
        report["start"],
        (today - chrono::Duration::days(29)).to_string()
    );
    assert_eq!(comparison["reddit"]["warning"], "authentication_failed");
    assert_eq!(comparison["reddit"]["status"], "error");
    assert!(comparison["reddit"]["effective_start"].is_null());
    assert_eq!(comparison["youtube"]["status"], "empty");
    assert!(comparison["youtube"]["warning"].is_null());
    assert_eq!(comparison["youtube"]["effective_start"], report["start"]);
    let x = &comparison["x"];
    assert_eq!(x["warning"], "recent_window_only");
    assert_eq!(x["articles"], 2);
    assert_eq!(x["outside_window"], 1);
    assert_eq!(x["has_more"], true);
    assert_eq!(x["pages"], 1);
    assert_eq!(x["effective_start"], first.to_string());
    assert_eq!(x["effective_end"], today.to_string());
    assert_eq!(x["observed_start"], first.to_string());
    assert_eq!(x["observed_end"], today.to_string());
    for key in ["x", "reddit", "youtube"] {
        assert_eq!(comparison[key]["requests"], 1);
        assert_eq!(comparison[key]["page_limit"], 1);
        assert!(comparison[key]["elapsed_ms"].is_u64());
    }
}

#[tokio::test]
async fn quotas_denials_and_transient_errors_are_distinct_without_echoing_diagnostics() {
    let (server, requests) = fixture(|uri, _| {
        let query = query(&uri);
        let key = query.get("q").or_else(|| query.get("query")).unwrap();
        let (status, body) = match key.as_str() {
            "quota" => (
                403,
                json!({"error":{"errors":[{"reason":"quotaExceeded"}]}}),
            ),
            "key" => (400, json!({"error":{"errors":[{"reason":"keyInvalid"}]}})),
            "access" => (403, json!({"error":{"errors":[{"reason":"forbidden"}]}})),
            "usage" => (
                429,
                json!({"type":"https://api.x.com/2/problems/usage-capped"}),
            ),
            "credits" => (
                402,
                json!({"type":"https://api.x.com/2/problems/credits-depleted"}),
            ),
            "throttle" => (429, json!({"message":"Too Many Requests"})),
            "auth" => (401, json!({"message":"Unauthorized"})),
            "deadline" => (504, json!({})),
            "other" => (503, json!({"message":"Unavailable"})),
            "malformed" => (200, json!({"not_data":[]})),
            "redirect" => {
                return (
                    StatusCode::TEMPORARY_REDIRECT,
                    [("location", "/leaked")],
                    "denied",
                )
                    .into_response();
            }
            _ => panic!("unexpected request"),
        };
        let mut body = body;
        body["detail"] = json!("synthetic-server-secret");
        (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
    })
    .await;
    let client = connect(server).await;
    for (source, q, reason) in [
        ("youtube", "quota", "quota_exceeded"),
        ("youtube", "key", "authentication_failed"),
        ("youtube", "access", "access_denied"),
        ("x", "usage", "quota_exceeded"),
        ("x", "credits", "quota_exceeded"),
        ("x", "throttle", "rate_limited"),
        ("reddit", "auth", "authentication_failed"),
        ("reddit", "throttle", "rate_limited"),
        ("reddit", "deadline", "timeout"),
        ("reddit", "other", "provider_unavailable"),
        ("reddit", "malformed", "invalid_response"),
        ("reddit", "redirect", "provider_error"),
    ] {
        let out = call(
            &client,
            "compare_sources",
            json!({"query":q,"mode":"external","sources":[source]}),
        )
        .await;
        assert!(!out.to_string().contains("synthetic-"));
        let stats = &out["comparison"][source];
        assert_eq!(stats["warning"], reason, "{source} {q}");
        assert_eq!(stats["status"], "error");
        assert_eq!(stats["requests"], 1);
        assert_eq!(stats["pages"], 0);
    }
    assert_eq!(requests.load(Ordering::SeqCst), 12);
}

#[tokio::test]
async fn local_default_and_forbidden_routes_never_call_official_apis() {
    let (server, requests) = fixture(|_, _| StatusCode::OK.into_response()).await;
    let mut local = server.clone();
    Arc::make_mut(&mut Arc::make_mut(&mut local.searcher).settings)
        .search
        .mode = Some(SearchMode::LocalOnly);
    let mut restricted = server.clone();
    restricted.providers.restrict(&[], false);
    let all = json!({"mode":"external","query":"sample","sources":["x","youtube","reddit"]});
    let client = connect(server).await;
    let out = call(&client, "research_sources", json!({"query":"sample"})).await;
    assert_eq!(out["comparison"]["local"]["requests"], 0);
    let rejected = client
        .call_tool(tool(
            "research_sources",
            json!({"query":"sample","sources":["x"]}),
        ))
        .await
        .unwrap();
    assert!(rejected.is_error.unwrap_or(false));
    let default = call(
        &client,
        "research_sources",
        json!({"mode":"external","query":"sample"}),
    )
    .await;
    assert!(default["comparison"].get("x").is_none());
    for (server, why) in [(local, "external_disabled"), (restricted, "access_denied")] {
        let client = connect(server).await;
        let caps = call(&client, "get_capabilities", json!({})).await;
        if why == "external_disabled" {
            assert_eq!(caps["discovery"]["external"], false);
            assert_eq!(caps["modes"], json!(["local", "local_only"]));
        }
        let report = call(&client, "research_sources", all.clone()).await;
        for key in ["x", "reddit", "youtube"] {
            assert_eq!(caps["providers"][key]["available"], false);
            assert_eq!(caps["providers"][key]["reason"], why);
            assert_eq!(report["comparison"][key]["warning"], why);
            assert_eq!(report["comparison"][key]["requests"], 0);
        }
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_api_result_does_not_grant_unrelated_page_fetch_permission() {
    let today = Utc::now().date_naive();
    let (mut server, requests) = fixture(move |_,_| axum::Json(json!({
        "items":[{"id":{"videoId":"ABcdEF12-_3"},"snippet":{"publishedAt":format!("{today}T00:00:00Z"),"title":"Sample","description":"Description"}}]
    })).into_response()).await;
    server.direct = false;
    let observer = server.clone();
    let client = connect(server).await;
    let report = call(
        &client,
        "research_sources",
        json!({"mode":"external","query":"sample","sources":["youtube"]}),
    )
    .await;
    assert_eq!(report["comparison"]["youtube"]["articles"], 1);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(!observer.can_fetch(report["timeline"][0]["url"].as_str().unwrap()));
}

async fn discover(urls: &[&str]) -> Client {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut engine = crate::settings::EngineConfig::new("mwmbl", "mwmbl", "mwm", &["general"]);
    engine.base_url = Some(format!("http://{}/api/v1", listener.local_addr().unwrap()));
    let links: Vec<_> = urls
        .iter()
        .enumerate()
        .map(|(index, url)| {
            json!({
                "url":url,
                "title":[{"value": format!("Sample entry {index}")}],
                "extract":[{"value":"Short search snippet"}]
            })
        })
        .collect();
    let app = Router::new().route(
        "/api/v1/search/",
        get(move || async move { axum::Json(links) }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut settings = Settings::defaults();
    settings.engines = vec![engine];
    settings.search.local_index_path.clear();
    settings.search.wikipedia_index_path.clear();
    settings.search.embedding_url.clear();
    let mut server = McpServer::new(Arc::new(Searcher::new(settings).unwrap())).unwrap();
    server.tool_router = McpServer::profile_router("search").unwrap();
    connect(server).await
}

mod access;
mod feed;
mod official;
mod reddit;
mod x;
mod youtube;
