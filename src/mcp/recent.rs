// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::results::{
    SearchResult, dedup_key,
    social::{self, Evidence},
};
use crate::settings::ResearchProvider as Provider;
use chrono::{NaiveDate, Utc};
pub(super) use policy::{Capability, Discovery, Providers};
use policy::{Reason, SEARCH_LIMIT, TIMEOUT_SECONDS};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod api;
mod policy;
mod x;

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

impl Source {
    fn provider(self) -> Option<Provider> {
        match self {
            Self::X => Some(Provider::X),
            Self::Reddit => Some(Provider::Reddit),
            Self::Youtube => Some(Provider::Youtube),
            Self::Local | Self::Web | Self::News | Self::Github | Self::Hackernews => None,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Recent {
    /// Required for search and claim verification. Omit for ID lookup.
    #[serde(default, alias = "claim", alias = "question")]
    query: String,
    /// Known IDs or public URLs of one explicitly selected provider. No keyword search.
    #[serde(default)]
    #[schemars(length(max = 10))]
    lookup: Vec<String>,
    /// UTC calendar days including today, default 30. Does not filter known IDs.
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

#[derive(Clone)]
enum Plan {
    Search(Box<SearchRequest>),
    X(String),
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "lowercase")]
enum Details {
    X(x::Post),
}

struct Item {
    hit: SearchResult,
    details: Option<Details>,
}

impl From<SearchResult> for Item {
    fn from(hit: SearchResult) -> Self {
        Self { hit, details: None }
    }
}

#[derive(Serialize, JsonSchema)]
struct Article {
    evidence: Evidence,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Details>,
    date: String,
    url: String,
    title: String,
    snippet: String,
    engagement: BTreeMap<Source, BTreeMap<String, i64>>,
}

#[derive(Clone, Copy)]
struct Window {
    start: NaiveDate,
    end: NaiveDate,
}

impl Window {
    fn for_source(self, source: Source) -> Self {
        let Some(provider) = source.provider() else {
            return self;
        };
        let first = self.end - chrono::Duration::days(i64::from(provider.max_search_days() - 1));
        Self {
            start: self.start.max(first),
            ..self
        }
    }
}

#[derive(Serialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Empty,
    Ok,
    Partial,
    Error,
}

#[derive(Serialize, JsonSchema, Default)]
struct Comparison {
    operation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit_remaining: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_seconds: Option<u64>,
    articles: usize,
    undated_excluded: usize,
    outside_window: usize,
    engagement: BTreeMap<String, i64>,
    warning: Option<Reason>,
    status: Status,
    requests: Option<usize>,
    elapsed_ms: u64,
    pages: usize,
    page_limit: usize,
    has_more: bool,
    effective_start: Option<String>,
    effective_end: Option<String>,
    observed_start: Option<String>,
    observed_end: Option<String>,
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
    count_scope: &'static str,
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
    fn plan_recent(&self, args: &Recent, verify: bool) -> Result<Plan, String> {
        if !args.lookup.is_empty() {
            if args.sources.len() != 1
                || args.lookup.len() > SEARCH_LIMIT
                || args.mode != "external"
            {
                return Err("lookup requires one external provider and at most ten inputs".into());
            }
            check_query_length(&args.query)?;
            if verify && args.query.trim().is_empty() {
                return Err("verify_claim needs a non-empty query".into());
            }
            if !verify && !args.query.trim().is_empty() {
                return Err("use query with lookup only to verify a claim".into());
            }
            let provider = args
                .sources
                .first()
                .and_then(|source| source.provider())
                .ok_or("lookup requires an official provider")?;
            let ids = args
                .lookup
                .iter()
                .map(|raw| {
                    if raw.len() > 2048 {
                        return Err("lookup value too long");
                    }
                    let id = match provider {
                        Provider::X => social::x_id(raw),
                        _ => None,
                    };
                    id.or_else(|| {
                        social::classify(raw)
                            .filter(|link| link.provider == provider)
                            .and_then(|link| link.id)
                    })
                    .ok_or("invalid provider ID or URL")
                })
                .collect::<Result<BTreeSet<_>, _>>()?;
            return match provider {
                Provider::X if ids.len() == 1 => Ok(Plan::X(ids.into_iter().next().unwrap())),
                _ => Err("unsupported provider lookup or too many distinct IDs".into()),
            };
        }
        if args
            .sources
            .iter()
            .any(|source| source.provider().is_some())
            && url::Url::parse(args.query.trim())
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
        {
            return Err("use lookup for a known post or video URL".into());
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
        Ok(Plan::Search(Box::new(request)))
    }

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
        let plan = self.plan_recent(&args, verify)?;
        let lookup = !matches!(plan, Plan::Search(_));
        let end = Utc::now().date_naive();
        let start = end - chrono::Duration::days(i64::from(args.days) - 1);
        let requested = Window { start, end };
        let mut comparison = BTreeMap::new();
        let mut articles = BTreeMap::<String, Article>::new();
        let batches = futures::future::join_all(args.sources.iter().map(|&source| {
            let plan = plan.clone();
            async move {
                let timer = std::time::Instant::now();
                let window = requested.for_source(source);
                let (results, mut stats) = self.recent_batch(source, plan, window.start).await;
                stats.elapsed_ms = timer.elapsed().as_millis() as u64;
                (results, stats, window)
            }
        }))
        .await;
        for (source, (results, mut stats, window)) in args.sources.into_iter().zip(batches) {
            let mut observed = None::<Window>;
            let returned = results.len();
            for Item { hit, details } in results {
                let Some(date) = hit.published_date.as_deref().and_then(parse_date) else {
                    stats.undated_excluded += 1;
                    continue;
                };
                if !lookup && !(window.start..=window.end).contains(&date) {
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
                let evidence = match source {
                    X => Evidence::ProviderBody,
                    Youtube => Evidence::ProviderMetadata,
                    Reddit if hit.content.is_empty() => Evidence::ProviderMetadata,
                    Reddit => Evidence::ProviderBody,
                    _ if social::classify(url).is_some() => Evidence::UrlOnly,
                    _ => Evidence::SearchSnippet,
                };
                let mut incoming = Article {
                    date: date.to_string(),
                    url: url.clone(),
                    title: if source == X {
                        hit.title.clone()
                    } else {
                        truncate_chars(&hit.title, 180).0
                    },
                    snippet: truncate_chars(&hit.content, 300).0,
                    engagement: BTreeMap::new(),
                    evidence,
                    details,
                };
                let article = match articles.entry(dedup_key(url)) {
                    std::collections::btree_map::Entry::Vacant(entry) => entry.insert(incoming),
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        if source.provider().is_some() && entry.get().details.is_none() {
                            incoming.engagement = std::mem::take(&mut entry.get_mut().engagement);
                            entry.insert(incoming);
                        }
                        entry.into_mut()
                    }
                };
                if article.engagement.contains_key(&source) {
                    continue;
                }
                if date.to_string() < article.date {
                    article.date = date.to_string()
                }
                let dates = observed.get_or_insert(Window {
                    start: date,
                    end: date,
                });
                dates.start = dates.start.min(date);
                dates.end = dates.end.max(date);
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
            if let Some(dates) = observed {
                stats.observed_start = Some(dates.start.to_string());
                stats.observed_end = Some(dates.end.to_string());
            }
            if !lookup && (stats.warning.is_none() || stats.pages > 0) {
                stats.effective_start = Some(window.start.to_string());
                stats.effective_end = Some(window.end.to_string());
            }
            stats.status = match (stats.articles, stats.warning.is_some()) {
                (0, true) => Status::Error,
                (0, false) => {
                    if returned > 0 || source.provider().is_none() {
                        stats.warning = Some(Reason::NoDatedEvidence);
                    }
                    Status::Empty
                }
                (_, true) => Status::Partial,
                (_, false) => Status::Ok,
            };
            if !lookup && window.start > requested.start && stats.warning.is_none() {
                stats.warning = Some(Reason::RecentWindowOnly);
            }
            comparison.insert(source, stats);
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
                .filter(|a| a.evidence != Evidence::UrlOnly)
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
        self.remember(
            timeline
                .iter()
                .filter(|article| {
                    article
                        .engagement
                        .keys()
                        .all(|source| source.provider().is_none())
                })
                .map(|a| a.url.clone()),
        );
        Ok(Json(Report {
            start: start.to_string(),
            end: end.to_string(),
            comparison,
            insufficient_period: trends.len() < 2,
            timeline,
            trends,
            verification,
            count_scope: if lookup {
                "known_ids"
            } else {
                "distinct_dated_sample"
            },
            note: UNTRUSTED.into(),
        }))
    }

    async fn recent_batch(
        &self,
        source: Source,
        plan: Plan,
        start: NaiveDate,
    ) -> (Vec<Item>, Comparison) {
        use Source::*;
        let mut stats = Comparison {
            operation: if matches!(plan, Plan::Search(_)) {
                "search"
            } else {
                "lookup"
            },
            usage: source.provider().map(Provider::usage),
            requests: Some(0),
            page_limit: 1,
            ..Comparison::default()
        };
        if source != Local && self.searcher.is_local_only() {
            stats.warning = Some(Reason::ExternalDisabled);
            return (Vec::new(), stats);
        }
        if let Some(provider) = source.provider() {
            let results = match self.api(provider, &mut stats) {
                Err(reason) => Err(reason),
                Ok(mut api) => match &plan {
                    Plan::Search(request) => api.search(&request.query.raw, start).await,
                    Plan::X(id) => api.x_posts(x::Request::Lookup(id)).await,
                },
            };
            return match results {
                Ok(items) => {
                    stats.pages = 1;
                    (items, stats)
                }
                Err(reason) => {
                    stats.warning = Some(reason);
                    (vec![], stats)
                }
            };
        }
        let Plan::Search(mut request) = plan else {
            unreachable!()
        };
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
                stats.warning = Some(Reason::NotConfigured);
                return (vec![], stats);
            }
            request.strict_engines = true;
            stats.requests = None;
        }
        request.max_results = Some(SEARCH_LIMIT);
        let response = self.searcher.search(*request).await;
        if response.error.is_some() || !response.unresponsive_engines.is_empty() {
            stats.warning = Some(Reason::EngineUnavailable);
        }
        stats.pages = usize::from(response.error.is_none() || !response.results.is_empty());
        stats.has_more = response.paging;
        (
            response.results.into_iter().map(Item::from).collect(),
            stats,
        )
    }
}

fn parse_date(raw: &str) -> Option<NaiveDate> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .or_else(|_| chrono::DateTime::parse_from_rfc2822(raw))
        .map(|t| t.to_utc().date_naive())
        .ok()
        .or_else(|| raw.parse().ok())
}

impl api::Api<'_> {
    async fn search(&mut self, query: &str, start: NaiveDate) -> Result<Vec<Item>, Reason> {
        use Provider::*;
        let limit = SEARCH_LIMIT.to_string();
        let data = match self.provider {
            Reddit => {
                self.get(
                    "/search",
                    &[("q", query), ("sort", "new"), ("limit", &limit)],
                )
                .await?
            }
            Youtube => {
                self.get(
                    "/youtube/v3/search",
                    &[
                        ("q", query),
                        ("part", "snippet"),
                        ("type", "video"),
                        ("order", "date"),
                        ("maxResults", &limit),
                        ("publishedAfter", &format!("{start}T00:00:00Z")),
                    ],
                )
                .await?
            }
            X => return self.x_posts(x::Request::Search { query, start }).await,
        };
        let (items, next) = if self.provider == Reddit {
            (&data["data"]["children"], &data["data"]["after"])
        } else {
            (&data["items"], &data["nextPageToken"])
        };
        self.stats.has_more = next.as_str().is_some_and(|token| !token.is_empty());
        Ok(items
            .as_array()
            .ok_or(Reason::InvalidResponse)?
            .iter()
            .take(SEARCH_LIMIT)
            .filter_map(|row| social_item(self.provider, row).map(Item::from))
            .collect())
    }
}
fn social_item(source: Provider, row: &Value) -> Option<SearchResult> {
    let mut hit = SearchResult::default();
    match source {
        Provider::Reddit => {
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
        Provider::Youtube => {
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
        Provider::X => return None,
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
        let reddit=social_item(Provider::Reddit,&json!({"data":{"title":"News","permalink":"/r/news/a","created_utc":1704067200,"score":12,"num_comments":3}})).unwrap();
        assert_eq!(reddit.url, "https://www.reddit.com/r/news/a");
        assert_eq!(reddit.metadata["comments"], "3");
        assert_eq!(
            reddit.published_date.as_deref(),
            Some("2024-01-01T00:00:00+00:00")
        );
        let youtube=social_item(Provider::Youtube,&json!({"id":{"videoId":"abc"},"snippet":{"title":"News","publishedAt":"2024-01-02T00:00:00Z"}})).unwrap();
        assert_eq!(youtube.url, "https://www.youtube.com/watch?v=abc");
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

#[cfg(test)]
mod policy_tests;
