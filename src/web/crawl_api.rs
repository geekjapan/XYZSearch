//! `/crawl`: a bounded breadth-first crawl of one site.
//!
//! `/map` answers "which pages does this site declare" without fetching
//! them; `/crawl` walks the site: it reads each page with the same checked
//! reader (public destinations only, robots.txt honoured, bounded bodies),
//! follows same-origin links level by level, and returns the readable text
//! plus a content fingerprint per page, so an agent can pull a small site
//! in one request.
//!
//! The walk lives in the web layer because `crate::crawl` holds only pure
//! helpers shared with the standalone crawler. Its bounds keep one caller
//! from fanning out into an unbounded fetch storm: at most
//! [`MAX_CRAWL_PAGES`] pages and [`MAX_CRAWL_DEPTH`] link hops per request,
//! a process-wide semaphore on in-flight fetches, and a hard deadline after
//! which whatever was collected is returned as `truncated`.

use std::collections::BTreeSet;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use futures::stream::{FuturesUnordered, StreamExt};
use serde::Deserialize;
use tokio::time::Instant;
use url::Url;

mod theme_links;
pub(crate) use theme_links::{JobScope, ThemeData};

use super::AppState;
use super::extract_api::{error, flag_enabled, url_argument};
use super::limiter::ClientAddr;
use super::scrape_api::{
    BudgetedPage, Chunking, PageParts, PdfContent, budgeted_response, is_false, token_budget,
};
use crate::content::ContentChunk;
use crate::fetch::PageReader;

/// Most pages one `/crawl` call visits.
pub const MAX_CRAWL_PAGES: usize = 50;
/// Most link hops followed from the seed: 0 reads the seed page alone.
pub const MAX_CRAWL_DEPTH: usize = 3;
/// Page budget when `limit` is absent.
const DEFAULT_CRAWL_PAGES: usize = 10;
/// Per-page markdown bounds, mirroring `read_page`'s 1–20_000 window with a
/// 4_000 default; the MCP constants are private to that module.
const DEFAULT_PAGE_CHARS: usize = 4_000;
const MAX_PAGE_CHARS: usize = 20_000;
/// Whole-request budget: when it fires the crawl returns what it collected.
const CRAWL_DEADLINE: Duration = Duration::from_secs(90);
/// Most `include_paths`/`exclude_paths` patterns per direction: a regex is
/// evaluated for every candidate, so the list itself stays bounded.
const MAX_PATH_PATTERNS: usize = 8;
/// Most memory one compiled path pattern may take; nested repetitions such as
/// `(a{100}){100}` grow far beyond the length of their text. A few Unicode
/// classes such as `\w` already need more than 64 KiB.
const MAX_PATTERN_BYTES: usize = 256 * 1024;
/// Most URLs queued for later levels. Each page may hand the frontier
/// `MAX_PAGE_LINKS` candidates; the queue bound keeps `seen`/`frontier`
/// proportional to the work, not to a link-farm page's markup.
const MAX_FRONTIER_URLS: usize = 10_000;

/// Structured records kept per crawled page — far tighter than
/// `/extract`'s cap since a crawl fans out over many pages.
const MAX_CRAWL_RECORDS: usize = 8;

/// Crawl-level problems a budget-cut report still names, and their length.
const MAX_BUDGETED_ERRORS: usize = 2;
const MAX_BUDGETED_ERROR_CHARS: usize = 160;

/// Pages in flight across all `/crawl` requests: the same process-wide
/// throttle as the page renderer's (`RENDERERS`), so a burst of crawls
/// cannot queue a burst of outbound fetches.
static CRAWL_FETCHES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// Query parameters of `/crawl`.
#[derive(Debug, Deserialize)]
pub struct CrawlParams {
    /// Seed URL; the crawl never leaves its origin.
    pub url: Option<String>,
    /// Most pages to visit; clamped to [`MAX_CRAWL_PAGES`].
    pub limit: Option<usize>,
    /// Link hops followed from the seed; clamped to [`MAX_CRAWL_DEPTH`].
    pub depth: Option<usize>,
    /// Per-page markdown cap in characters.
    pub max_chars: Option<usize>,
    /// `1`/`true`/`on`/`yes` also returns each page's link list.
    pub include_links: Option<String>,
    /// `1`/`true`/`on`/`yes` also extracts each page's structured records
    /// (JSON-LD, tables, definition lists — capped per page).
    pub include_records: Option<String>,
    /// `1`/`true`/`on`/`yes` also returns each page's Markdown as chunks.
    pub include_chunks: Option<String>,
    /// `cl100k_base` (default) or `o200k_base`.
    pub tokenizer: Option<String>,
    /// Bound of the whole serialised answer, 256-64000.
    pub max_tokens: Option<usize>,
    /// Comma-separated regexes a candidate's path must match to be crawled.
    pub include_paths: Option<String>,
    /// Comma-separated regexes barring a candidate's path; they win over
    /// `include_paths`.
    pub exclude_paths: Option<String>,
    /// Explicit Accept-Language preference for every page fetch.
    pub accept_language: Option<String>,
    /// `1`/`true`/`on`/`yes` also queues URLs declared by the site's
    /// sitemaps — orphan pages no link leads to.
    pub include_sitemap: Option<String>,
}

