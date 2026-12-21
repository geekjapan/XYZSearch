// SPDX-License-Identifier: AGPL-3.0-or-later
mod gateway;
use super::{AppState, tools};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use serde_json::{Value, json};

pub(super) async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let status = if tools::admin(&state, &headers) {
        StatusCode::OK
    } else {
        StatusCode::UNAUTHORIZED
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Html(include_str!("../../templates/dashboard.html")),
    )
        .into_response()
}

pub(super) async fn report(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !tools::admin(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let data = tokio::task::spawn_blocking(move || snapshot(&state)).await;
    match data {
        Ok(data) => ([(header::CACHE_CONTROL, "no-store")], Json(data)).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

fn snapshot(state: &AppState) -> Value {
    let now = crate::localindex::schedule::unix_now();
    let searcher = &state.searcher;
    let search = &searcher.settings.search;
    let indexes = [
        ("local", &search.local_index_path, searcher.local_index.get()),
        ("wikipedia", &search.wikipedia_index_path, searcher.wiki_index.get())
    ].map(|(kind, path, index)| {
        if let Some(details) = index.and_then(|i| i.dashboard()) {
            let mut info = json!(details);
            info["kind"] = json!(kind);
            info["state"] = json!("ready");
            info
        } else {
            json!({"kind":kind, "state": if path.trim().is_empty() { "unconfigured" } else { "unavailable" }})
        }
    });
    json!({
        "now": now,
        "history": searcher.metrics.history.as_ref().and_then(|history| history.snapshot()),
        "indexes": indexes,
        "crawl": crate::mcp::jobs::themes::dashboard::summary(now),
        "gateway": gateway::summary(now)
    })
}
