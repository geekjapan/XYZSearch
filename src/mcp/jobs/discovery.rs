// SPDX-License-Identifier: AGPL-3.0-or-later
//! Feed and sitemap URLs are ordinary items on the resumable job frontier.
use super::*;
use crate::web::crawl_api::{CrawledPage, ThemeData};
use url::Url;

use crate::crawler::frontier::{CrawlSource, compute_priority};
use crate::crawler::metadata::UrlMetaStore;
use crate::fetch::{AcceptLanguage, ConditionalHeaders, PageReader, ServedBody};
use std::cmp::Reverse;

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Listing {
    Feed,
    Sitemap,
}

impl Listing {
    fn parse(
        self,
        xml: &str,
        base: &Url,
        words: &[String],
    ) -> Result<(Vec<String>, ThemeData), String> {
        let mut extra = ThemeData::default();
        let mut ranked = Vec::new();
        let mut add = |target: &str, title: &str, priority: Option<f32>| {
            let Some(url) = crate::crawl::normalize_url(target) else {
                return;
            };
            let Ok(parsed) = Url::parse(&url) else { return };
            let context = format!("{title} {}", parsed.path()).to_lowercase();
            let relevant = words.iter().any(|word| context.contains(word));
            if crate::crawl::same_origin(base, &parsed) || (self == Self::Feed && relevant) {
                let score = compute_priority(CrawlSource::Sitemap, 0, priority, 0., 0);
                ranked.push((Reverse((relevant, score)), url));
            }
        };
        match self {
            Self::Sitemap => {
                let sitemap =
                    crate::crawl::parse_sitemap(xml.as_bytes(), crate::crawl::MAX_PAGE_LINKS)?;
                for item in sitemap.urls {
                    if sitemap.is_index {
                        if Url::parse(&item.url)
                            .is_ok_and(|url| crate::crawl::same_origin(base, &url))
                        {
                            extra.sitemaps.push(item.url);
                        }
                    } else {
                        add(&item.url, "", item.priority);
                    }
                }
            }
            Self::Feed => {
                if crate::content::feed_kind(xml, "").is_none() {
                    return Err("expected RSS or Atom XML".into());
                }
                for entry in crate::mcp::media::feed_entries(xml, base)? {
                    if let Some(url) = entry["url"].as_str() {
                        add(url, entry["title"].as_str().unwrap_or(""), None);
                    }
                }
            }
        }
        ranked.sort_by_key(|item| item.0);
        Ok((ranked.into_iter().map(|(_, url)| url).collect(), extra))
    }

    /// The shared reader still owns robots, pacing, redirects and response limits.
    /// A listing is never indexed or considered evidence for a stop condition.
    pub(super) async fn read(
        self,
        reader: &PageReader,
        url: &str,
        depth: usize,
        words: Vec<String>,
    ) -> (CrawledPage, Vec<String>, ThemeData) {
        let started = std::time::Instant::now();
        let mut page = CrawledPage {
            url: url.to_owned(),
            depth,
            status: "ok",
            ..Default::default()
        };
        let fetched = async {
            let base = Url::parse(url).map_err(err)?;
            let (response, served, hops, at) = reader
                .served_resolved_with_origin(
                    url,
                    Some((&base).into()),
                    &AcceptLanguage::default(),
                    &ConditionalHeaders::NONE,
                )
                .await
                .map_err(String::from)?;
            let ServedBody::Markup {
                body, x_robots_tag, ..
            } = response
            else {
                return Err("expected an XML listing".to_string());
            };
            let base = Url::parse(&served).map_err(err)?;
            page.url = served;
            page.fetched_at = Some(at);
            page.redirects = hops;
            page.robots = x_robots_tag;
            if page.directives().nofollow || page.directives().noindex {
                return Ok((Vec::new(), ThemeData::default()));
            }
            crate::content::run_parser(move || self.parse(&body, &base, &words)).await?
        }
        .await;
        page.elapsed_ms = started.elapsed().as_millis() as u64;
        let (links, data) = fetched.unwrap_or_else(|error| {
            page.status = "error";
            page.error_kind = Some(if error.contains("XML") || error.contains("sitemap") {
                "invalid_listing"
            } else {
                crate::crawl::error_kind(&error)
            });
            page.error = Some(error);
            Default::default()
        });
        (page, links, data)
    }
}