/// One visited page of a `/crawl` answer.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CrawledPage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_source: Option<crate::content::BodySource>,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<crate::content::Visibility>,
    /// Link hops from the seed; the seed itself is 0.
    pub depth: usize,
    /// `ok` with text, or `error` with the reason the page was not read.
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Machine-readable class of `error` (robots/ssrf/timeout/upstream/
    /// redirect/body/fetch) — for retry-or-drop decisions without parsing
    /// the message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<&'static str>,
    /// Seconds the site's numeric `Retry-After` hint asked for — an agent
    /// can schedule its retry without parsing the message text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
    /// When the body was fetched (RFC 3339 UTC); absent for an unread page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    /// `<title>` or `og:title` of the served page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `Last-Modified` of the final response, when the server sent one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// `ETag` of the final response, when the server sent one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// `sha256:` hex of the body the pipeline consumed — detects any
    /// change in what was served, where `fingerprint` only tracks the
    /// readable text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// Declared author (`meta[name=author]` and friends).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Declared publication time (`article:published_time` and friends).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    /// Declared modification time (`article:modified_time` and friends).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    /// Indexing restrictions the page asks for, merged from
    /// `<meta name=robots>` and `X-Robots-Tag` (e.g. `"noindex,nofollow"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub robots: Option<String>,
    /// `rel=next`/`rel=prev` from the `Link:` response header, resolved
    /// against the served URL (RFC 8288 pagination).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
    /// Redirect hops followed to reach `url`; absent when the page was
    /// served directly. Part of the answer's provenance.
    #[serde(skip_serializing_if = "no_redirects")]
    pub redirects: u16,
    /// `pdf` when the served body was a document rather than markup — like
    /// `/scrape`, so a caller can tell an empty `title`/`links` is the
    /// format's nature, not a failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<&'static str>,
    /// The readable text, capped at `max_chars`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    /// Semantic chunks of the capped Markdown when `include_chunks` was set;
    /// offsets are Unicode characters into it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunks: Option<Vec<ContentChunk>>,
    /// The page's same-origin links when `include_links` was set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<String>>,
    /// Fingerprint of the readable text as 16 lowercase hex digits — the
    /// same form `/scrape` returns, so a caller can compare across
    /// endpoints. `null` for an unread page.
    pub fingerprint: Option<String>,
    /// Whether the markdown was cut at `max_chars` or by the token budget.
    pub truncated: bool,
    /// Wall time this page's fetch+analysis took — scrape parity, for
    /// spotting the slow pages of a crawl.
    pub elapsed_ms: u64,
    /// `link[rel=alternate][hreflang]` language variants, resolved against
    /// the served URL — the page's own translations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alternates: Option<std::collections::BTreeMap<String, String>>,
    /// The page's declared language from `<html lang>` — scrape parity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// `meta[name=description]` or `og:description` — scrape parity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `link[rel=canonical]` resolved against the served URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    /// The page's lead image (`og:image` or the social variants) —
    /// scrape parity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Syndication feeds the page advertises — scrape parity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feeds: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<crate::content::SourceLink>,
    /// Structured records when `include_records` was set — JSON-LD,
    /// tables and definition lists, capped at [`MAX_CRAWL_RECORDS`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub records: Option<Vec<crate::extract::Record>>,
}

/// The result of a `/crawl` call.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CrawlReport {
    /// The normalised URL the crawl started from.
    pub seed: String,
    /// Pages in visit order: breadth-first, document order inside a level.
    pub pages: Vec<CrawledPage>,
    /// Whether a bound stopped the crawl while candidates remained: the
    /// deadline fired, or the page limit left the frontier unfetched. The
    /// depth bound is a requested stop, not a truncation.
    pub truncated: bool,
    /// `max_tokens` shortened pages or dropped trailing ones; absent
    /// otherwise.
    #[serde(skip_serializing_if = "is_false")]
    pub truncated_by_budget: bool,
    pub elapsed_ms: u64,
    /// Crawl-level problems, such as the deadline firing. Per-page failures
    /// travel with their page instead.
    pub errors: Vec<String>,
}

/// What a single `/crawl` request lets the engine do.
struct CrawlBounds {
    depth: usize,
    limit: usize,
    max_chars: usize,
    include_links: bool,
    include_records: bool,
    chunking: Option<Chunking>,
    include: Vec<regex::Regex>,
    exclude: Vec<regex::Regex>,
    language: crate::fetch::AcceptLanguage,
    /// Also queue the URLs the site's sitemaps declare — a pure link walk
    /// cannot reach orphan pages nothing links to.
    include_sitemap: bool,
    topic: JobScope,
}

/// One page's outcome: the serialisable entry plus the links the page
/// allows the frontier to follow (already filtered for `rel` and meta
/// directives).
struct PageOutcome {
    page: CrawledPage,
    followable: Vec<String>,
    theme: ThemeData,
}

/// `redirects` stays out of the answer when the page was served directly.
fn no_redirects(hops: &u16) -> bool {
    *hops == 0
}

impl PageOutcome {
    /// A page that could not be read: an error entry, and nothing to follow.
    fn error(url: &str, depth: usize, reason: &str, started: Instant) -> Self {
        Self {
            page: CrawledPage {
                url: url.to_string(),
                depth,
                status: "error",
                error: Some(reason.to_string()),
                error_kind: Some(crate::crawl::error_kind(reason)),
                retry_after_secs: crate::crawl::retry_after_secs(reason),
                elapsed_ms: started.elapsed().as_millis() as u64,
                ..CrawledPage::default()
            },
            followable: Vec::new(),
            theme: ThemeData::default(),
        }
    }
}

impl CrawledPage {
    pub(crate) fn directives(&self) -> crate::crawl::Directives {
        crate::crawl::header_directives(
            self.robots.as_deref().unwrap_or_default(),
            crate::crawl::WEB_AGENT,
        )
    }
}

impl BudgetedPage for CrawledPage {
    fn parts(&mut self) -> PageParts<'_> {
        PageParts {
            markdown: self.markdown.as_mut(),
            raw: None,
            chunks: self.chunks.as_mut(),
            links: self.links.as_mut(),
            records: self.records.as_mut(),
            truncated: &mut self.truncated,
        }
    }

    fn drop_metadata(&mut self) {
        let full = std::mem::take(self);
        *self = Self {
            url: full.url,
            depth: full.depth,
            status: full.status,
            error_kind: full.error_kind,
            retry_after_secs: full.retry_after_secs,
            fetched_at: full.fetched_at,
            redirects: full.redirects,
            markdown: full.markdown,
            chunks: full.chunks,
            links: full.links,
            records: full.records,
            fingerprint: full.fingerprint,
            truncated: true,
            elapsed_ms: full.elapsed_ms,
            ..Self::default()
        };
    }
}

/// The comma-separated `include_paths`/`exclude_paths` lists, compiled.
///
/// A bad pattern is a caller error, so it is named in the 400. Past
/// [`MAX_PATH_PATTERNS`] the rest are dropped, like every other bounded
/// input on these endpoints.
fn path_patterns(value: Option<&str>, name: &str) -> Result<Vec<regex::Regex>, String> {
    let mut patterns = Vec::new();
    let Some(value) = value else {
        return Ok(patterns);
    };
    for part in value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        if patterns.len() >= MAX_PATH_PATTERNS {
            break;
        }
        let compiled = regex::RegexBuilder::new(part)
            .size_limit(MAX_PATTERN_BYTES)
            .build();
        match compiled {
            Ok(pattern) => patterns.push(pattern),
            Err(reason) => {
                return Err(format!("invalid {name} pattern {part:?}: {reason}"));
            }
        }
    }
    Ok(patterns)
}

