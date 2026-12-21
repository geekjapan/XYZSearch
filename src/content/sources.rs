// SPDX-License-Identifier: AGPL-3.0-or-later
//! Advertised, unverified alternatives. Reading a target is a separate decision.
use rmcp::schemars::{self, JsonSchema};
use scraper::{ElementRef, Html, Selector};
use url::Url;

/// A candidate is an untrusted reference, never evidence that a read is allowed.
#[derive(Clone, Debug, serde::Serialize, JsonSchema)]
pub struct SourceLink {
    pub url: String,
    pub kind: SourceKind,
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Local,
    Page,
    Markdown,
    Rss,
    Atom,
    JsonFeed,
    Distribution,
}

#[derive(Clone, Copy, Debug, Default, serde::Deserialize, serde::Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceScope {
    #[default]
    Unavailable,
    UrlOnly,
    Metadata,
    Body,
    Alternative,
}

/// A feed is often served as generic XML. Determine its kind from the
/// document, ignoring the declared type of the page that linked it.
pub(crate) fn feed_kind(body: &str, mime: &str) -> Option<SourceKind> {
    use quick_xml::events::Event;
    if mime == "application/feed+json" {
        return Some(SourceKind::JsonFeed);
    }
    if !body
        .trim_start_matches(['\u{feff}', ' ', '\r', '\t', '\n'])
        .starts_with('<')
    {
        return None;
    }
    let mut reader = quick_xml::NsReader::from_str(body);
    loop {
        let (namespace, event) = reader.read_resolved_event().ok()?;
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                return match tag.local_name().as_ref() {
                    "rss" => Some(SourceKind::Rss),
                    "RDF"
                        if namespace
                            == quick_xml::name::ResolveResult::Bound(
                                quick_xml::name::Namespace(
                                    "http://www.w3.org/1999/02/22-rdf-syntax-ns#",
                                ),
                            )
                            && tag.attributes().flatten().any(|attr| {
                                (attr.key.as_ref() == "xmlns"
                                    || attr.key.as_ref().starts_with("xmlns:"))
                                    && attr.value.as_ref() == "http://purl.org/rss/1.0/"
                            }) =>
                    {
                        Some(SourceKind::Rss)
                    }
                    "feed" => Some(SourceKind::Atom),
                    _ => None,
                };
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// Describe the actual bytes, not the format promised by a referring URL.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, JsonSchema)]
pub struct ReadProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_source: Option<super::BodySource>,
    pub source_url: String,
    pub source_kind: SourceKind,
    pub scope: SourceScope,
    pub restrictions: Option<String>,
}

impl ReadProvenance {
    pub(crate) fn new(
        url: &Url,
        mime: &str,
        body: &str,
        restrictions: &Option<String>,
    ) -> Option<Self> {
        let feed = feed_kind(body, mime);
        Some(Self {
            body_source: None,
            source_url: source_url(url.as_str())?.into(),
            source_kind: feed.unwrap_or(match mime {
                "text/markdown" | "text/x-markdown" => SourceKind::Markdown,
                "text/html" | "application/xhtml+xml" | "" => SourceKind::Page,
                _ => SourceKind::Distribution,
            }),
            scope: if feed.is_some() {
                SourceScope::Metadata
            } else {
                SourceScope::Body
            },
            restrictions: restrictions.clone(),
        })
    }
}

/// Reject unusable references before displaying them. DNS, robots and every
/// redirect are checked by the reader only when the caller selects the URL.
pub(crate) fn source_url(input: &str) -> Option<Url> {
    if input.len() > 4096 || !input.contains("://") || input.chars().any(char::is_control) {
        return None;
    }
    let mut url = Url::parse(input).ok()?;
    if !crate::fetch::is_fetchable(&url) || crate::network::url_has_credentials(&url) {
        return None;
    }
    url.set_fragment(None);
    (url.as_str().len() <= 4096).then_some(url)
}

/// Alternative documents and download links must not become crawl requests.
pub(crate) fn advertised_kind(element: ElementRef<'_>) -> Option<SourceKind> {
    if element
        .attr("name")
        .is_some_and(|name| name.eq_ignore_ascii_case("citation_pdf_url"))
        && element.value().name() == "meta"
    {
        return Some(SourceKind::Distribution);
    }
    let download = element.attr("download").is_some();
    if !download
        && !element.attr("rel").is_some_and(|rel| {
            rel.split_whitespace()
                .any(|value| value.eq_ignore_ascii_case("alternate"))
        })
    {
        return None;
    }
    let media_type = element.attr("type").unwrap_or("").split(';').next()?.trim();
    Some(match media_type.to_ascii_lowercase().as_str() {
        "application/rss+xml" => SourceKind::Rss,
        "application/atom+xml" => SourceKind::Atom,
        "application/feed+json" => SourceKind::JsonFeed,
        "text/markdown" | "text/x-markdown" => SourceKind::Markdown,
        "application/pdf" | "text/csv" | "text/tab-separated-values" => SourceKind::Distribution,
        _ if download => SourceKind::Distribution,
        _ => return None,
    })
}

pub(crate) fn source_links(
    html: &Html,
    served: &str,
    rules: crate::crawl::Directives,
) -> Vec<SourceLink> {
    if rules.nofollow {
        return Vec::new();
    }
    let base = super::document_base(html, served);
    let selector =
        Selector::parse("link[rel][href], a[download][href], a[rel][href], meta[name][content]")
            .unwrap();
    let mut seen = std::collections::BTreeSet::new();
    if let Some(url) = source_url(served) {
        seen.insert(url);
    }
    html.select(&selector)
        .filter(|element| {
            !element
                .attr("rel")
                .is_some_and(crate::crawl::rel_forbids_following)
        })
        .filter_map(|element| {
            let kind = advertised_kind(element)?;
            let value = element
                .attr("href")
                .or_else(|| element.attr("content"))?
                .trim();
            if value.is_empty() || value.len() > 4096 || value.starts_with('#') {
                return None;
            }
            let url = source_url(&super::resolve_link(base.as_ref(), value)?)?;
            seen.insert(url.clone()).then(|| SourceLink {
                url: url.into(),
                kind,
            })
        })
        .take(16)
        .collect()
}

/// Keep the old list of feed URLs for existing scrape and crawl clients.
pub(crate) fn feed_links(links: &[SourceLink]) -> Option<Vec<String>> {
    let feeds = links
        .iter()
        .filter(|link| {
            matches!(
                link.kind,
                SourceKind::Rss | SourceKind::Atom | SourceKind::JsonFeed
            )
        })
        .map(|link| link.url.clone())
        .take(8)
        .collect::<Vec<_>>();
    (!feeds.is_empty()).then_some(feeds)
}
