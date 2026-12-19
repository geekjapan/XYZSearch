// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::results::{SearchResult, dedup_key};
use chrono::{NaiveDate, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "lowercase")]
enum Source {
    Local,
    Web,
    News,
    Github,
    #[serde(alias = "hn")]
    Hackernews,
    Reddit,
    Youtube,
    X,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Recent {
    #[serde(alias = "claim", alias = "question")]
    query: String,
    /// UTC calendar days including today, default 30.
    #[serde(default = "month")]
    #[schemars(range(min = 1, max = 365))]
    days: u32,
    /// local by default. Use external to allow network requests.
    #[serde(default = "local")]
    mode: String,
    /// Defaults to local index or web, news, github and hackernews in external mode.
    #[serde(default)]
    sources: BTreeSet<Source>,
    #[serde(default)]
    language: String,
}
fn month() -> u32 {
    30
}
fn local() -> String {
    "local".into()
}

#[derive(Serialize, JsonSchema)]
struct Article {
    date: String,
    url: String,
    title: String,
    snippet: String,
    engagement: BTreeMap<Source, BTreeMap<String, i64>>,
}

#[derive(Serialize, JsonSchema, Default)]
struct Comparison {
    articles: usize,
    undated_excluded: usize,
    outside_window: usize,
    engagement: BTreeMap<String, i64>,
    warning: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct Report {
    start: String,
    end: String,
    comparison: BTreeMap<Source, Comparison>,
    timeline: Vec<Article>,
    trends: BTreeMap<String, usize>,
    insufficient_period: bool,
    verification: Option<Verification>,
    note: String,
}

#[derive(Serialize, JsonSchema)]
struct Verification {
    claim: String,
    exact_mentions: Vec<String>,
    verdict: String,
}

#[tool_router(router=recent_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Collect dated sources with engagement. External requests require mode external.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn research_sources(
        &self,
        Parameters(args): Parameters<Recent>,
    ) -> Result<Json<Report>, String> {
        self.collect_recent(args, false).await
    }
    #[tool(
        description = "Compare source coverage and engagement totals by metric. Defaults to local.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn compare_sources(
        &self,
        Parameters(args): Parameters<Recent>,
    ) -> Result<Json<Report>, String> {
        self.collect_recent(args, false).await
    }
    #[tool(
        description = "List distinct articles in chronological order with citations. Defaults to local.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_timeline(
        &self,
        Parameters(args): Parameters<Recent>,
    ) -> Result<Json<Report>, String> {
        self.collect_recent(args, false).await
    }
    #[tool(
        description = "Count distinct sampled articles per UTC day. Defaults to local.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_trends(
        &self,
        Parameters(args): Parameters<Recent>,
    ) -> Result<Json<Report>, String> {
        self.collect_recent(args, false).await
    }
    #[tool(
        description = "Find exact mentions of a claim in dated evidence for review. Does not infer truth. Defaults to local.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn verify_claim(
        &self,
        Parameters(args): Parameters<Recent>,
    ) -> Result<Json<Report>, String> {
        self.collect_recent(args, true).await
    }
}