/// Whether a discovered link may enter the frontier: `exclude_paths` wins,
/// then `include_paths` must match when any were given.
fn admitted(candidate: &str, bounds: &CrawlBounds) -> bool {
    if bounds.include.is_empty() && bounds.exclude.is_empty() {
        return true;
    }
    Url::parse(candidate)
        .is_ok_and(|url| crate::crawl::admitted_path(&url, &bounds.include, &bounds.exclude))
}

/// The parse-time facts of one fetched body.
struct Dissected {
    visibility: Option<crate::content::Visibility>,
    markdown: String,
    chunks: Option<Vec<ContentChunk>>,
    truncated: bool,
    fingerprint: String,
    title: Option<String>,
    author: Option<String>,
    published: Option<String>,
    modified: Option<String>,
    robots: Option<String>,
    next: Option<String>,
    prev: Option<String>,
    links: Vec<String>,
    followable: Vec<String>,
    theme: ThemeData,
    alternates: Option<std::collections::BTreeMap<String, String>>,
    language: Option<String>,
    description: Option<String>,
    canonical: Option<String>,
    image: Option<String>,
    feeds: Option<Vec<String>>,
    alternatives: Vec<crate::content::SourceLink>,
    records: Vec<crate::extract::Record>,
}

/// Which content to derive from a page, copied onto the blocking pool.
struct ContentOptions {
    selection: crate::content::Selection,
    max_chars: usize,
    include_records: bool,
    chunking: Option<Chunking>,
}

/// The parse-time facts of one fetched body. Runs on the blocking pool like
/// the fetch path's own parse: a multi-megabyte body must not stall an
/// async worker.
fn dissect(
    body: &str,
    url: &str,
    boundary: &Url,
    x_robots_tag: Option<&str>,
    link_header: Option<&str>,
    content: ContentOptions,
    topic: &JobScope,
) -> Result<Dissected, String> {
    let ContentOptions {
        selection,
        max_chars,
        include_records,
        chunking,
    } = content;
    let page = selection.parse(body)?;
    let visibility = page.visibility;
    let document = &page.html;
    let records = if include_records {
        crate::extract::records_from_page(url, &page, MAX_CRAWL_RECORDS)
    } else {
        Vec::new()
    };
    // The fingerprint hashes the *whole* readable text so it is stable
    // across `max_chars` choices and two pages cannot collide by sharing a
    // prefix; the returned markdown is then capped separately.
    let full_text = page.text(usize::MAX);
    let fingerprint = format!("{:016x}", crate::crawl::content_fingerprint(&full_text));
    let title = crate::content::page_title(document);
    let author = crate::content::page_author(document);
    let published = crate::content::page_published(document);
    let modified = crate::content::page_modified(document);
    let directives = crate::crawl::page_directives(document, x_robots_tag);
    let robots = directives.label();
    let alternatives = crate::content::source_links(document, url, directives);
    // RFC 8288 `Link:` targets resolve against the request URI — the
    // served URL — never the page's declared `<base href>`.
    let (next, prev) = link_header
        .zip(Url::parse(url).ok())
        .map(|(header, base)| crate::content::pagination_links(header, &base))
        .unwrap_or_default();
    let Ok(base) = Url::parse(url) else {
        // Unreachable for pages that were actually served — `raw_resolved`
        // only returns for a parseable URL — but keep the cap honest.
        let (markdown, truncated) = page.markdown(None, max_chars);
        return Ok(Dissected {
            visibility,
            chunks: chunking.map(|chunking| chunking.split(&markdown)),
            markdown,
            truncated,
            fingerprint,
            title,
            author,
            published,
            modified,
            robots,
            next,
            prev,
            links: Vec::new(),
            followable: Vec::new(),
            theme: ThemeData::default(),
            alternates: {
                let alternates = crate::content::language_alternates(document, None);
                (!alternates.is_empty()).then_some(alternates)
            },
            language: crate::content::page_language(document),
            description: crate::content::meta_description(document),
            canonical: crate::content::canonical_url(document, None),
            image: crate::content::lead_image(document, None),
            records,
            feeds: crate::content::feed_links(&alternatives),
            alternatives,
        });
    };
    // The served URL sets the crawl boundary; the declared `<base href>`
    // sets how the page's own relative links resolve.
    let served = base;
    let base = crate::content::document_base(document, url).unwrap_or_else(|| served.clone());
    let (markdown, truncated) = page.markdown(Some(&base), max_chars);
    let links = crate::crawl::page_links_limited(document, &base, crate::crawl::MAX_PAGE_LINKS);
    // Links only propagate when the page stays inside the crawl: a
    // `meta[name=robots]` or `X-Robots-Tag` `nofollow` forbids expanding
    // (the page itself is still returned), and a redirect that landed off
    // the seed's origin would otherwise smuggle the frontier onto another
    // site — its links resolve against *its* origin, not ours.
    let forbidden = !crate::crawl::same_origin(boundary, &served) || directives.nofollow;
    // A `<meta http-equiv=refresh>` page is a thin redirector: its only
    // meaningful frontier is the target, which the walk re-checks for
    // origin and paths at admission like any discovered link.
    let refresh = crate::content::meta_refresh_target(document, Some(&base));
    let themed = !topic.keywords.is_empty();
    let theme = ThemeData {
        text: if themed && !directives.noindex {
            full_text.chars().take(MAX_PAGE_CHARS).collect()
        } else {
            String::new()
        },
        sitemaps: if themed
            && !forbidden
            && !directives.noindex
            && topic.restrict_css.is_none()
            && refresh.is_none()
        {
            crate::crawl::html_sitemap_links(document, &base)
        } else {
            Vec::new()
        },
    };
    let followable = if forbidden || (refresh.is_some() && topic.restrict_css.is_some()) {
        Vec::new()
    } else if let Some(target) = refresh {
        // Normalise like the anchor candidates: `seen`/`frontier` dedupe on
        // the raw string, and an unnormalised refresh target would slip
        // past an identical anchor link and fetch the page twice.
        crate::crawl::normalize_url(&target)
            .filter(|link| Url::parse(link).is_ok_and(|u| crate::crawl::same_origin(boundary, &u)))
            .into_iter()
            .collect()
    } else if themed {
        topic.links(document, &base, boundary)
    } else {
        // An off-origin <base> cannot move an ordinary walk to a new site.
        crate::crawl::crawlable_links_limited(document, &base, crate::crawl::MAX_PAGE_LINKS)
            .into_iter()
            .filter(|link| Url::parse(link).is_ok_and(|u| crate::crawl::same_origin(boundary, &u)))
            .collect()
    };
    Ok(Dissected {
        visibility,
        chunks: chunking.map(|chunking| chunking.split(&markdown)),
        markdown,
        truncated,
        fingerprint,
        title,
        author,
        published,
        modified,
        robots,
        next,
        prev,
        links,
        followable,
        theme,
        alternates: {
            let alternates = crate::content::language_alternates(document, Some(&base));
            (!alternates.is_empty()).then_some(alternates)
        },
        language: crate::content::page_language(document),
        description: crate::content::meta_description(document),
        canonical: crate::content::canonical_url(document, Some(&base)),
        image: crate::content::lead_image(document, Some(&base)),
        records,
        feeds: crate::content::feed_links(&alternatives),
        alternatives,
    })
}

