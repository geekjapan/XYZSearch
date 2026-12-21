// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::content::{self, source_url};
use crate::evidence::normalize_timestamp;
use regex::Regex;
use scraper::{Html, Selector};
use serde::Serialize;
use std::sync::LazyLock;
use url::Url;

#[derive(Debug, Serialize)]
pub(super) struct Reference {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    doi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arxiv: Option<String>,
}

pub(in crate::mcp::agent) struct Facts {
    pub text: String,
    pub canonical: Option<String>,
    pub modified_at: Option<String>,
    pub published_at: Option<String>,
    pub doi: Option<String>,
    pub arxiv: Option<String>,
    pub(super) references: Vec<Reference>,
}

fn doi(raw: &str) -> Option<String> {
    static DOI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\A10\.[0-9]{4,9}/[-._;()/:a-z0-9]{1,180}\z").unwrap());
    let raw = raw.trim();
    let raw = raw
        .strip_prefix("https://doi.org/")
        .or_else(|| raw.strip_prefix("doi:"))
        .unwrap_or(raw);
    DOI.is_match(raw).then(|| raw.to_ascii_lowercase())
}

fn arxiv(raw: &str) -> Option<String> {
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:[0-9]{2}(?:0[1-9]|1[0-2])\.[0-9]{4,5}|[a-z-]+(?:\.[A-Z]{2})?/[0-9]{7})(?:v[1-9][0-9]{0,3})?\z").unwrap()
    });
    let raw = raw
        .trim()
        .trim_start_matches("arXiv:")
        .trim_end_matches(".pdf");
    (raw.len() <= 64 && ID.is_match(raw)).then(|| raw.to_owned())
}

/// Preserve revisions on the citation, but never count two revisions of one
/// paper as independent evidence. Input is already validated by arxiv().
pub(super) fn paper_id(id: &str) -> &str {
    id.rsplit_once('v')
        .filter(|(_, suffix)| suffix.bytes().all(|c| c.is_ascii_digit()))
        .map_or(id, |(base, _)| base)
}

fn identifiers(url: &Url) -> (Option<String>, Option<String>) {
    let path = url.path().trim_start_matches('/');
    match url.host_str() {
        Some("doi.org" | "dx.doi.org") => (doi(path), None),
        Some("arxiv.org" | "www.arxiv.org") => (
            None,
            path.strip_prefix("abs/")
                .or_else(|| path.strip_prefix("pdf/"))
                .and_then(arxiv),
        ),
        _ => (None, None),
    }
}

fn references(html: &Html, url: &Url) -> Vec<Reference> {
    let selector = Selector::parse("blockquote[cite], q[cite], a[href]").expect("fixed selector");
    let base = content::document_base(html, url.as_str()).unwrap_or_else(|| url.clone());
    let mut unique = Vec::new();
    for tag in html.select(&selector).take(512) {
        if !content::visibility::displayed(tag) {
            continue;
        }
        let rel: Vec<_> = tag
            .attr("rel")
            .unwrap_or("")
            .split_ascii_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        if rel
            .iter()
            .any(|word| matches!(word.as_str(), "nofollow" | "sponsored" | "ugc"))
        {
            continue;
        }
        let anchor = tag.value().name() == "a";
        let Some(target) = tag
            .attr(if anchor { "href" } else { "cite" })
            .filter(|value| !value.is_empty() && !value.starts_with('#') && value.len() <= 1024)
            .and_then(|raw| base.join(raw).ok())
            .and_then(|link| source_url(link.as_str()))
            .filter(|u| u.query().is_none() && u.as_str().len() <= 1024 && u != url)
        else {
            continue;
        };
        let (doi, arxiv) = identifiers(&target);
        if anchor
            && doi.is_none()
            && arxiv.is_none()
            && !rel
                .iter()
                .any(|s| matches!(s.as_str(), "cite" | "citation"))
        {
            continue;
        }
        if !unique
            .iter()
            .any(|item: &Reference| item.url == target.as_str())
        {
            unique.push(Reference {
                url: target.into(),
                doi,
                arxiv,
            });
            if unique.len() == 8 {
                break;
            }
        }
    }
    unique
}

fn date(value: Option<String>) -> Option<String> {
    let normalized = normalize_timestamp(&value?);
    chrono::DateTime::parse_from_rfc3339(&normalized)
        .ok()
        .map(|_| normalized)
}

impl Facts {
    pub(in crate::mcp::agent) fn read(
        html: &Html,
        url: &Url,
        markdown: &str,
        nofollow: bool,
    ) -> Self {
        let (source_doi, source_arxiv) = identifiers(url);
        let meta = |name: &str| {
            let selector = Selector::parse(&format!("head meta[name='{name}' i][content]")).ok()?;
            html.select(&selector).next()?.attr("content")
        };
        Self {
            text: markdown.chars().take(20_000).collect(),
            canonical: content::canonical_url(html, Some(url))
                .and_then(|u| source_url(&u))
                .map(Into::into),
            modified_at: date(content::page_modified(html)),
            published_at: date(
                content::page_published(html)
                    .or_else(|| meta("citation_publication_date").map(str::to_owned)),
            ),
            doi: source_doi.or_else(|| meta("citation_doi").and_then(doi)),
            arxiv: source_arxiv.or_else(|| meta("citation_arxiv_id").and_then(arxiv)),
            references: if nofollow {
                Vec::new()
            } else {
                references(html, url)
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn citations_are_descriptive_and_hidden_or_untrusted_targets_are_not_candidates() {
        let html = Html::parse_document(
            r#"<head>
        <meta property="article:modified_time" content="tomorrow">
        <meta name="citation_doi" content="10.1234/Atlas">
        </head><body>
        <a href="https://doi.org/10.1000/q">A</a>
        <a href="https://arxiv.org/pdf/2401.12345v2.pdf">B</a>
        <a rel="citation" href="/source">Source</a>
        <blockquote cite="/source#quote"></blockquote>
        <a rel="citation NOFOLLOW" href="/private">No</a>
        <blockquote hidden cite="/hidden"></blockquote>
        <a href="https://arxiv.org.evil.example/abs/2401.12345">No</a>
        <a href="https://arxiv.org/abs/2499.12345">No</a>
        <a href="https://doi.org/10.bad/secret">No</a>
        <q cite="http://127.0.0.1/private">No</q>
        <q cite="https://secret@example.org/private">No</q>
        </body>"#,
        );
        let url = Url::parse("https://example.com/article").unwrap();
        let facts = Facts::read(&html, &url, "", false);
        assert_eq!(facts.doi.as_deref(), Some("10.1234/atlas"));
        assert_eq!(facts.modified_at, None);
        assert_eq!(facts.references.len(), 3, "{:?}", facts.references);
        assert_eq!(facts.references[1].arxiv.as_deref(), Some("2401.12345v2"));
        assert!(Facts::read(&html, &url, "", true).references.is_empty());
    }
}
