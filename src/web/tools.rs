//! Stateless REST calls enter the same authenticated tool router as HTTP MCP.
//! A fresh session per request prevents reuse of URLs from a different caller.
use super::AppState;
use crate::mcp::McpServer;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use rmcp::{ServiceExt, model::CallToolRequestParams};
use serde_json::{Map, Value, json};

pub async fn invoke(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(args): Json<Map<String, Value>>,
) -> Response {
    let mcp = &state.settings().mcp;
    let auth = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let matches = |secret: &str| !secret.is_empty() && super::mcp_http::token_matches(auth, secret);
    let server = if matches(&mcp.auth_token) {
        McpServer::new(state.searcher.clone())
    } else if let Some(agent) = mcp.agents.iter().find(|a| matches(&a.token)) {
        McpServer::restricted(state.searcher.clone(), agent)
    } else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"Bearer token required"})),
        )
            .into_response();
    };
    let Ok(server) = server else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (input, output) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(input).await {
            let _ = running.waiting().await;
        }
    });
    let Ok(client) = ().serve(output).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = client
        .call_tool(CallToolRequestParams::new(name).with_arguments(args))
        .await;
    let _ = client.cancel().await;
    match result {
        Ok(call) if !call.is_error.unwrap_or(false) => Json(
            call.structured_content
                .unwrap_or_else(|| json!(call.content)),
        )
        .into_response(),
        Ok(call) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":call.content})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Unknown tool, denied access or invalid arguments"})),
        )
            .into_response(),
    }
}