/// Fetch and dissect one page; every failure degrades to an error entry
/// rather than aborting the crawl.
async fn fetch_page(
    reader: &PageReader,
    url: &str,
    boundary: &Url,
    depth: usize,
    bounds: &CrawlBounds,
) -> PageOutcome {
    let started = Instant::now();
    // The process-wide budget: overlapping /crawl requests share it, so no
    // caller can queue more than four fetches at a time.
    let Ok(_permit) = CRAWL_FETCHES.acquire().await else {
        return PageOutcome::error(url, depth, "the crawl scheduler is shut down", started);
    };
    let scope = crate::fetch::FetchScope {
        origin: boundary.origin(),
        include: bounds.include.clone(),
        exclude: bounds.exclude.clone(),
    };
    let (served_body, final_url, hops, fetched_at) = match reader
        .served_resolved_with_origin(
            url,
            Some(scope),
            &bounds.language,
            &crate::fetch::ConditionalHeaders::NONE,
        )
        .await
    {
        Ok(parts) => parts,
        Err(reason) => return PageOutcome::error(url, depth, &String::from(reason), started),
    };
    let boundary = boundary.clone();
    let page_url = final_url.clone();
    let max_chars = bounds.max_chars;
    if let crate::fetch::ServedBody::Pdf {
        bytes,
        x_robots_tag,
        last_modified,
        etag,
        ..
    } = served_body
    {
        // A PDF is a leaf: its text fills `markdown` and it has no links to
        // expand, so it never widens the frontier.
        let digest = crate::crawl::body_digest(&bytes);
        return match PdfContent::extract(bytes, max_chars, bounds.chunking).await {
            Ok(content) => PageOutcome {
                theme: ThemeData {
                    text: if bounds.topic.keywords.is_empty() {
                        String::new()
                    } else {
                        content.markdown.clone()
                    },
                    ..Default::default()
                },
                page: CrawledPage {
                    url: page_url,
                    depth,
                    status: "ok",
                    fetched_at: Some(fetched_at),
                    last_modified,
                    etag,
                    digest: Some(digest),
                    redirects: hops,
                    media_type: Some("pdf"),
                    robots: x_robots_tag,
                    chunks: content.chunks,
                    markdown: Some(content.markdown),
                    fingerprint: Some(content.fingerprint),
                    truncated: content.truncated,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    ..CrawledPage::default()
                },
                followable: Vec::new(),
            },
            Err(reason) => PageOutcome::error(url, depth, &reason, started),
        };
    }
    // The crawl sends no validators, so a 304 can only be the server
    // misbehaving — record it like any other failed page.
    if let crate::fetch::ServedBody::NotModified { .. } = served_body {
        return PageOutcome::error(url, depth, "the page answered 304 Not Modified", started);
    }
    let crate::fetch::ServedBody::Markup {
        body,
        selection,
        x_robots_tag,
        last_modified,
        etag,
        link_header,
        ..
    } = served_body
    else {
        // Unreachable while Pdf and NotModified are handled above — keep
        // a page error rather than a panic if that ever changes.
        return PageOutcome::error(url, depth, "the page served an unexpected kind", started);
    };
    let digest = crate::crawl::body_digest(body.as_bytes());
    let topic = bounds.topic.clone();
    let body_source = selection.source;
    let content = ContentOptions {
        selection,
        max_chars,
        include_records: bounds.include_records,
        chunking: bounds.chunking,
    };
    let parts = crate::content::run_parser(move || {
        dissect(
            &body,
            &final_url,
            &boundary,
            x_robots_tag.as_deref(),
            link_header.as_deref(),
            content,
            &topic,
        )
    })
    .await
    .and_then(|parts| parts);
    let parts = match parts {
        Ok(parts) => parts,
        Err(reason) => return PageOutcome::error(url, depth, &reason, started),
    };
    PageOutcome {
        page: CrawledPage {
            // The URL the page was finally served from: a redirect must not
            // relabel another site's content under the requested address.
            url: page_url,
            depth,
            status: "ok",
            error: None,
            error_kind: None,
            retry_after_secs: None,
            fetched_at: Some(fetched_at),
            title: parts.title,
            visibility: parts.visibility,
            body_source,
            last_modified,
            etag,
            digest: Some(digest),
            author: parts.author,
            published: parts.published,
            modified: parts.modified,
            robots: parts.robots,
            next: parts.next,
            prev: parts.prev,
            redirects: hops,
            media_type: None,
            markdown: Some(parts.markdown),
            chunks: parts.chunks,
            links: bounds.include_links.then_some(parts.links),
            fingerprint: Some(parts.fingerprint),
            truncated: parts.truncated,
            elapsed_ms: started.elapsed().as_millis() as u64,
            alternates: parts.alternates,
            language: parts.language,
            description: parts.description,
            canonical: parts.canonical,
            image: parts.image,
            feeds: parts.feeds,
            alternatives: parts.alternatives,
            records: bounds.include_records.then_some(parts.records),
        },
        followable: parts.followable,
        theme: parts.theme,
    }
}

