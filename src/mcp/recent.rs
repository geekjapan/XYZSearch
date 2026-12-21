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
mod feed;
mod official;
mod policy;
mod reddit;
mod x;
mod youtube;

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
    Egov,
    Worldbank,
    Feed,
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
            Self::Local
            | Self::Web
            | Self::News
            | Self::Github
            | Self::Hackernews
            | Self::Egov
            | Self::Feed
            | Self::Worldbank => None,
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
    /// One to four permitted public feed URLs. Select feed and external mode.
    /// Search terms are matched locally. Linked articles are never requested.
    #[serde(default)]
    #[schemars(length(min = 1, max = 4))]
    feed_urls: Option<Vec<String>>,
    /// For one known YouTube video, request an authorized caption track in this language.
    #[serde(default)]
    caption_language: Option<String>,
    /// Request a bounded comment tree for one known Reddit post.
    #[serde(default)]
    comments: bool,
    /// One Reddit keyword search page by default. Allow a second only when needed.
    #[serde(default = "one_page")]
    #[schemars(range(min = 1, max = 2))]
    reddit_pages: usize,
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
fn one_page() -> usize {
    1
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
    Document(Box<SearchRequest>),
    X(String),
    Youtube {
        ids: BTreeSet<String>,
        caption_language: Option<String>,
    },
    Reddit {
        id: String,
        comments: bool,
    },
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "lowercase")]
enum Details {
    X(x::Post),
    Youtube(youtube::Video),
    Reddit(reddit::Post),
}

struct Item {
    hit: SearchResult,
    feed_sources: Vec<feed::Citation>,
    details: Option<Details>,
}

