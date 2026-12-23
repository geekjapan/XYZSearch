// SPDX-License-Identifier: AGPL-3.0-or-later
//! Date-limited web search through a separately configured SearXNG.
//! Local documents have no publication date, so `tbs` never reads the index.
use super::{Error, invalid};
use crate::query::{TimeRange, language_code_value};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

const MAX_REPLY: usize = 2 << 20;
/// SearXNG gives its own engines up to 10 seconds.
const TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Deserialize)]
struct Reply {
    results: Vec<Hit>,
    #[serde(default)]
    unresponsive_engines: Vec<Value>,
}

#[derive(Deserialize)]
struct Hit {
    url: String,
    title: Option<String>,
    content: Option<String>,
}

pub(super) fn period<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<TimeRange>, D::Error> {
    Ok(Some(match String::deserialize(input)?.as_str() {
        "qdr:d" => TimeRange::Day,
        "qdr:w" => TimeRange::Week,
        "qdr:m" => TimeRange::Month,
        "qdr:y" => TimeRange::Year,
        _ => {
            return Err(serde::de::Error::custom(
                "tbs must be qdr:d, qdr:w, qdr:m or qdr:y",
            ));
        }
    }))
}

pub(super) async fn search(
    query: &str,
    language: &str,
    range: TimeRange,
    limit: usize,
) -> Result<Vec<Value>, Error> {
    let base = std::env::var("XYZ_SEARXNG_URL")
        .ok()
        .filter(|url| !url.is_empty())
        .ok_or_else(|| invalid("tbs requires XYZ_SEARXNG_URL"))?;
    let reply = fetch(&base, query, language, range)
        .await
        .map_err(|reason| {
            // Never log the query or the upstream body.
            tracing::warn!(reason, "date-limited search failed");
            Error(
                StatusCode::BAD_GATEWAY,
                "Date-limited search is unavailable".into(),
            )
        })?;
    Ok(reply
        .into_iter()
        .filter(|hit| hit.url.starts_with("https://") || hit.url.starts_with("http://"))
        .take(limit)
        .enumerate()
        .map(|(i, hit)| {
            json!({
                "url":hit.url,"title":hit.title.unwrap_or_default(),
                "description":hit.content.unwrap_or_default(),"position":i + 1
            })
        })
        .collect())
}

async fn fetch(
    base: &str,
    query: &str,
    language: &str,
    range: TimeRange,
) -> Result<Vec<Hit>, &'static str> {
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|_| "client")?;
    let mut request = client
        .get(format!("{}/search", base.trim_end_matches('/')))
        .query(&[
            ("q", query),
            ("format", "json"),
            ("time_range", range.as_str()),
        ]);
    // SearXNG rejects spellings such as JA or ja_JP.
    if let Some(language) = language_code_value(language) {
        request = request.query(&[("language", language)]);
    }
    let mut response = request.send().await.map_err(|_| "connection")?;
    if response.status() != StatusCode::OK {
        return Err("status");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "connection")? {
        if body.len() + chunk.len() > MAX_REPLY {
            return Err("size");
        }
        body.extend_from_slice(&chunk);
    }
    let reply: Reply = serde_json::from_slice(&body).map_err(|_| "body")?;
    // An empty page from a blocked engine is not proof that nothing matched.
    if reply.results.is_empty() && !reply.unresponsive_engines.is_empty() {
        return Err("engines");
    }
    Ok(reply.results)
}
