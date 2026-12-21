// SPDX-License-Identifier: AGPL-3.0-or-later
//! One page from each explicitly selected public feed. The query stays local.
use super::*;
use crate::content::{SourceKind, source_url};
use crate::fetch::{AcceptLanguage, ConditionalHeaders, FetchError, PageReader, ServedBody};
use crate::mcp::media::{
    ROW_CAP,
    feed::{self, Listing, Record},
};
use std::cmp::Reverse;
use url::Url;

const FEED_LIMIT: usize = 4;

#[derive(Serialize, JsonSchema)]
pub(super) struct Citation {
    source_url: String,
    entry_id: Option<String>,
    language: Option<String>,
    published: String,
    date_basis: &'static str,
    updated: Option<String>,
    scope: &'static str,
    same_origin: bool,
}

#[derive(Default, Serialize, JsonSchema)]
pub(super) struct Coverage {
    discovery_url: String,
    source_url: Option<String>,
    source_kind: Option<SourceKind>,
    retrieved_at: Option<String>,
    restrictions: Option<String>,
    examined: usize,
    deleted: usize,
    superseded: usize,
    has_more: bool,
    warning: Option<Reason>,
    retry_after_seconds: Option<u64>,
}

pub(super) fn validate(args: &Recent) -> Result<Vec<Url>, String> {
    let raw = match (&args.feed_urls, args.sources.contains(&Source::Feed)) {
        (None, false) => return Ok(Vec::new()),
        (Some(urls), true) if (1..=FEED_LIMIT).contains(&urls.len()) && args.lookup.is_empty() => {
            urls
        }
        _ => return Err("select feed with one to four feed_urls and a query".into()),
    };
    let mut urls = Vec::new();
    for value in raw {
        let url = source_url(value)
            .filter(|u| social::classify(u.as_str()).is_none())
            .ok_or("expected a public HTTP(S) feed URL without credentials")?;
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    Ok(urls)
}

impl McpServer {
    pub(super) fn feed_access(&self) -> Result<(), Reason> {
        if self.searcher.is_local_only() {
            return Err(Reason::ExternalDisabled);
        }
        let permitted = |tool: &str| self.tool_router.has_route(tool);
        if !policy::RESEARCH_TOOLS.into_iter().any(permitted)
            || !(permitted("resolve_source") || permitted("get_feed"))
        {
            return Err(Reason::ToolDenied);
        }
        if !self.direct || !self.pages.is_direct() {
            return Err(Reason::AccessDenied);
        }
        Ok(())
    }

    pub(super) async fn feed_batch(
        &self,
        urls: &[Url],
        query: &str,
        window: Window,
        mut stats: Comparison,
    ) -> (Vec<Item>, Comparison) {
        stats.operation = "feed";
        stats.page_limit = urls.len();
        stats.result_limit = Some(SEARCH_LIMIT);
        if let Err(reason) = self.feed_access() {
            stats.warning = Some(reason);
            return (Vec::new(), stats);
        }
        let reader = self
            .pages
            .explicit_read(None)
            .with_renderer(Vec::new(), Default::default());
        let mut candidates = Vec::new();
        for url in urls {
            let mut coverage = Coverage {
                discovery_url: url.to_string(),
                ..Coverage::default()
            };
            *stats.requests.get_or_insert(0) += 1;
            let request = coverage.read(&reader, url, query, window);
            match tokio::time::timeout(std::time::Duration::from_secs(TIMEOUT_SECONDS), request)
                .await
            {
                Ok(Ok(sample)) => {
                    stats.pages += 1;
                    stats.undated_excluded += sample.undated;
                    stats.outside_window += sample.outside;
                    stats.has_more |= coverage.has_more;
                    candidates.extend(sample.items);
                }
                Ok(Err(reason)) => coverage.warning = Some(reason),
                Err(_) => coverage.warning = Some(Reason::Timeout),
            }
            if let Some(reason) = coverage.warning {
                stats.warning.get_or_insert(reason);
            }
            stats.feeds.push(coverage);
        }
        let (mut items, ambiguous) = merge(candidates);
        stats.ambiguous_omitted = Some(ambiguous);
        stats.has_more |= items.len() > SEARCH_LIMIT;
        stats.omitted_by_limit = Some(items.len().saturating_sub(SEARCH_LIMIT));
        items.truncate(SEARCH_LIMIT);
        (items, stats)
    }
}

impl Coverage {
    fn failure(&mut self, error: FetchError) -> Reason {
        if let FetchError::Upstream { status, .. } = &error {
            match status.as_u16() {
                404 => return Reason::NotFound,
                410 => return Reason::Deleted,
                _ => {}
            }
        }
        let message = String::from(error);
        self.retry_after_seconds = crate::crawl::retry_after_secs(&message);
        match crate::crawl::error_kind(&message) {
            "robots" => Reason::RobotsBlocked,
            "challenge" => Reason::Challenge,
            "login_required" => Reason::LoginRequired,
            "rate_limited" => Reason::RateLimited,
            "ssrf" | "access_denied" | "redirect" => Reason::AccessDenied,
            "timeout" => Reason::Timeout,
            "body" if message.contains("body limit") => Reason::ResponseTooLarge,
            _ => Reason::ProviderUnavailable,
        }
    }

    async fn read(
        &mut self,
        reader: &PageReader,
        url: &Url,
        query: &str,
        window: Window,
    ) -> Result<Sample, Reason> {
        let (served, resolved, _, at) = reader
            .served_resolved_with_origin(
                url.as_str(),
                Some(url.into()),
                &AcceptLanguage::default(),
                &ConditionalHeaders::NONE,
            )
            .await
            .map_err(|e| self.failure(e))?;
        let ServedBody::Markup {
            http,
            body,
            x_robots_tag,
            ..
        } = served
        else {
            return Err(Reason::InvalidResponse);
        };
        let base = source_url(&resolved).ok_or(Reason::InvalidResponse)?;
        self.source_url = Some(base.to_string());
        self.retrieved_at = Some(at);
        let directives = crate::crawl::header_directives(
            x_robots_tag.as_deref().unwrap_or_default(),
            crate::crawl::WEB_AGENT,
        );
        self.restrictions = directives.label();
        let mime = http.and_then(|h| h.content_type).unwrap_or_default();
        let query = query.to_lowercase();
        let (kind, sample) = crate::content::run_parser(move || {
            let mime = mime
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let kind = crate::content::feed_kind(&body, &mime).ok_or(Reason::InvalidResponse)?;
            let listing = feed::parse(kind, &body, &base).map_err(|_| Reason::InvalidResponse)?;
            Ok((
                kind,
                Sample::collect(listing, &base, &query, window, directives),
            ))
        })
        .await
        .map_err(|_| Reason::ProviderUnavailable)??;
        self.source_kind = Some(kind);
        self.examined = sample.examined;
        self.deleted = sample.deleted;
        self.superseded = sample.superseded;
        self.has_more = sample.has_more;
        Ok(sample)
    }
}

#[derive(Default)]
struct Sample {
    examined: usize,
    superseded: usize,
    deleted: usize,
    has_more: bool,
    outside: usize,
    undated: usize,
    items: Vec<Candidate>,
}

struct Candidate {
    hit: SearchResult,
    citation: Citation,
    date: NaiveDate,
    revision: Option<chrono::DateTime<Utc>>,
}

fn edition(language: Option<&str>) -> Option<&str> {
    language?
        .split('-')
        .next()
        .filter(|code| !matches!(*code, "" | "und" | "zxx" | "mul"))
}

// Preserve day-only precision. An update is never a publication date.
fn citation_date(raw: &str) -> Option<(NaiveDate, String)> {
    if let Some(time) = parse_timestamp(raw) {
        return Some((
            time.date_naive(),
            time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
        ));
    }
    let date = raw.parse::<NaiveDate>().ok()?;
    Some((date, date.to_string()))
}

fn revision(entry: &Record) -> Option<chrono::DateTime<Utc>> {
    parse_timestamp(&entry.updated).or_else(|| {
        Some(
            entry
                .updated
                .parse::<NaiveDate>()
                .ok()?
                .and_hms_opt(0, 0, 0)?
                .and_utc(),
        )
    })
}

fn excerpt(raw: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if raw.contains('<') || raw.contains('&') {
        let Ok(html) = crate::content::parse_html(raw) else {
            return String::new();
        };
        return truncate_chars(&crate::content::main_text(&html), limit).0;
    }
    truncate_chars(raw.trim(), limit).0
}

impl Sample {
    fn collect(
        listing: Listing,
        base: &Url,
        query: &str,
        window: Window,
        directives: crate::crawl::Directives,
    ) -> Self {
        let mut sample = Self {
            examined: listing.entries.len().min(ROW_CAP),
            deleted: listing.deleted,
            has_more: listing.has_more,
            ..Self::default()
        };
        // Opaque IDs are scoped to this feed and this edition. Resolve revisions
        // before filtering so a stale, matching title cannot revive old content.
        let mut latest = BTreeMap::new();
        for entry in listing.entries.into_iter().take(ROW_CAP) {
            let language = edition(entry.language.as_deref()).map(str::to_owned);
            let key = if let Some(id) = &entry.entry_id {
                (true, id.clone(), language)
            } else if let Some(link) = &entry.url {
                (false, dedup_key(link), language)
            } else {
                continue;
            };
            if let Some(existing) = latest.get(&key) {
                sample.superseded += 1;
                if revision(existing) >= revision(&entry) {
                    continue;
                }
            }
            latest.insert(key, entry);
        }
        for entry in latest.into_values() {
            let updated = revision(&entry);
            let Some(url) = entry.url else {
                continue;
            };
            let same_origin = Url::parse(&url).is_ok_and(|link| link.origin() == base.origin());
            let title = excerpt(&entry.title, 180);
            let content = if same_origin && !listing.rdf && social::classify(&url).is_none() {
                excerpt(
                    &entry.summary,
                    directives.max_snippet.unwrap_or(300).min(300),
                )
            } else {
                String::new()
            };
            let text = format!("{title} {content}").to_lowercase();
            if !query.split_whitespace().all(|part| text.contains(part)) {
                continue;
            }
            let Some((date, published)) = citation_date(&entry.published) else {
                sample.undated += 1;
                continue;
            };
            if !(window.start..=window.end).contains(&date) {
                sample.outside += 1;
                continue;
            }
            let citation = Citation {
                source_url: base.to_string(),
                entry_id: entry.entry_id,
                language: entry.language,
                published,
                date_basis: if listing.rdf {
                    "rss_dc_date"
                } else {
                    "feed_entry"
                },
                updated: citation_date(&entry.updated).map(|(_, value)| value),
                scope: if content.is_empty() {
                    "metadata"
                } else {
                    "summary"
                },
                same_origin,
            };
            let hit = SearchResult {
                url,
                title,
                content,
                published_date: Some(date.to_string()),
                ..Default::default()
            };
            sample.items.push(Candidate {
                hit,
                citation,
                date,
                revision: updated,
            });
        }
        sample
    }
}

/// Establish labelled editions first, regardless of who distributed them.
/// A later unlabelled copy cannot replace or arbitrarily choose a translation.
fn merge(mut candidates: Vec<Candidate>) -> (Vec<Item>, usize) {
    candidates.sort_by_key(|c| {
        Reverse((
            edition(c.citation.language.as_deref()).is_some(),
            c.citation.same_origin,
            c.revision,
            c.date,
        ))
    });
    let mut groups = BTreeMap::<String, BTreeMap<Option<String>, Item>>::new();
    let mut ambiguous = 0;
    for Candidate { hit, citation, .. } in candidates {
        let editions = groups.entry(dedup_key(&hit.url)).or_default();
        let key = match edition(citation.language.as_deref()) {
            Some(language) => Some(language.to_owned()),
            None if editions.len() > 1 => {
                ambiguous += 1;
                continue;
            }
            None => editions.keys().next().cloned().flatten(),
        };
        let item = editions.entry(key).or_insert_with(|| Item::from(hit));
        if !item
            .feed_sources
            .iter()
            .any(|source| source.source_url == citation.source_url)
        {
            item.feed_sources.push(citation);
        }
    }
    let mut items: Vec<_> = groups
        .into_values()
        .flat_map(BTreeMap::into_values)
        .collect();
    items.sort_by(|a, b| b.hit.published_date.cmp(&a.hit.published_date));
    (items, ambiguous)
}

pub(super) fn article_key(
    articles: &BTreeMap<String, Article>,
    url: &str,
    citations: &[Citation],
) -> String {
    let key = dedup_key(url);
    if let Some(lang) = citations.first().and_then(|c| c.language.as_deref())
        && articles
            .get(&key)
            .is_some_and(|article| !article.feed_sources.is_empty())
    {
        return format!("{key}\0{lang}");
    }
    key
}