impl McpServer {
    async fn collect_recent(&self, mut args: Recent, verify: bool) -> Result<Json<Report>, String> {
        use Source::*;
        if !(1..=365).contains(&args.days) || !matches!(args.mode.as_str(), "local" | "external") {
            return Err("expected days 1..365 and mode local or external".into());
        }
        if args.sources.is_empty() {
            args.sources = if args.mode == "local" {
                BTreeSet::from([Local])
            } else {
                BTreeSet::from([Web, News, Github, Hackernews])
            };
        }
        if args
            .sources
            .iter()
            .any(|s| (*s == Local) != (args.mode == "local"))
        {
            return Err("sources conflict with mode".into());
        }
        let search: SearchArgs = serde_json::from_value(
            json!({"query":args.query,"mode":args.mode,"language":args.language}),
        )
        .map_err(|e| e.to_string())?;
        let (mut request, _) = self.build_request(search)?;
        request.time_range = Some(match args.days {
            1 => TimeRange::Day,
            2..=7 => TimeRange::Week,
            8..=30 => TimeRange::Month,
            _ => TimeRange::Year,
        });
        request.query.time_range = request.time_range;
        if request.query.specific
            || request.query.external_bang.is_some()
            || request.query.redirect_to_first_result
        {
            return Err("use sources instead of bangs".into());
        }
        let end = Utc::now().date_naive();
        let start = end - chrono::Duration::days(i64::from(args.days) - 1);
        let mut comparison = BTreeMap::new();
        let mut articles = BTreeMap::<String, Article>::new();
        let batches = futures::future::join_all(
            args.sources
                .iter()
                .map(|&source| self.recent_batch(source, request.clone(), start)),
        )
        .await;
        for (source, (results, warning)) in args.sources.into_iter().zip(batches) {
            let stats = comparison.entry(source).or_insert_with(Comparison::default);
            stats.warning = warning;
            for hit in results {
                let Some(date) = hit.published_date.as_deref().and_then(parse_date) else {
                    stats.undated_excluded += 1;
                    continue;
                };
                if !(start..=end).contains(&date) {
                    stats.outside_window += 1;
                    continue;
                }
                let url = if source == Hackernews
                    && url::Url::parse(&hit.content).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https") && url.host().is_some()
                    }) {
                    &hit.content
                } else {
                    &hit.url
                };
                let article = articles.entry(dedup_key(url)).or_insert_with(|| Article {
                    date: date.to_string(),
                    url: url.clone(),
                    title: truncate_chars(&hit.title, 180).0,
                    snippet: truncate_chars(&hit.content, 300).0,
                    engagement: BTreeMap::new(),
                });
                if article.engagement.contains_key(&source) {
                    continue;
                }
                if date.to_string() < article.date {
                    article.date = date.to_string()
                }
                stats.articles += 1;
                let metrics = article.engagement.entry(source).or_default();
                for name in [
                    "stars", "comments", "points", "views", "likes", "reposts", "score",
                ] {
                    if let Some(n) = hit.metadata.get(name).and_then(|s| s.parse::<i64>().ok()) {
                        metrics.insert(name.into(), n);
                        let total = stats.engagement.entry(name.into()).or_default();
                        *total = total.saturating_add(n);
                    }
                }
            }
            if stats.articles == 0 && stats.warning.is_none() {
                stats.warning = Some("no_dated_evidence".into())
            }
        }
        let mut timeline: Vec<_> = articles.into_values().collect();
        timeline.sort_by(|a, b| a.date.cmp(&b.date));
        let mut trends = BTreeMap::new();
        for a in &timeline {
            *trends.entry(a.date.clone()).or_default() += 1
        }
        let verification = verify.then(|| {
            let claim = args.query.trim().to_lowercase();
            let exact_mentions: Vec<_> = timeline
                .iter()
                .filter(|a| {
                    a.title.to_lowercase().contains(&claim)
                        || a.snippet.to_lowercase().contains(&claim)
                })
                .map(|a| a.url.clone())
                .collect();
            Verification {
                claim: args.query,
                verdict: if exact_mentions.is_empty() {
                    "insufficient_evidence"
                } else {
                    "needs_review"
                }
                .into(),
                exact_mentions,
            }
        });
        self.remember(timeline.iter().map(|a| a.url.clone()));
        Ok(Json(Report {
            start: start.to_string(),
            end: end.to_string(),
            comparison,
            insufficient_period: trends.len() < 2,
            timeline,
            trends,
            verification,
            note: UNTRUSTED.into(),
        }))
    }

    async fn recent_batch(
        &self,
        source: Source,
        mut request: SearchRequest,
        start: NaiveDate,
    ) -> (Vec<SearchResult>, Option<String>) {
        use Source::*;
        if source != Local && self.searcher.is_local_only() {
            return (Vec::new(), Some("external_disabled".into()));
        }
        if matches!(source, Reddit | Youtube | X) {
            return match social(source, &request.query.raw, start).await {
                Ok(items) if source == X && (Utc::now().date_naive() - start).num_days() >= 7 => {
                    (items, Some("recent_window_only".into()))
                }
                Ok(items) => (items, None),
                Err(reason) => (vec![], Some(reason.into())),
            };
        }
        if source != Local {
            for engine in self.searcher.registry.iter() {
                let meta = engine.meta();
                let matches = match source {
                    Github => meta.engine_id == "github",
                    Hackernews => meta.engine_id == "hackernews",
                    Web | News => {
                        !matches!(meta.engine_id.as_str(), "github" | "hackernews")
                            && meta.categories.iter().any(|c| {
                                crate::categories::normalize(c)
                                    == if source == News { "news" } else { "general" }
                            })
                    }
                    _ => false,
                };
                if matches && !request.disabled_engines.contains(&meta.name) {
                    request.engines.push(meta.name.clone())
                }
            }
            if request.engines.is_empty() {
                return (vec![], Some("not_configured".into()));
            }
            request.strict_engines = true;
        }
        request.max_results = Some(10);
        let response = self.searcher.search(request).await;
        let warning = response.error.or_else(|| {
            (!response.unresponsive_engines.is_empty()).then(|| "engine_unavailable".into())
        });
        (response.results, warning)
    }
}