/// How long to pause after a page answered `429` or `503` — the statuses
/// the fetch itself retries once on `Retry-After`. The hint echoed in the
/// error is used when it parses as seconds, otherwise a one-second default.
fn throttle_delay(error: &str) -> Option<Duration> {
    if !error.contains("the page answered 429") && !error.contains("the page answered 503") {
        return None;
    }
    let hinted = crate::crawl::retry_after_secs(error).unwrap_or(1);
    Some(Duration::from_secs(hinted))
}

/// Crawl `seed` breadth-first within the request bounds.
///
/// Fetches run level by level so depth is exact and deduplication settles
/// before the next hop; inside a level up to four pages are in flight and
/// results are sorted back into document order, keeping the output stable.
/// A failing page never aborts the crawl — it becomes an error entry — but
/// a failing *seed* is handed back to the handler, which like `/map`
/// answers 502: a report for a seed that was never read would look like a
/// successful empty crawl.
async fn crawl_site(
    reader: &PageReader,
    seed: &str,
    bounds: &CrawlBounds,
    time: Duration,
) -> Result<CrawlReport, String> {
    let started = Instant::now();
    let deadline = started + time;
    let mut errors: Vec<String> = Vec::new();
    let mut pages: Vec<CrawledPage> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::from([seed.to_string()]);
    let mut frontier: Vec<String> = vec![seed.to_string()];
    // Served URLs of pages already in the report: two candidates in one
    // level can converge on the same final URL through redirects, and the
    // answer must not list the same page twice.
    let mut served_urls: BTreeSet<String> = BTreeSet::new();
    // The crawl boundary is the seed's origin: a redirect that lands
    // elsewhere must not smuggle the frontier onto another site.
    let boundary = Url::parse(seed).map_err(|_| "not a valid URL".to_string())?;
    let mut pacing: Option<Duration> = None;
    let mut truncated = false;
    let mut deadline_hit = false;
    let mut fetches_done = 0usize;
    // The budget counts fetches, not reported pages: redirects that converge
    // on one page would otherwise buy any number of further requests.
    let mut scheduled = 0usize;
    let mut level = 0usize;

    while level <= bounds.depth && !frontier.is_empty() && scheduled < bounds.limit && !deadline_hit
    {
        // The deadline is checked once per level and bounds that level's
        // fetches, so a page may overstay by at most one fetch timeout.
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            deadline_hit = true;
            break;
        }
        let budget = bounds.limit - scheduled;
        if frontier.len() > budget {
            // More candidates than the page limit allows.
            truncated = true;
        }
        let level_urls: Vec<String> = frontier.drain(..budget.min(frontier.len())).collect();
        scheduled += level_urls.len();
        if level == 0 && bounds.include_sitemap && bounds.depth > 0 {
            // Declared-only pages a link walk cannot reach: the site's own
            // sitemap joins the frontier as depth-1 candidates. Seed-page
            // links are skipped — breadth-first discovery covers those, and
            // skipping the seed-body read also avoids fetching the seed
            // twice in one crawl. At depth 0 the walk ends after the seed,
            // so no candidates are queued at all.
            match crate::extract::map_site(reader, seed, crate::extract::MAX_MAP_URLS, false).await
            {
                Ok(report) => {
                    errors.extend(report.errors);
                    for mapped in report.urls {
                        if mapped.source == crate::extract::UrlSource::SeedLinks {
                            continue;
                        }
                        if !admitted(&mapped.url, bounds) || seen.contains(&mapped.url) {
                            continue;
                        }
                        if frontier.len() >= MAX_FRONTIER_URLS {
                            truncated = true;
                            break;
                        }
                        seen.insert(mapped.url.clone());
                        frontier.push(mapped.url);
                    }
                }
                Err(message) => errors.push(format!("sitemap seeding failed: {message}")),
            }
        }
        let mut outcomes: Vec<(usize, PageOutcome)> = Vec::new();
        if let Some(delay) = pacing {
            if delay > crate::fetch::MAX_RETRY_AFTER && fetches_done > 0 {
                truncated = true;
                errors.push("crawl deferred until the site's requested pause has elapsed".into());
                break;
            }
            for (order, url) in level_urls.iter().enumerate() {
                if fetches_done > 0 {
                    if deadline.saturating_duration_since(Instant::now()) <= delay {
                        // The pages this level already read are still kept.
                        deadline_hit = true;
                        break;
                    }
                    tokio::time::sleep(delay).await;
                }
                let fetch = fetch_page(reader, url, &boundary, level, bounds);
                let Ok(outcome) = tokio::time::timeout_at(deadline, fetch).await else {
                    deadline_hit = true;
                    break;
                };
                fetches_done += 1;
                outcomes.push((order, outcome));
            }
        } else {
            let mut in_flight: FuturesUnordered<_> = level_urls
                .iter()
                .enumerate()
                .map(|(order, url)| {
                    let boundary = boundary.clone();
                    async move {
                        let outcome = fetch_page(reader, url, &boundary, level, bounds).await;
                        (order, outcome)
                    }
                })
                .collect();
            let sleep = tokio::time::sleep_until(deadline);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    done = in_flight.next() => {
                        match done {
                            // Count here too: a later level can switch to
                            // the paced branch (429 throttle, Crawl-delay
                            // is seed-wide), and it must not skip the wait
                            // before its first fetch.
                            Some(item) => {
                                fetches_done += 1;
                                outcomes.push(item);
                            }
                            None => break,
                        }
                    }
                    _ = &mut sleep => {
                        deadline_hit = true;
                        break;
                    }
                }
            }
            // Fetches that had not answered yet are dropped with `in_flight`
            // when it goes out of scope; the collected ones are counted.
        }
        outcomes.sort_by_key(|(order, _)| *order);
        // The seed already checked robots.txt. Reuse its scheduling hint for
        // later levels. The reader also enforces uncached rules on every hop.
        if level == 0 {
            pacing = reader
                .cached_crawl_delay(&boundary)
                .filter(|delay| !delay.is_zero());
        }
        // A 429 from the site asks for slower traffic: the hinted
        // Retry-After — or a polite default — joins the same serial pacing
        // Crawl-delay uses, so the rest of this crawl does not keep
        // hammering a host that just throttled it.
        if let Some(delay) = outcomes
            .iter()
            .filter_map(|(_, outcome)| outcome.page.error.as_deref())
            .filter_map(throttle_delay)
            .max()
        {
            pacing = Some(pacing.unwrap_or(Duration::ZERO).max(delay));
        }
        for (_, outcome) in outcomes {
            // A redirect can serve the page from another URL than was
            // requested; a later link to that URL must not refetch it, and
            // a converged page already reported is not listed twice.
            if outcome.page.status == "ok"
                && let Some(served) = crate::crawl::normalize_url(&outcome.page.url)
            {
                seen.insert(served.clone());
                if !served_urls.insert(served) {
                    continue;
                }
            }
            // Links are only queued when another level may run; at the
            // deepest allowed level they would never be fetched.
            if level < bounds.depth {
                for link in &outcome.followable {
                    if !admitted(link, bounds) || seen.contains(link) {
                        continue;
                    }
                    // The queue is bounded as well as the page count: a link
                    // farm cannot grow memory without limit for the price of
                    // one request. Overflow is reported as truncation, and a
                    // dropped candidate stays unfetched — not marked seen.
                    if frontier.len() >= MAX_FRONTIER_URLS {
                        truncated = true;
                        continue;
                    }
                    seen.insert(link.clone());
                    frontier.push(link.clone());
                }
            }
            pages.push(outcome.page);
        }
        level += 1;
    }

    if !frontier.is_empty() && scheduled >= bounds.limit {
        // The limit fired with admitted candidates still queued.
        truncated = true;
    }
    if deadline_hit {
        truncated = true;
        errors.push(format!(
            "crawl deadline of {}s reached; the pages collected so far are returned",
            time.as_secs()
        ));
    }
    match pages.first() {
        Some(page) if page.status == "error" => {
            return Err(page
                .error
                .clone()
                .unwrap_or_else(|| "the seed page could not be read".to_string()));
        }
        None => return Err("the crawl visited no pages".to_string()),
        _ => {}
    }
    Ok(CrawlReport {
        seed: seed.to_string(),
        pages,
        truncated,
        truncated_by_budget: false,
        elapsed_ms: started.elapsed().as_millis() as u64,
        errors,
    })
}