impl From<SearchResult> for Item {
    fn from(hit: SearchResult) -> Self {
        Self {
            hit,
            details: None,
            feed_sources: Vec::new(),
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct Article {
    evidence: Evidence,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    feed_sources: Vec<feed::Citation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Details>,
    date: String,
    source_dates: BTreeMap<Source, String>,
    url: String,
    title: String,
    snippet: String,
    engagement: BTreeMap<Source, BTreeMap<String, i64>>,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
pub(super) struct Window {
    #[serde(serialize_with = "iso_date")]
    #[schemars(with = "String")]
    start: NaiveDate,
    #[serde(serialize_with = "iso_date")]
    #[schemars(with = "String")]
    end: NaiveDate,
}

fn iso_date<S: serde::Serializer>(date: &NaiveDate, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(date)
}

/// Only count an exact mention in material that the caller has found eligible.
pub(super) fn exact_mention(text: &str, lowercase_claim: &str) -> bool {
    !lowercase_claim.is_empty() && text.to_lowercase().contains(lowercase_claim)
}

impl Window {
    pub(super) fn observe(window: &mut Option<Self>, date: NaiveDate) {
        let dates = window.get_or_insert(Self {
            start: date,
            end: date,
        });
        dates.start = dates.start.min(date);
        dates.end = dates.end.max(date);
    }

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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    feeds: Vec<feed::Coverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    omitted_by_limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ambiguous_omitted: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    estimated_quota_units: Option<usize>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    unavailable: BTreeMap<String, Reason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit_remaining: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_seconds: Option<u64>,
    articles: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    records: Option<usize>,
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    official_records: Vec<official::Record>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    undated_videos: Vec<youtube::UndatedVideo>,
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
        if !(1..=reddit::MAX_PAGES).contains(&args.reddit_pages)
            || args.reddit_pages > 1
                && (!args.sources.contains(&Source::Reddit) || !args.lookup.is_empty())
        {
            return Err("reddit_pages must be 1 or 2 for Reddit keyword search".into());
        }
        if args.comments && (args.lookup.is_empty() || !args.sources.contains(&Source::Reddit)) {
            return Err("comments requires lookup of a Reddit post".into());
        }
        if let Some(language) = &args.caption_language
            && (args.lookup.is_empty()
                || !args.sources.contains(&Source::Youtube)
                || !youtube::language_tag(language))
        {
            return Err("caption_language requires a language tag and one YouTube video".into());
        }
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
            if let Some(&source) = args.sources.first()
                && source.official_engine().is_some()
            {
                return self.document_lookup(source, &args.lookup);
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
                        Provider::Reddit => social::reddit_id(raw),
                        Provider::Youtube => social::youtube_id(raw),
                    };
                    id.or_else(|| {
                        social::classify(raw)
                            .filter(|link| {
                                link.provider == provider
                                    && matches!(link.kind, social::Kind::Post | social::Kind::Video)
                            })
                            .and_then(|link| link.id)
                    })
                    .ok_or("invalid provider ID or URL")
                })
                .collect::<Result<BTreeSet<_>, _>>()?;
            return match provider {
                Provider::Youtube if args.caption_language.is_none() || ids.len() == 1 => {
                    Ok(Plan::Youtube {
                        ids,
                        caption_language: args.caption_language.clone(),
                    })
                }
                Provider::X if ids.len() == 1 => Ok(Plan::X(ids.into_iter().next().unwrap())),
                Provider::Reddit if ids.len() == 1 => Ok(Plan::Reddit {
                    id: ids.into_iter().next().unwrap(),
                    comments: args.comments,
                }),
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
        let feed_urls = feed::validate(&args)?;
        let plan = self.plan_recent(&args, verify)?;
        let lookup = !matches!(plan, Plan::Search(_));
        let end = Utc::now().date_naive();
        let start = end - chrono::Duration::days(i64::from(args.days) - 1);
        let requested = Window { start, end };
        let mut comparison = BTreeMap::new();
        let mut articles = BTreeMap::<String, Article>::new();
        let mut undated_videos = Vec::new();
        let mut official_records = Vec::new();
        let documents_only = args.sources.iter().all(|s| s.official_engine().is_some());
        let batches = futures::future::join_all(args.sources.iter().map(|&source| {
            let plan = plan.clone();
            let feed_urls = &feed_urls;
            let page_limit = if source == Reddit {
                args.reddit_pages
            } else {
                1
            };
            async move {
                let timer = std::time::Instant::now();
                let window = requested.for_source(source);
                let (results, mut stats) = self
                    .recent_batch(source, plan, window, page_limit, feed_urls)
                    .await;
                stats.elapsed_ms = timer.elapsed().as_millis() as u64;
                (results, stats, window)
            }
        }))
        .await;
        for (source, (results, mut stats, window)) in args.sources.into_iter().zip(batches) {
            if source.official_engine().is_some() {
                official::collect(source, results, &mut stats, &mut official_records);
                comparison.insert(source, stats);
                continue;
            }
            let mut observed = None::<Window>;
            let returned = results.len();
            for Item {
                hit,
                details,
                feed_sources,
            } in results
            {
                let Some(date) = hit.published_date.as_deref().and_then(parse_date) else {
                    if let Some(Details::Youtube(video)) = details {
                        undated_videos.push(youtube::UndatedVideo::new(hit, video));
                    }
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
                    Feed if hit.content.is_empty() => Evidence::FeedMetadata,
                    Feed => Evidence::FeedSummary,
                    _ => Evidence::SearchSnippet,
                };
                let key = feed::article_key(&articles, url, &feed_sources);
                let incoming = Article {
                    feed_sources,
                    date: date.to_string(),
                    source_dates: BTreeMap::new(),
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
                let article = match articles.entry(key) {
                    std::collections::btree_map::Entry::Vacant(entry) => entry.insert(incoming),
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        let current = entry.into_mut();
                        current.feed_sources.extend(incoming.feed_sources);
                        if source.provider().is_some() && current.details.is_none() {
                            current.evidence = incoming.evidence;
                            current.details = incoming.details;
                            current.url = incoming.url;
                            current.title = incoming.title;
                            current.snippet = incoming.snippet;
                        }
                        current
                    }
                };
                if article.engagement.contains_key(&source) {
                    continue;
                }
                let source_date = article
                    .source_dates
                    .entry(source)
                    .or_insert_with(|| date.to_string());
                if *source_date < article.date {
                    article.date.clone_from(source_date);
                }
                Window::observe(&mut observed, date);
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
        for a in timeline
            .iter()
            .filter(|article| !article.engagement.contains_key(&Youtube))
        {
            *trends.entry(a.date.clone()).or_default() += 1
        }
        let verification = verify.then(|| {
            let claim = args.query.trim().to_lowercase();
            let exact_mentions: Vec<_> = timeline
                .iter()
                .filter_map(|article| match &article.details {
                    Some(Details::Youtube(video)) => video.mention(&claim),
                    _ if !matches!(
                        article.evidence,
                        Evidence::UrlOnly | Evidence::FeedMetadata | Evidence::FeedSummary
                    ) && (exact_mention(&article.title, &claim)
                        || exact_mention(&article.snippet, &claim)) =>
                    {
                        Some(article.url.clone())
                    }
                    _ => None,
                })
                .chain(
                    official_records
                        .iter()
                        .filter_map(|record| record.mention(&claim)),
                )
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
                    article.engagement.keys().any(|source| *source != Feed)
                        && article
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
            official_records,
            undated_videos,
            trends,
            verification,
            count_scope: if documents_only {
                "official_records"
            } else if lookup {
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
        window: Window,
        page_limit: usize,
        feed_urls: &[url::Url],
    ) -> (Vec<Item>, Comparison) {
        use Source::*;
        let mut stats = Comparison {
            operation: if matches!(plan, Plan::Search(_)) {
                "search"
            } else {
                "lookup"
            },
            usage: if matches!(plan, Plan::Youtube { .. }) {
                Some("videos_list_quota")
            } else {
                source.provider().map(Provider::usage)
            },
            estimated_quota_units: (source == Youtube).then_some(0),
            requests: Some(0),
            page_limit,
            ..Comparison::default()
        };
        if source == Feed
            && let Plan::Search(request) = &plan
        {
            return self
                .feed_batch(feed_urls, &request.query.raw, window, stats)
                .await;
        }
        if source != Local && self.searcher.is_local_only() {
            stats.warning = Some(Reason::ExternalDisabled);
            return (Vec::new(), stats);
        }
        if let Some(provider) = source.provider() {
            let results = match self.api(provider, &mut stats) {
                Err(reason) => Err(reason),
                Ok(mut api) => match &plan {
                    Plan::Search(request) => api.search(&request.query.raw, window.start).await,
                    Plan::Youtube {
                        ids,
                        caption_language,
                    } => match self.caption_request(caption_language.as_deref()) {
                        Ok(captions) => api.youtube_lookup(ids, captions).await,
                        Err(reason) => Err(reason),
                    },
                    Plan::Document(_) => Err(Reason::InvalidResponse),
                    Plan::X(id) => api.x_posts(x::Request::Lookup(id)).await,
                    Plan::Reddit { id, comments } => api.reddit_lookup(id, *comments).await,
                },
            };
            return match results {
                Ok(items) => {
                    stats.pages = stats.pages.max(1);
                    (items, stats)
                }
                Err(reason) => {
                    stats.warning = Some(reason);
                    (vec![], stats)
                }
            };
        }
        let (Plan::Search(mut request) | Plan::Document(mut request)) = plan else {
            unreachable!()
        };
        if source.official_engine().is_some() {
            request.time_range = None;
            request.query.time_range = None;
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
                    _ => source.official_engine() == Some(meta.engine_id.as_str()),
                };
                if matches && !request.disabled_engines.contains(&meta.name) {
                    request.engines.push(meta.name.clone());
                    if source.official_engine().is_some() {
                        break;
                    }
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

fn parse_timestamp(raw: &str) -> Option<chrono::DateTime<Utc>> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .or_else(|_| chrono::DateTime::parse_from_rfc2822(raw))
        .map(|t| t.to_utc())
        .ok()
}

fn parse_date(raw: &str) -> Option<NaiveDate> {
    parse_timestamp(raw)
        .map(|t| t.date_naive())
        .or_else(|| raw.parse().ok())
}

impl api::Api<'_> {
    async fn search(&mut self, query: &str, start: NaiveDate) -> Result<Vec<Item>, Reason> {
        use Provider::*;
        match self.provider {
            Reddit => self.reddit_search(query).await,
            Youtube => self.youtube_search(query, start).await,
            X => self.x_posts(x::Request::Search { query, start }).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{EngineConfig, Settings};
    use rmcp::model::CallToolRequestParams;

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
