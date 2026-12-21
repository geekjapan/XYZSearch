// SPDX-License-Identifier: AGPL-3.0-or-later
//! Theme discovery works on the same visibility-filtered DOM as the page reader.
use scraper::{ElementRef, Html, Selector};
use std::collections::BTreeSet;
use url::Url;

#[derive(Clone, Default)]
pub(crate) struct JobScope {
    pub keywords: Vec<String>,
    pub restrict_css: Option<String>,
}

/// Only used while processing one job item. Never serialize the readable text.
#[derive(Default)]
pub(crate) struct ThemeData {
    pub text: String,
    pub sitemaps: Vec<String>,
}

impl JobScope {
    pub(super) fn links(&self, html: &Html, base: &Url, boundary: &Url) -> Vec<String> {
        let scope = match self.restrict_css.as_ref().map(|css| Selector::parse(css)) {
            Some(Err(_)) => return Vec::new(),
            Some(Ok(selector)) => Some(selector),
            None => None,
        };
        let anchors = Selector::parse("a[href], area[href]").unwrap();
        let mut seen = BTreeSet::new();
        let mut topical = Vec::new();
        let mut other = Vec::new();
        let scoped = html.select(&anchors).filter(|anchor| {
            scope.as_ref().is_none_or(|css| {
                css.matches(anchor)
                    || anchor
                        .ancestors()
                        .filter_map(ElementRef::wrap)
                        .any(|parent| css.matches(&parent))
            })
        });
        for anchor in scoped.take(crate::crawl::MAX_PAGE_LINKS) {
            if anchor
                .attr("rel")
                .is_some_and(crate::crawl::rel_forbids_following)
                || crate::content::advertised_kind(anchor).is_some()
            {
                continue;
            }
            let Ok(target) = base.join(anchor.attr("href").unwrap_or("")) else {
                continue;
            };
            if crate::network::url_has_credentials(&target) {
                continue;
            }
            let Some(url) = crate::crawl::normalize_url(target.as_str()) else {
                continue;
            };
            // field_nodes yields the anchor first only when it is readable.
            // A hidden anchor must not qualify even through its URL path.
            let mut nodes = crate::content::field_nodes(anchor);
            if nodes.next().is_none() {
                continue;
            }
            let label = nodes
                .filter_map(|node| node.value().as_text())
                .flat_map(|text| crate::content::visibility::prose_chars(text).map(|(_, c)| c))
                .take(512)
                .collect::<String>();
            let context = format!("{label} {}", target.path()).to_lowercase();
            let relevant = self.keywords.iter().any(|word| context.contains(word));
            if !(relevant || crate::crawl::same_origin(boundary, &target))
                || !seen.insert(url.clone())
            {
                continue;
            }
            if relevant {
                topical.push(url);
            } else {
                other.push(url);
            }
        }
        topical.extend(other);
        topical
    }
}
