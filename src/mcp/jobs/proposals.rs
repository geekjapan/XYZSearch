// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only map_site proposals. Share robots, feed/sitemap parsers and URL
//! admission with the job path. No checkpoint, remembered URLs or writes.
use super::*;
use crate::web::crawl_api::{self, JobScope};
use discovery::Listing;
use serde_json::json;
use themes::Theme;
use url::Url;

#[derive(Serialize)]
struct Candidate {
    url: String,
    source: &'static str,
    from: String,
    reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    excluded: Option<&'static str>,
}

#[derive(Default, Serialize)]
pub(in crate::mcp) struct Report {
    candidates: Vec<Candidate>,
    observed: usize,
    duplicates: usize,
    fetches: usize,
    searches: usize,
    warnings: Vec<&'static str>,
    pub(in crate::mcp) truncated: bool,
    pub(in crate::mcp) fallback_used: bool,
}

fn normalize(raw: &str) -> Option<String> {
    if !valid_url(raw) || crate::network::url_has_credentials(&Url::parse(raw).ok()?) {
        return None;
    }
    crate::crawl::normalize_url(raw)
}

struct Collector {
    theme: Option<Theme>,
    limit: usize,
    seen: BTreeSet<String>,
    admitted: BTreeSet<String>,
    fetched: BTreeSet<String>,
    report: Report,
}

impl Collector {
    fn check(&self, server: &McpServer) -> Result<(), String> {
        if let Some(theme) = &self.theme {
            theme.check_reader(server)?;
        }
        Ok(())
    }
    fn add(&mut self, raw: &str, source: &'static str, from: &str, reason: &'static str) {
        let Some(url) = normalize(raw) else {
            return;
        };
        self.report.observed += 1;
        if !self.seen.insert(url.clone()) {
            self.report.duplicates += 1;
            return;
        }
        if self.report.candidates.len() >= self.limit {
            self.report.truncated = true;
            return;
        }
        let excluded = self.theme.as_ref().and_then(|theme| {
            if theme.excluded_host(&url) {
                Some("excluded_host")
            } else if !theme.allowed_origin(&url) {
                Some("outside_origins")
            } else if self.admitted.len() >= theme.max_pages {
                Some("page_budget")
            } else if !theme.admit(&url, &self.admitted) {
                Some("host_budget")
            } else {
                None
            }
        });
        if excluded.is_none() {
            self.admitted.insert(url.clone());
        }
        self.report.candidates.push(Candidate {
            url,
            source,
            from: from.to_owned(),
            reason,
            excluded,
        });
    }
}

