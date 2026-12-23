//! Stateless REST calls enter the same authenticated tool router as HTTP MCP.
//! A fresh session per request prevents reuse of URLs from a different caller.
use super::AppState;
use crate::mcp::McpServer;
use crate::metrics::Metrics;
use crate::settings::SearchMode;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use rmcp::{ServiceExt, model::CallToolRequestParams};
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub async fn invoke(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(args): Json<Map<String, Value>>,
) -> Response {
    let answer = match connect(&state, &headers).await {
        Ok(client) => call(&client, name, args).await,
        Err(error) => Err(error),
    };
    match answer {
        Ok(value) => Json(value).into_response(),
        Err((status, error)) => (status, Json(json!({"error":error}))).into_response(),
    }
}

pub(super) type Error = (StatusCode, Value);

pub(super) struct Client {
    service: rmcp::service::RunningService<rmcp::RoleClient, ()>,
    server: Arc<McpServer>,
}

fn rejected_tool() -> Error {
    (
        StatusCode::BAD_REQUEST,
        json!("Unknown tool, denied access or invalid arguments"),
    )
}

impl Client {
    /// Check the arguments and return the mode the search would run in.
    pub(super) fn validate_search(&self, args: Value) -> Result<SearchMode, String> {
        let args = serde_json::from_value(args).map_err(|err| err.to_string())?;
        let (request, _) = self.server.build_request(args)?;
        Ok(self.server.searcher.resolved_mode(&request))
    }

    /// Count a search that does not run through the aggregator.
    pub(super) fn record_search(&self, elapsed: std::time::Duration) {
        let metrics = &self.server.searcher.metrics;
        Metrics::incr(&metrics.searches, 1);
        metrics.record_search_duration(elapsed);
    }

    // Check the same filtered router that will serve the call.
    pub(super) fn require_tool(&self, name: &str) -> Result<(), Error> {
        if self.server.has_tool(name) {
            Ok(())
        } else {
            Err(rejected_tool())
        }
    }
}

pub(super) async fn connect(state: &AppState, headers: &HeaderMap) -> Result<Client, Error> {
    let mcp = &state.settings().mcp;
    let auth = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let matches = |secret: &str| !secret.is_empty() && super::mcp_http::token_matches(auth, secret);
    let server = if matches(&mcp.auth_token) {
        McpServer::http_session(state.searcher.clone(), None)
    } else if let Some(agent) = mcp.agents.iter().find(|a| matches(&a.token)) {
        McpServer::http_session(state.agents[&agent.name].clone(), Some(agent))
    } else {
        return Err((StatusCode::UNAUTHORIZED, json!("Bearer token required")));
    };
    let Ok(server) = server else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            json!("Tool service unavailable"),
        ));
    };
    let (input, output) = tokio::io::duplex(64 * 1024);
    let server = Arc::new(server.stateless());
    let handler = server.clone();
    tokio::spawn(async move {
        if let Ok(running) = handler.serve(input).await {
            let _ = running.waiting().await;
        }
    });
    let service = ().serve(output).await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!("Tool service unavailable"),
        )
    })?;
    Ok(Client { service, server })
}

pub(super) async fn call(
    client: &Client,
    name: String,
    args: Map<String, Value>,
) -> Result<Value, Error> {
    let result = client
        .service
        .call_tool(CallToolRequestParams::new(name).with_arguments(args))
        .await;
    match result {
        Ok(call) if !call.is_error.unwrap_or(false) => Ok(call
            .structured_content
            .unwrap_or_else(|| json!(call.content))),
        Ok(call) => Err((StatusCode::UNPROCESSABLE_ENTITY, json!(call.content))),
        Err(_) => Err(rejected_tool()),
    }
}

pub(super) fn admin(state: &AppState, headers: &HeaderMap) -> bool {
    let token = &state.settings().mcp.auth_token;
    !token.is_empty()
        && headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|value| super::mcp_http::token_matches(value, token))
}

pub(super) async fn protect_legacy(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if !state.agents.is_empty() && !admin(&state, request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

pub async fn admin_stats(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !admin(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(jobs) = tokio::task::spawn_blocking(crate::mcp::jobs::totals).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let summary = |name: &str, searcher: &crate::aggregator::Searcher| {
        let metrics = searcher.metrics.snapshot();
        json!({
            "searches": metrics.searches,
            "engine_requests": metrics.engine_requests,
            "engine_errors": metrics.engine_errors,
            "cache": searcher.cache.stats(),
            "jobs": jobs.get(name).copied().unwrap_or(0),
        })
    };
    let agents: Map<String, Value> = state
        .agents
        .iter()
        .map(|(name, searcher)| (name.clone(), summary(name, searcher)))
        .collect();
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({"agents":agents,"shared":summary("",&state.searcher)})),
    )
        .into_response()
}