fn parse_date(raw: &str) -> Option<NaiveDate> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .or_else(|_| chrono::DateTime::parse_from_rfc2822(raw))
        .map(|t| t.to_utc().date_naive())
        .ok()
        .or_else(|| raw.parse().ok())
}

async fn social(
    source: Source,
    query: &str,
    start: NaiveDate,
) -> Result<Vec<SearchResult>, &'static str> {
    use Source::*;
    let (key, url) = match source {
        Reddit => ("XYZ_REDDIT_TOKEN", "https://oauth.reddit.com/search"),
        Youtube => (
            "XYZ_YOUTUBE_API_KEY",
            "https://www.googleapis.com/youtube/v3/search",
        ),
        X => (
            "XYZ_X_BEARER_TOKEN",
            "https://api.x.com/2/tweets/search/recent",
        ),
        _ => unreachable!(),
    };
    let token = std::env::var(key)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .ok_or("missing_credentials")?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("XYZSearch/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| "client_error")?;
    let req = client.get(url);
    let req = match source {
        Reddit => req
            .bearer_auth(token)
            .query(&[("q", query), ("sort", "new"), ("limit", "10")]),
        Youtube => req.header("X-Goog-Api-Key", token).query(&[
            ("q", query),
            ("part", "snippet"),
            ("type", "video"),
            ("order", "date"),
            ("maxResults", "10"),
            ("publishedAfter", &format!("{start}T00:00:00Z")),
        ]),
        X => req.bearer_auth(token).query(&[
            ("query", query),
            ("tweet.fields", "created_at,public_metrics"),
            ("max_results", "10"),
        ]),
        _ => unreachable!(),
    };
    let mut response = req.send().await.map_err(|_| "provider_unavailable")?;
    match response.status().as_u16() {
        200 => (),
        401 | 403 => return Err("authentication_or_access_denied"),
        429 => return Err("rate_limited"),
        _ => return Err("provider_error"),
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "provider_error")? {
        if body.len() + chunk.len() > 1024 * 1024 {
            return Err("response_too_large");
        }
        body.extend_from_slice(&chunk);
    }
    let data: Value = serde_json::from_slice(&body).map_err(|_| "invalid_response")?;
    let items = match source {
        Reddit => &data["data"]["children"],
        Youtube => &data["items"],
        X if data["meta"]["result_count"] == 0 => return Ok(vec![]),
        X => &data["data"],
        _ => unreachable!(),
    };
    Ok(items
        .as_array()
        .ok_or("invalid_response")?
        .iter()
        .take(10)
        .filter_map(|row| social_item(source, row))
        .collect())
}