pub(in crate::mcp) async fn collect(
    server: &McpServer,
    args: agent::MapArgs,
) -> Result<Report, String> {
    let options = args.discovery;
    if !matches!(options.sitemap.as_str(), "" | "include" | "skip" | "only")
        || options.search.len() > 512
        || args.max_fetches.is_some_and(|max| max > 10)
        || options.include_subdomains
    {
        return Err(
            "invalid proposal options; external candidates follow the theme's origin policy".into(),
        );
    }
    let theme = match (&args.theme, &args.url) {
        (Some(name), None) if args.keywords.is_empty() => Some(Theme::lookup(name, &server.owner)?),
        (None, Some(_)) => None,
        _ => return Err("provide one theme or a URL with optional keywords".into()),
    };
    let mut words = theme
        .as_ref()
        .map(|t| t.keywords.clone())
        .unwrap_or(args.keywords);
    if words.len() > 50 || words.iter().any(|w| w.trim().is_empty() || w.len() > 256) {
        return Err("expected at most 50 nonempty keywords".into());
    }
    for word in &mut words {
        *word = word.trim().to_lowercase();
    }
    let seeds = match &theme {
        Some(theme) => theme.seeds.clone(),
        None => vec![args.url.unwrap()],
    };
    let mut budget = args
        .max_fetches
        .unwrap_or(6)
        .min(theme.as_ref().map_or(10, |t| t.max_pages));
    let scoped_css = theme.as_ref().and_then(|t| t.restrict_css.clone());
    let feeds = options.sitemap != "only"
        && options.links != Some(false)
        && scoped_css.is_none()
        && theme.as_ref().is_none_or(|t| t.include_feeds);
    let sitemaps = options.sitemap != "skip"
        && scoped_css.is_none()
        && theme.as_ref().is_none_or(|t| t.include_sitemaps);
    let links = options.sitemap != "only" && options.links != Some(false);
    let mut set = Collector {
        theme,
        limit: args.limit,
        seen: BTreeSet::new(),
        admitted: BTreeSet::new(),
        fetched: BTreeSet::new(),
        report: Report::default(),
    };
    set.check(server)?;
    let mut queue: VecDeque<(String, Option<Listing>, usize)> = VecDeque::new();
    for raw in seeds {
        let seed = normalize(&raw).ok_or("expected a public seed URL without credentials")?;
        set.add(&seed, "seed", &seed, "selected starting URL");
        if links || sitemaps {
            queue.push_back((seed, None, 0));
        }
    }
    let search = if options.uses_search() {
        let query = if !options.search.trim().is_empty() {
            options.search
        } else if !words.is_empty() {
            words.join(" ")
        } else {
            format!("site:{}", themes::host(&set.report.candidates[0].url))
        };
        let mode = if options.mode.is_empty() {
            "local"
        } else {
            &options.mode
        };
        let args =
            serde_json::from_value(json!({"query":query,"mode":mode,"limit":10})).map_err(err)?;
        let (mut request, _) = server.build_request(args)?;
        request.max_results = Some(set.limit.min(10));
        Some(request)
    } else {
        None
    };
    if budget > 0 && !server.direct && !queue.is_empty() {
        set.report.warnings.push("direct_fetch_required");
        budget = 0;
    }
    // An unrestricted URL proposal may include all external anchors.
    let topical = !words.is_empty();
    if !topical {
        words.push(String::new());
    }
    while let Some((url, kind, depth)) = queue.pop_front() {
        if set.fetched.contains(&url) {
            continue;
        }
        if set.report.fetches >= budget {
            if budget > 0 {
                set.report.truncated = true;
            }
            break;
        }
        if set
            .theme
            .as_ref()
            .is_some_and(|theme| !theme.admit(&url, &set.fetched))
        {
            set.report.truncated = true;
            continue;
        }
        set.check(server)?;
        set.fetched.insert(url.clone());
        set.report.fetches += 1;
        let (page, links_found, data) = if let Some(kind) = kind {
            kind.read(&server.pages, &url, depth, words.clone()).await
        } else if links {
            let scope = JobScope {
                keywords: words.clone(),
                restrict_css: scoped_css.clone(),
            };
            crawl_api::job_page(&server.pages, &url, depth, scope, &[]).await?
        } else {
            (
                crawl_api::CrawledPage {
                    url: url.clone(),
                    status: "ok",
                    ..Default::default()
                },
                Vec::new(),
                Default::default(),
            )
        };
        if page.status != "ok" {
            set.report.warnings.push("source_unavailable");
            continue;
        }
        let base = Url::parse(&page.url).map_err(err)?;
        for link in links_found {
            let (source, reason) = match kind {
                Some(Listing::Feed) => ("feed", "entry in an advertised feed"),
                Some(Listing::Sitemap) => ("sitemap", "URL in the site's sitemap"),
                None if Url::parse(&link).is_ok_and(|u| crate::crawl::same_origin(&base, &u)) => {
                    ("link", "same-origin link on the seed page")
                }
                None if topical => ("external_link", "external anchor or path matches a keyword"),
                None => ("external_link", "external link on the seed page"),
            };
            set.add(&link, source, &page.url, reason);
        }
        let listings = discovery::advertised(&server.pages, &page, data, feeds, sitemaps).await;
        for (raw, listing) in listings {
            if let Some(url) = normalize(&raw) {
                queue.push_back((url, Some(listing), depth + 1));
            }
        }
    }
    if let Some(request) = search {
        set.check(server)?;
        set.report.searches = 1;
        let results = server.searcher.search(request).await;
        set.report.fallback_used = results.fallback_used.unwrap_or(false);
        if results.error.is_some() || results.redirect_url.is_some() {
            set.report.warnings.push("search_unavailable");
        }
        for hit in results.results.into_iter().take(10) {
            set.add(
                &hit.url,
                "search",
                "search",
                "ranked result for the requested query",
            );
        }
    }
    set.check(server)?;
    Ok(set.report)
}