/// `GET /crawl`: bounded breadth-first crawl of a site.
pub async fn crawl(
    State(state): State<AppState>,
    Query(params): Query<CrawlParams>,
    peer: ClientAddr,
    headers: HeaderMap,
) -> Response {
    let Some(url) = url_argument(&params.url) else {
        return error(
            StatusCode::BAD_REQUEST,
            "url is required and must be an absolute http(s) URL",
        );
    };
    // Validation before the limiter, like the other routes: a malformed URL
    // is a plain 400, never a 429 challenge.
    let Some(seed) = crate::crawl::normalize_url(&url) else {
        return error(
            StatusCode::BAD_REQUEST,
            "url is required and must be an absolute http(s) URL",
        );
    };
    if let Some(response) = super::handlers::limiter_response(
        &state,
        "json",
        state.limiter.check(peer.0, &headers, "json"),
    ) {
        return response;
    }
    let include = match path_patterns(params.include_paths.as_deref(), "include_paths") {
        Ok(patterns) => patterns,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };
    let exclude = match path_patterns(params.exclude_paths.as_deref(), "exclude_paths") {
        Ok(patterns) => patterns,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };
    let language = match crate::fetch::AcceptLanguage::parse(
        params.accept_language.as_deref().unwrap_or_default(),
    ) {
        Ok(language) => language,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };
    let (tokenizer, budget) = match token_budget(params.tokenizer.as_deref(), params.max_tokens) {
        Ok(parsed) => parsed,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };
    let chunking = Chunking::new(None, None, tokenizer);
    let bounds = CrawlBounds {
        limit: params
            .limit
            .unwrap_or(DEFAULT_CRAWL_PAGES)
            .clamp(1, MAX_CRAWL_PAGES),
        depth: params.depth.unwrap_or(1).clamp(0, MAX_CRAWL_DEPTH),
        max_chars: params
            .max_chars
            .unwrap_or(DEFAULT_PAGE_CHARS)
            .clamp(1, MAX_PAGE_CHARS),
        include_links: flag_enabled(&params.include_links),
        include_records: flag_enabled(&params.include_records),
        chunking: flag_enabled(&params.include_chunks).then_some(chunking),
        include,
        exclude,
        language,
        topic: JobScope::default(),
        include_sitemap: flag_enabled(&params.include_sitemap),
    };
    match crawl_site(&state.searcher.page_reader, &seed, &bounds, CRAWL_DEADLINE).await {
        Ok(mut report) => {
            let pages = std::mem::take(&mut report.pages);
            budgeted_response(pages, 0, budget, chunking, move |pages, cut| {
                budgeted_report(&report, pages, cut)
            })
            .await
        }
        Err(message) => error(StatusCode::BAD_GATEWAY, &message),
    }
}