fn social_item(source: Source, row: &Value) -> Option<SearchResult> {
    let mut hit = SearchResult::default();
    match source {
        Source::Reddit => {
            let p = &row["data"];
            hit.url = format!(
                "https://www.reddit.com/{}",
                p["permalink"].as_str()?.strip_prefix('/')?
            );
            hit.title = p["title"].as_str()?.into();
            hit.content = p["selftext"].as_str().unwrap_or_default().into();
            hit.published_date =
                chrono::DateTime::from_timestamp(p["created_utc"].as_f64()? as i64, 0)
                    .map(|d| d.to_rfc3339());
            hit.metadata.insert("score".into(), p["score"].to_string());
            hit.metadata
                .insert("comments".into(), p["num_comments"].to_string());
        }
        Source::Youtube => {
            hit.url = format!(
                "https://www.youtube.com/watch?v={}",
                row["id"]["videoId"].as_str()?
            );
            hit.title = row["snippet"]["title"].as_str()?.into();
            hit.content = row["snippet"]["description"]
                .as_str()
                .unwrap_or_default()
                .into();
            hit.published_date = Some(row["snippet"]["publishedAt"].as_str()?.into());
        }
        Source::X => {
            hit.url = format!("https://x.com/i/status/{}", row["id"].as_str()?);
            hit.title = row["text"].as_str()?.into();
            hit.published_date = Some(row["created_at"].as_str()?.into());
            for (name, key) in [
                ("likes", "like_count"),
                ("comments", "reply_count"),
                ("reposts", "retweet_count"),
            ] {
                hit.metadata
                    .insert(name.into(), row["public_metrics"][key].to_string());
            }
        }
        _ => return None,
    }
    Some(hit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{EngineConfig, Settings};
    use rmcp::model::CallToolRequestParams;

    #[test]
    fn social_links_dates_and_distinct_metrics() {
        let reddit=social_item(Source::Reddit,&json!({"data":{"title":"News","permalink":"/r/news/a","created_utc":1704067200,"score":12,"num_comments":3}})).unwrap();
        assert_eq!(reddit.url, "https://www.reddit.com/r/news/a");
        assert_eq!(reddit.metadata["comments"], "3");
        assert_eq!(
            reddit.published_date.as_deref(),
            Some("2024-01-01T00:00:00+00:00")
        );
        let youtube=social_item(Source::Youtube,&json!({"id":{"videoId":"abc"},"snippet":{"title":"News","publishedAt":"2024-01-02T00:00:00Z"}})).unwrap();
        assert_eq!(youtube.url, "https://www.youtube.com/watch?v=abc");
        let post=social_item(Source::X,&json!({"id":"123","text":"News","created_at":"2024-01-01T00:00:00Z","public_metrics":{"like_count":42}})).unwrap();
        assert_eq!(post.metadata["likes"], "42");
        assert_eq!(post.url, "https://x.com/i/status/123");
    }

    #[tokio::test]
    async fn recent_tools_compare_dated_articles_over_mcp() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut engine = EngineConfig::new("forum", "discourse", "forum", &["general", "news"]);
        engine.base_url = Some(format!("http://{}", listener.local_addr().unwrap()));
        let today = Utc::now().date_naive();
        let yesterday = today.pred_opt().unwrap();
        let feed = json!({
            "topics":[{"id":1,"title":"Rust updates","created_at":today.to_string()},
                      {"id":2,"title":"Rust news","created_at":yesterday.to_string()},
                      {"id":3,"title":"Rust archived","created_at":"2000-01-01"},
                      {"id":4,"title":"Rust undated"}],
            "posts":[{"id":1,"topic_id":1},{"id":2,"topic_id":2},{"id":3,"topic_id":3},{"id":4,"topic_id":4}]
        });
        let app = axum::Router::new().route(
            "/search.json",
            axum::routing::get(move || async move { axum::Json(feed) }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut settings = Settings::defaults();
        settings.engines = vec![engine];
        settings.search.local_index_path.clear();
        settings.search.wikipedia_index_path.clear();
        settings.search.embedding_url.clear();
        let mut server = McpServer::new(Arc::new(Searcher::new(settings).unwrap())).unwrap();
        server.tool_router = McpServer::profile_router("full").unwrap();
        let (a, b) = tokio::io::duplex(65536);
        tokio::spawn(async move { server.serve(a).await.unwrap().waiting().await.unwrap() });
        let client = ().serve(b).await.unwrap();
        for tool in [
            "research_sources",
            "compare_sources",
            "get_timeline",
            "get_trends",
            "verify_claim",
        ] {
            let params = json!({"query":"Rust","mode":"external","sources":["web","news","github"],"days":2});
            let result = client
                .call_tool(
                    CallToolRequestParams::new(tool)
                        .with_arguments(params.as_object().unwrap().clone()),
                )
                .await
                .unwrap();
            let out = result
                .structured_content
                .as_ref()
                .expect("structured evidence");
            assert_eq!(out["comparison"]["github"]["warning"], "not_configured");
            assert_eq!(out["comparison"]["web"]["articles"], 2, "{out}");
            assert_eq!(out["comparison"]["news"]["undated_excluded"], 1);
            assert_eq!(out["comparison"]["web"]["outside_window"], 1);
            assert_eq!(out["timeline"].as_array().unwrap().len(), 2);
            assert_eq!(out["timeline"][0]["date"], yesterday.to_string());
            assert_eq!(out["trends"][today.to_string()], 1);
            assert_eq!(out["insufficient_period"], false);
            if tool == "verify_claim" {
                assert_eq!(out["verification"]["verdict"], "needs_review")
            }
        }
        let local = client
            .call_tool(
                CallToolRequestParams::new("research_sources")
                    .with_arguments(json!({"query":"Rust"}).as_object().unwrap().clone()),
            )
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(local["insufficient_period"], true);
        assert!(local["comparison"].get("local").is_some());
    }
}