pub(super) async fn advertised(
    reader: &PageReader,
    page: &CrawledPage,
    mut data: ThemeData,
    feeds: bool,
    sitemaps: bool,
) -> Vec<(String, Listing)> {
    let Ok(origin) = Url::parse(&page.url) else {
        return Vec::new();
    };
    if page.status != "ok" || page.directives().nofollow || page.directives().noindex {
        return Vec::new();
    }
    let mut urls = Vec::new();
    if feeds {
        for link in &page.alternatives {
            if matches!(
                link.kind,
                crate::content::SourceKind::Rss | crate::content::SourceKind::Atom
            ) {
                urls.push((link.url.clone(), Listing::Feed));
            }
        }
    }
    if sitemaps {
        if page.depth == 0
            && let Ok(policy) = reader.fetch_robots(&origin).await
        {
            data.sitemaps.extend(policy.sitemaps().iter().cloned());
        }
        urls.extend(data.sitemaps.into_iter().map(|url| (url, Listing::Sitemap)));
    }
    urls.retain(|(u, _)| Url::parse(u).is_ok_and(|v| crate::crawl::same_origin(&origin, &v)));
    urls
}

impl Checkpoint {
    pub(super) async fn advertised(
        &self,
        reader: &PageReader,
        page: &CrawledPage,
        data: ThemeData,
    ) -> Vec<(String, Listing)> {
        let Some(theme) = &self.theme else {
            return Vec::new();
        };
        if theme.restrict_css.is_some() || page.depth >= self.depth {
            return Vec::new();
        }
        advertised(
            reader,
            page,
            data,
            theme.include_feeds,
            theme.include_sitemaps,
        )
        .await
    }

    pub(super) fn enqueue(
        &mut self,
        depth: usize,
        metadata: Vec<(String, Listing)>,
        mut links: Vec<String>,
        history: Option<&UrlMetaStore>,
    ) {
        if let Some(history) = history {
            let now = self.progress.created_at_ms.unwrap_or(0).max(0) as u64 / 1000;
            links.sort_by_cached_key(|url| {
                Reverse((
                    history.is_due(url, now),
                    compute_priority(
                        CrawlSource::Link,
                        depth,
                        None,
                        history.overdue_ratio(url, now),
                        0,
                    ),
                ))
            });
        }
        let candidates = metadata
            .into_iter()
            .map(|(url, kind)| (url, Some(kind)))
            .chain(links.into_iter().map(|url| (url, None)));
        for (url, listing) in candidates {
            let Some(link) = crate::crawl::normalize_url(&url) else {
                continue;
            };
            if self.seen.contains(&link) || !valid_url(&link) {
                continue;
            }
            // Leave one page slot per pending listing. Otherwise a menu on
            // the seed can consume the entire budget before the feed is read.
            let reserved = if listing.is_none() {
                self.listings.len()
            } else {
                0
            };
            if self.seen.len() + reserved >= self.limit {
                if let Some(report) = &mut self.progress.exploration {
                    report.budget_limited = true;
                }
                break;
            }
            if self.theme.as_ref().is_some_and(|t| {
                let held = self
                    .listings
                    .keys()
                    .take(reserved)
                    .filter(|url| themes::host(url) == themes::host(&link))
                    .count();
                !t.admit_reserved(&link, &self.seen, held)
            }) || !(self.paths.is_empty()
                || Url::parse(&link)
                    .is_ok_and(|u| self.paths.iter().any(|p| u.path().starts_with(p))))
            {
                continue;
            }
            if let Some(kind) = listing {
                self.listings.insert(link.clone(), kind);
            }
            self.seen.insert(link.clone());
            self.frontier.push_back((link, depth));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_prefer_relevant_links_and_restrict_nested_maps() {
        let base = Url::parse("https://docs.test/dir/feed").unwrap();
        let words = vec!["ownership".to_string()];
        assert!(
            Listing::Feed
                .parse("<html><title>not a feed</title></html>", &base, &words)
                .is_err()
        );
        for xml in [
            r#"<rss><channel><item><link>overview</link></item>
            <item><link>https://outside.test/page</link><title>Ownership</title></item>
            <item><link>https://unrelated.test/</link><title>General</title></item></channel></rss>"#,
            r#"<feed><entry><link href="overview"/></entry>
            <entry><title>Ownership</title><link href="https://outside.test/page"/></entry>
            <entry><title>Ownership</title><link rel="nofollow" href="hidden"/></entry></feed>"#,
        ] {
            let (urls, _) = Listing::Feed.parse(xml, &base, &words).unwrap();
            assert_eq!(
                urls,
                [
                    "https://outside.test/page",
                    "https://docs.test/dir/overview"
                ]
            );
        }
        let xml = "<sitemapindex><sitemap><loc>https://docs.test/s1</loc></sitemap>
            <sitemap><loc>https://other.test/s2</loc></sitemap></sitemapindex>";
        let (urls, extra) = Listing::Sitemap.parse(xml, &base, &words).unwrap();
        assert!(urls.is_empty());
        assert_eq!(extra.sitemaps, ["https://docs.test/s1"]);
        let xml = "<urlset><url><loc>https://docs.test/faq</loc><priority>1.0</priority></url>
            <url><loc>https://docs.test/ownership</loc></url></urlset>";
        assert_eq!(
            Listing::Sitemap.parse(xml, &base, &words).unwrap().0,
            ["https://docs.test/ownership", "https://docs.test/faq"]
        );
    }
}