/// The report around the pages that fit, with a short error list when cut.
fn budgeted_report(report: &CrawlReport, pages: Vec<CrawledPage>, cut: bool) -> CrawlReport {
    let errors = if cut {
        let errors = report.errors.iter().take(MAX_BUDGETED_ERRORS);
        errors
            .map(|error| crate::content::truncate(error, MAX_BUDGETED_ERROR_CHARS))
            .collect()
    } else {
        report.errors.clone()
    };
    CrawlReport {
        seed: report.seed.clone(),
        pages,
        truncated: report.truncated || cut,
        truncated_by_budget: cut,
        elapsed_ms: report.elapsed_ms,
        errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_url_is_a_bad_request() {
        for missing in [None, Some(String::new()), Some("   ".to_string())] {
            assert!(url_argument(&missing).is_none(), "{missing:?}");
        }
    }

    #[test]
    fn a_throttled_answer_preserves_the_requested_pause() {
        // No hint in the message — a polite one-second default.
        assert_eq!(
            throttle_delay("the page answered 429"),
            Some(Duration::from_secs(1))
        );
        // The echoed Retry-After parses.
        assert_eq!(
            throttle_delay(
                "the page answered 429 Too Many Requests; the site asks to retry after 4"
            ),
            Some(Duration::from_secs(4))
        );
        // A long pause must defer the next request.
        assert_eq!(
            throttle_delay(
                "the page answered 503 Service Unavailable; the site asks to retry after 99"
            ),
            Some(Duration::from_secs(99))
        );
        // Junk hints and other statuses are not throttling signals.
        assert_eq!(
            throttle_delay("the page answered 429; the site asks to retry after bogus"),
            Some(Duration::from_secs(1))
        );
        assert_eq!(throttle_delay("the page answered 404"), None);
    }

    #[test]
    fn a_non_http_seed_is_rejected_before_crawling() {
        assert!(crate::crawl::normalize_url("ftp://example.com/x").is_none());
        assert!(crate::crawl::normalize_url("javascript:alert(1)").is_none());
        assert!(crate::crawl::normalize_url("https://example.com/").is_some());
    }

    #[test]
    fn bad_path_patterns_name_the_pattern() {
        let message = path_patterns(Some("^/docs,["), "exclude_paths").unwrap_err();
        assert!(message.contains("exclude_paths"), "{message}");
    }

    #[test]
    fn path_patterns_are_capped() {
        let nine = (0..MAX_PATH_PATTERNS + 1)
            .map(|index| format!("p{index}"))
            .collect::<Vec<_>>()
            .join(",");
        let patterns = path_patterns(Some(&nine), "include_paths").unwrap();
        assert_eq!(patterns.len(), MAX_PATH_PATTERNS);
    }

    #[test]
    fn candidates_are_filtered_by_path_and_exclude_wins() {
        let bounds = CrawlBounds {
            depth: 1,
            limit: 10,
            max_chars: 100,
            include_links: false,
            include_records: false,
            chunking: None,
            include: path_patterns(Some("^/docs"), "include_paths").unwrap(),
            exclude: path_patterns(Some("private"), "exclude_paths").unwrap(),
            language: crate::fetch::AcceptLanguage::default(),
            topic: JobScope::default(),
            include_sitemap: false,
        };
        assert!(admitted("https://example.com/docs/a", &bounds));
        assert!(admitted("https://example.com/docs/a?page=2", &bounds));
        assert!(!admitted("https://example.com/blog/a", &bounds));
        assert!(!admitted("https://example.com/docs/private/x", &bounds));
        let open = CrawlBounds {
            depth: 1,
            limit: 10,
            max_chars: 100,
            include_links: false,
            include_records: false,
            chunking: None,
            include: Vec::new(),
            exclude: Vec::new(),
            language: crate::fetch::AcceptLanguage::default(),
            topic: JobScope::default(),
            include_sitemap: false,
        };
        assert!(admitted("https://example.com/anything", &open));
    }

    #[tokio::test]
    async fn a_paced_crawl_keeps_the_pages_read_before_the_deadline() {
        use axum::{Router, response::Html, routing::get};
        let links = "<p>Seed.</p><a href=/a>a</a><a href=/hang>hang</a><a href=/c>c</a>";
        let app = Router::new()
            .route(
                "/robots.txt",
                get(|| async { "User-agent: *\nCrawl-delay: 1\n" }),
            )
            .route("/", get(move || async move { Html(links) }))
            .route("/a", get(|| async { Html("<p>Alpha.</p>") }))
            .route("/c", get(|| async { Html("<p>Gamma.</p>") }))
            .route("/hang", get(std::future::pending::<Html<&str>>));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let outgoing = crate::settings::Outgoing::default();
        let reader = PageReader::new(&outgoing, &[("example.test".into(), address)]).unwrap();
        let bounds = CrawlBounds {
            depth: 1,
            limit: 10,
            max_chars: 100,
            include_links: false,
            include_records: false,
            chunking: None,
            include: Vec::new(),
            exclude: Vec::new(),
            language: crate::fetch::AcceptLanguage::default(),
            topic: JobScope::default(),
            include_sitemap: false,
        };
        let seed = format!("http://example.test:{}/", address.port());
        // The first limit falls into the pause after `/a`, the second into
        // the fetch that never answers.
        for time in [1_800, 2_600].map(Duration::from_millis) {
            let report = crawl_site(&reader, &seed, &bounds, time).await.unwrap();
            let read: Vec<_> = report
                .pages
                .iter()
                .map(|page| {
                    (
                        page.status,
                        Url::parse(&page.url).unwrap().path().to_owned(),
                    )
                })
                .collect();
            assert_eq!(read, [("ok", "/".into()), ("ok", "/a".into())], "{time:?}");
            assert!(report.truncated);
            assert!(report.errors[0].contains("deadline"), "{:?}", report.errors);
            assert!(report.elapsed_ms < time.as_millis() as u64 + 500);
        }
    }

    #[test]
    fn the_report_serialises_like_the_map_report() {
        let report = CrawlReport {
            seed: "https://example.com/".into(),
            pages: vec![
                CrawledPage {
                    url: "https://example.com/".into(),
                    depth: 0,
                    status: "ok",
                    title: Some("Root".into()),
                    markdown: Some("hello".into()),
                    fingerprint: Some("000000000000002a".into()),
                    elapsed_ms: 3,
                    ..CrawledPage::default()
                },
                CrawledPage {
                    url: "https://example.com/blocked".into(),
                    depth: 1,
                    status: "error",
                    error: Some("robots".into()),
                    error_kind: Some("robots"),
                    elapsed_ms: 1,
                    ..CrawledPage::default()
                },
            ],
            truncated: true,
            truncated_by_budget: false,
            elapsed_ms: 7,
            errors: vec!["crawl deadline of 90s reached".into()],
        };
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["pages"][0]["status"], "ok");
        assert_eq!(value["pages"][0]["fingerprint"], "000000000000002a");
        assert_eq!(value["pages"][1]["status"], "error");
        assert!(value["pages"][1].get("markdown").is_none());
        assert!(value["pages"][1]["fingerprint"].is_null());
        assert!(value["pages"][0].get("chunks").is_none());
        assert!(value.get("truncated_by_budget").is_none());
        assert_eq!(value["truncated"], true);
    }
}

