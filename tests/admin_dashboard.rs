// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exercise the authenticated dashboard with offline search and tool calls.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use rustxng::{
    EngineRegistry, Query, SearchRequest, Searcher, Settings,
    engine::{
        Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
    },
    localindex::{LocalIndex, Page},
    results::SearchResult,
    settings::{AgentAccess, EngineConfig, SearchMode},
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Instant};
use tower::ServiceExt;

const URL: &str = "/api/v1/admin/dashboard";
const ADMIN: &str = "test-only-operator";
const READER: &str = "test-only-reader";

struct Offline(EngineMeta);

impl Engine for Offline {
    fn meta(&self) -> &EngineMeta {
        &self.0
    }
    fn is_offline(&self) -> bool {
        true
    }
    fn search_offline(&self, _: &Query, _: u32) -> Result<Vec<EngineItem>, EngineError> {
        Ok(vec![EngineItem::Result(SearchResult::new(
            "https://source.invalid/",
            "fixture",
        ))])
    }
    fn build_request(&self, _: &Query, _: u32) -> Result<EngineRequest, EngineError> {
        unreachable!()
    }
    fn parse(&self, _: &EngineResponse, _: &Query) -> Result<Vec<EngineItem>, EngineError> {
        unreachable!()
    }
}

fn fixture(dir: &Path) {
    let index = LocalIndex::open_for_write(dir).unwrap();
    for (id, lang) in [
        ("deleted", "fr"),
        ("one", "en"),
        ("two", "ja"),
        ("three", ""),
    ] {
        index
            .add(&Page {
                url: &format!("https://local.invalid/{id}"),
                title: "needle",
                body: "private-body",
                lang,
                snippet: "",
            })
            .unwrap();
    }
    index.commit().unwrap();
    index.delete_url("https://local.invalid/deleted").unwrap();
}

fn instance(dir: &Path, enabled: bool) -> AppState {
    let mut settings = Settings::defaults();
    settings.general.enable_metrics = enabled;
    settings.engines.clear();
    settings.mcp.auth_token = ADMIN.into();
    settings.mcp.agents.push(AgentAccess {
        name: "private-name".into(),
        token: READER.into(),
        tools: vec!["search".into()],
        ..Default::default()
    });
    settings.search.local_index_path = dir.display().to_string();
    settings.search.wikipedia_index_path.clear();
    settings.search.mode = Some(SearchMode::Auto);
    settings.search.official_sites = false;
    settings.search.site_scoped_retry = false;
    let mut searcher = Searcher::new(settings).unwrap();
    let config = EngineConfig::new("offline", "offline", "offline", &["general"]);
    let mut engines = EngineRegistry::default();
    engines.push(Arc::new(Offline(EngineMeta::from_config(
        &config,
        EngineDefaults::default(),
    ))));
    searcher.registry = Arc::new(engines);
    AppState::new(searcher)
}

async fn request(
    app: &Router,
    url: &str,
    token: &str,
    data: Option<Value>,
) -> (StatusCode, String) {
    let mut request = if data.is_some() {
        Request::post(url)
    } else {
        Request::get(url)
    };
    if !token.is_empty() {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(
            request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(data.map(|d| d.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    if url == URL && status == StatusCode::OK {
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn dashboard(app: &Router) -> Value {
    let (status, body) = request(app, URL, ADMIN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for private in [
        ADMIN,
        READER,
        "private-",
        "needle",
        "local.invalid",
        "source.invalid",
        "job_id",
    ] {
        assert!(!body.contains(private));
    }
    serde_json::from_str(&body).unwrap()
}

#[test]
fn admin_only_dashboard_counts_local_outcomes_and_authorized_tools_without_inputs() {
    files::run_fixture("api");
}

async fn check_access() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let state = instance(dir.path(), true);
    let app = router(state.clone());
    for url in ["/admin", URL] {
        for token in ["", READER, "other"] {
            let (status, body) = request(&app, url, token, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert!(!body.contains("private-"));
        }
    }
    let searcher = state.searcher;
    for (text, fallback) in [("needle", false), ("private-miss", true)] {
        let request = SearchRequest::new(Query::parse(text, &searcher.registry, &[]));
        let response = searcher.search(request).await;
        assert_eq!(response.fallback_used, Some(fallback));
    }
    let (status, _) = request(
        &app,
        "/api/v1/tools/search",
        READER,
        Some(json!({"query":"needle","mode":"local"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for path in ["/api/v1/tools/read_page", "/api/v1/tools/private-spoof"] {
        let (status, _) = request(&app, path, READER, Some(json!({}))).await;
        assert_ne!(status, StatusCode::OK);
    }
    let data = dashboard(&app).await;
    let hours = data["history"]["hours"].as_array().unwrap();
    let sum = |key: &str| {
        hours
            .iter()
            .map(|hour| hour[key].as_u64().unwrap())
            .sum::<u64>()
    };
    assert_eq!(sum("attempts"), 3);
    assert_eq!(sum("successes"), 3);
    assert_eq!(sum("empty"), 1);
    assert_eq!(sum("decisions"), 2);
    assert_eq!(sum("fallbacks"), 1);
    let tools = hours
        .iter()
        .filter(|hour| hour["tools"] != json!({}))
        .collect::<Vec<_>>();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["tools"], json!({"search":1}));
    assert_eq!(data["indexes"][0]["documents"], 3);
    assert_eq!(
        data["indexes"][0]["languages"],
        json!({"en":1,"ja":1,"unknown":1})
    );
    assert!(data["indexes"][0]["updated_at"].is_number());
    assert_eq!(data["indexes"][1]["state"], "unconfigured");
    assert_eq!(data["gateway"]["state"], "unconfigured");
}

#[test]
fn collection_can_be_disabled_without_stopping_a_local_search() {
    files::run_fixture("disabled");
}

async fn check_disabled() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let state = instance(dir.path(), false);
    let app = router(state.clone());
    let request = SearchRequest::new(Query::parse("needle", &state.searcher.registry, &[]));
    assert!(!state.searcher.search(request).await.results.is_empty());
    assert!(dashboard(&app).await["history"].is_null());
}

#[test]
#[ignore = "paired dashboard collection measurement on offline search"]
fn measure_admin_dashboard() {
    files::run_fixture("measure");
}

async fn measure() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    for round in 0..5 {
        for enabled in [round % 2 == 0, round % 2 == 1] {
            let state = instance(dir.path(), enabled);
            let app = router(state.clone());
            let mut times = Vec::new();
            for n in 0..510 {
                let mut req =
                    SearchRequest::new(Query::parse("needle", &state.searcher.registry, &[]));
                req.mode = Some(SearchMode::LocalOnly);
                let start = Instant::now();
                let response = state.searcher.search(req).await;
                let us = start.elapsed().as_secs_f64() * 1e6;
                assert!(!response.results.is_empty());
                if n >= 10 {
                    times.push(us);
                }
            }
            times.sort_by(f64::total_cmp);
            let report = dashboard(&app).await;
            println!(
                "round={round} enabled={enabled} median_us={:.2} p95_us={:.2} history_bytes={}",
                times[249],
                times[474],
                if enabled {
                    report["history"].to_string().len()
                } else {
                    0
                }
            );
        }
    }
}

#[path = "fixtures/dashboard.rs"]
mod files;
