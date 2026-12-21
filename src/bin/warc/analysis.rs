// SPDX-License-Identifier: AGPL-3.0-or-later
//! Use the local readers and evidence offsets. Only fingerprints and positions
//! escape analysis, never the document, query or passages.
use super::{
    REJECTED, Result,
    policy::{self, Media, Record},
};
use rustxng::{
    content,
    crawl::body_digest,
    evidence::{self, SourceDocument, SourceTimestamps},
    localindex::{LocalIndex, Page},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Analysis {
    TextV1,
    MarkdownV1,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Passage {
    digest: String,
    char_start: usize,
    char_end: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    rank: Option<usize>,
    text_digest: String,
    title_digest: String,
    quote: Option<Passage>,
}

pub(super) fn parameters(version: &str, query: &str) -> Result<(Analysis, String)> {
    if query.trim().is_empty() || query.len() > 256 || policy::sensitive(query) {
        return Err(REJECTED);
    }
    let analysis = match version {
        "text-v1" => Analysis::TextV1,
        "markdown-v1" => Analysis::MarkdownV1,
        _ => return Err("unknown analysis version"),
    };
    Ok((analysis, body_digest(query.as_bytes())))
}

fn extract(id: usize, entry: &Record, body: &str, analysis: Analysis) -> Result<SourceDocument> {
    let page = policy::parse(entry, body)?;
    let limit = evidence::MAX_DOCUMENT_CHARS;
    let (title, text) = match entry.media_type {
        Media::Html => {
            let text = match analysis {
                Analysis::TextV1 => content::main_text_limited(&page, limit),
                Analysis::MarkdownV1 => {
                    content::main_markdown(&page, url::Url::parse(&entry.url).ok().as_ref(), limit)
                }
            };
            (content::index_title(&page), text)
        }
        Media::Text => (String::new(), body.to_owned()),
    };
    if text.trim().is_empty() {
        return Err(REJECTED);
    }
    Ok(SourceDocument {
        id: id.to_string(),
        url: entry.url.clone(),
        canonical_url: None,
        title,
        text,
        timestamps: SourceTimestamps::new(None, None, entry.fetched_at.clone()),
        merged_sources: vec![],
    })
}

pub(super) fn observe(
    version: Analysis,
    query: &str,
    records: &[Record],
    bodies: &[String],
) -> Result<Vec<Observation>> {
    let docs = records
        .iter()
        .zip(bodies)
        .enumerate()
        .map(|(id, (entry, body))| extract(id, entry, body, version))
        .collect::<Result<Vec<_>>>()?;
    let pages = docs
        .iter()
        .map(|doc| Page {
            url: &doc.url,
            title: &doc.title,
            body: &doc.text,
            lang: "",
            snippet: "",
        })
        .collect::<Vec<_>>();
    let hits = LocalIndex::rank_snapshot(query, &pages)
        .map_err(|_| "could not rank this archive query")?;
    let mut results = Vec::new();
    for doc in &docs {
        let paragraphs = evidence::extract_paragraphs(doc);
        let quote = evidence::locate_quotes(query, &paragraphs, &Default::default(), 1)
            .into_iter()
            .find(|q| q.verified && !q.matched_terms.is_empty())
            .map(|q| Passage {
                digest: body_digest(q.quote.as_bytes()),
                char_start: q.char_start,
                char_end: q.char_end,
            });
        results.push(Observation {
            rank: hits
                .iter()
                .position(|hit| hit.url == doc.url)
                .map(|i| i + 1),
            text_digest: body_digest(doc.text.as_bytes()),
            title_digest: body_digest(doc.title.as_bytes()),
            quote,
        });
    }
    Ok(results)
}

pub(super) fn changes(before: &[Observation], after: &[Observation]) -> Vec<Value> {
    let mut changes = Vec::new();
    for (row, (a, b)) in before.iter().zip(after).enumerate() {
        let mut diff = json!({});
        for (key, old, new) in [
            ("text_digest", json!(a.text_digest), json!(b.text_digest)),
            ("title_digest", json!(a.title_digest), json!(b.title_digest)),
            ("quote", json!(a.quote), json!(b.quote)),
            ("rank", json!(a.rank), json!(b.rank)),
        ] {
            if old != new {
                diff[key] = json!({"before":old,"after":new});
            }
        }
        if diff != json!({}) {
            diff["record"] = json!(row + 1);
            changes.push(diff);
        }
    }
    changes
}