/// A resumable job owns the frontier. Share the HTTP crawler's checked fetch,
/// redirect restrictions, robots directives and document extraction.
pub(crate) async fn job_page(
    reader: &PageReader,
    url: &str,
    depth: usize,
    topic: JobScope,
    prefixes: &[String],
) -> Result<(CrawledPage, Vec<String>, ThemeData), String> {
    let boundary = Url::parse(url).map_err(|e| e.to_string())?;
    let bounds = CrawlBounds {
        depth,
        limit: 1,
        max_chars: DEFAULT_PAGE_CHARS,
        include_links: false,
        include_records: false,
        chunking: None,
        include: prefixes
            .iter()
            .map(|p| {
                regex::Regex::new(&format!("^{}", regex::escape(p))).map_err(|e| e.to_string())
            })
            .collect::<Result<_, _>>()?,
        exclude: vec![],
        language: crate::fetch::AcceptLanguage::parse("")?,
        topic,
        include_sitemap: false,
    };
    let result = fetch_page(reader, url, &boundary, depth, &bounds).await;
    let mut page = result.page;
    if page.directives().noindex {
        // Jobs and monitors persist their results. Keep only the outcome
        // needed to withdraw older records and explain the missing text.
        // The link frontier is controlled separately by nofollow.
        page = CrawledPage {
            url: page.url,
            depth: page.depth,
            status: page.status,
            robots: page.robots,
            fetched_at: page.fetched_at,
            redirects: page.redirects,
            elapsed_ms: page.elapsed_ms,
            ..CrawledPage::default()
        };
    }
    let theme = if page.directives().noindex {
        ThemeData::default()
    } else {
        result.theme
    };
    Ok((page, result.followable, theme))
}

#[cfg(test)]
mod discovery {
    use super::*;
    #[test]
    fn topic_links_respect_dom_limits_and_do_not_count_link_targets_as_text() {
        let html = r#"<head><link rel="sitemap" href="/public.xml">
            <link rel="sitemap nofollow" href="/secret.xml"></head>
            <nav><a href="/unused">Rust navigation</a></nav>
            <main><p>This is the actual article.</p>
            <a href="/inside?part=1">Details</a>
            <a href="https://other.test/gapterm">Rust</a>
            <a href="/excluded" rel="ugc">Rust</a>
            <a href="https://other.test/skip" rel="nofollow">Rust</a>
            <a href="https://other.test/unrelated">Other</a></main>"#;
        let url = "https://docs.test/";
        let read = |css: Option<&str>, robots| {
            dissect(
                html,
                url,
                &Url::parse(url).unwrap(),
                robots,
                None,
                ContentOptions {
                    selection: Default::default(),
                    max_chars: 100,
                    include_records: false,
                    chunking: None,
                },
                &JobScope {
                    keywords: vec!["rust".into()],
                    restrict_css: css.map(str::to_string),
                },
            )
            .unwrap()
        };
        let selected = read(Some("main"), None);
        assert_eq!(
            selected.followable,
            [
                "https://other.test/gapterm",
                "https://docs.test/inside?part=1"
            ]
        );
        assert!(!selected.theme.text.contains("gapterm"));
        assert!(selected.theme.sitemaps.is_empty());
        assert!(read(Some(".missing"), None).followable.is_empty());
        assert!(read(Some("main"), Some("nofollow")).followable.is_empty());
        assert_eq!(
            read(None, None).theme.sitemaps,
            ["https://docs.test/public.xml"]
        );
        assert!(read(None, Some("nofollow")).theme.sitemaps.is_empty());
        assert!(read(None, Some("noindex")).theme.text.is_empty());
    }

    #[test]
    fn topic_links_require_readable_anchors_and_only_count_visible_label_text() {
        let html = r#"<a href="https://other.test/off-scope">Rust</a>
          <main>
            <a href="/ordinary">Overview</a>
            <a hidden href="https://other.test/rust-hidden">Rust</a>
            <a href="https://other.test/hidden-text">Guide<span hidden>Rust</span></a>
            <a href="https://other.test/hidden-text">Unrelated</a>
            <a href="https://other.test/styled-text"><span style="display:none">Rust</span></a>
            <a href="https://other.test/visible"><b>Ru</b><em>st</em></a>
            <a href="https://other.test/visible#again">Rust</a>
            <a href="/local">Guide<span aria-hidden="true">Rust</span></a>
            <a href="/priority">Ru&#x200b;st</a>
            <section hidden><a href="/hidden">Rust</a></section>
            <details><summary>Menu</summary><a href="https://other.test/rust-closed">Rust</a></details>
            <a href="https://other.test/rust-path">Guide</a>
            <a href="https://other.test/rust-nofollow" rel="nofollow">Rust</a>
          </main>"#;
        let base = Url::parse("https://docs.test/").unwrap();
        let topic = JobScope {
            keywords: vec!["rust".into()],
            restrict_css: Some("main".into()),
        };
        let page = crate::content::Selection::html();
        assert_eq!(
            topic.links(&page.parse(html).unwrap().html, &base, &base),
            [
                "https://other.test/visible",
                "https://docs.test/priority",
                "https://other.test/rust-path",
                "https://docs.test/ordinary",
                "https://docs.test/local",
            ]
        );
    }

    #[test]
    fn topic_links_follow_computed_visibility_of_anchors_and_labels() {
        let layout =
            serde_json::from_str(r#""+html:2,+body:1,+main:3,-a:0,+a:1,-span:0,+a:1,+span:0""#)
                .unwrap();
        let html = r#"<main><a href="https://other.test/rust-hidden">Rust</a>
            <a href="https://other.test/guide"><span>Rust</span></a>
            <a href="https://other.test/visible"><span style="display:none">Rust</span></a></main>"#;
        let base = Url::parse("https://docs.test/").unwrap();
        let topic = JobScope {
            keywords: vec!["rust".into()],
            ..Default::default()
        };
        let selection = crate::content::Selection::browser(Some(layout));
        let page = selection.parse(html).unwrap();
        assert!(matches!(
            page.visibility,
            Some(crate::content::Visibility::ComputedStyles)
        ));
        assert_eq!(
            topic.links(&page.html, &base, &base),
            ["https://other.test/visible"]
        );
    }

    #[test]
    fn only_themed_walks_follow_relevant_external_anchors() {
        let html = r#"<a href="https://other.test/python">Python</a>
            <a href="https://other.test/guide">Rust入門</a>
            <a href="https://other.test/rust" rel="nofollow">Rust</a>"#;
        let url = "https://docs.test/";
        let read = |topic: &[String], robots| {
            dissect(
                html,
                url,
                &Url::parse(url).unwrap(),
                robots,
                None,
                ContentOptions {
                    selection: Default::default(),
                    max_chars: 100,
                    include_records: false,
                    chunking: None,
                },
                &JobScope {
                    keywords: topic.to_vec(),
                    ..Default::default()
                },
            )
            .unwrap()
            .followable
        };
        assert!(read(&[], None).is_empty());
        assert_eq!(read(&["rust".into()], None), ["https://other.test/guide"]);
        assert!(read(&["rust".into()], Some("nofollow")).is_empty());
    }
}
