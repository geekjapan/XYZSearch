// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::evidence::{content_terms, independence::registrable_domain};
use crate::research::planner::{fallback_queries, focus_terms};
use crate::results::page_language;
use url::Url;

pub(super) fn primary(url: &str, domains: &[String]) -> bool {
    Url::parse(url).ok().and_then(|u| {
        u.host_str()
            .map(|h| domains.iter().any(|d| h.eq_ignore_ascii_case(d)))
    }) == Some(true)
}

pub(super) fn questions(input: &str) -> Result<Vec<String>, String> {
    check_query_length(input)?;
    let mut parts = Vec::new();
    // A full stop inside an identifier, version or number is not a boundary.
    let input = input.replace(". ", ".\n");
    for line in input.split_inclusive(['\n', '?', '？', '。', ';', '；']) {
        let sentence = line.trim().trim_end_matches([';', '；']).trim();
        if sentence.chars().any(char::is_alphanumeric) && !parts.iter().any(|p| p == sentence) {
            parts.push(sentence.to_owned());
        }
    }
    if (1..=5).contains(&parts.len()) {
        Ok(parts)
    } else {
        Err("supply 1..5 distinct questions or statements".into())
    }
}

pub(super) fn queries(item: &str, task: Task) -> Vec<String> {
    let mut variants = Vec::new();
    if matches!(task, Task::Verify)
        && let Some(neutral) = crate::evidence::assessment::neutral_query(item)
    {
        variants.push(neutral);
    }
    variants.push(item.to_owned());
    let topic = item
        .split_once(" is ")
        .map(|(k, _)| k)
        .or_else(|| item.split_once('は').map(|(k, _)| k));
    if let Some(scope) =
        topic.filter(|s| s.split_whitespace().count() >= 2 || s.chars().count() >= 5)
    {
        variants.push(scope.trim().to_owned());
    }
    let focus = focus_terms(item);
    if focus.len() >= 2 {
        variants.push(focus.join(" "));
    }
    variants.extend(fallback_queries(item, 4));
    variants.retain(|s| check_query_length(s).is_ok());
    crate::research::planner::distinct_queries(variants, 5)
}

struct Candidate {
    hit: SearchItem,
    publisher: String,
    terms: BTreeSet<String>,
    language: Option<&'static str>,
    priority: usize,
    primary: bool,
}

/// Keep both editions. Similarity demotes a result, but only an actual
/// duplicate URL is dropped and no snippet counts as evidence.
pub(super) fn select(
    query: &str,
    hits: Vec<SearchItem>,
    domains: &[String],
    seen: &BTreeSet<String>,
) -> Vec<SearchItem> {
    let terms = content_terms(query);
    let mut candidates: Vec<_> = hits
        .into_iter()
        .filter(|hit| !seen.contains(&crate::results::dedup_key(&hit.url)))
        .filter_map(|hit| {
            let url = crate::content::source_url(&hit.url)?;
            let publisher = registrable_domain(url.host_str()?);
            let language = page_language(&hit.url);
            let primary = primary(&hit.url, domains);
            let words = content_terms(&format!("{} {}", hit.title, hit.snippet));
            let priority =
                60 / (hit.rank + 2) + terms.intersection(&words).count() * 24 / terms.len().max(1);
            Some(Candidate {
                hit,
                publisher,
                terms: words,
                language,
                priority,
                primary,
            })
        })
        .collect();
    let mut chosen: Vec<Candidate> = Vec::new();
    while !candidates.is_empty() {
        let survivor = candidates
            .iter()
            .enumerate()
            .max_by_key(|(_, item)| {
                let new_language =
                    item.language.is_some() && !chosen.iter().any(|p| p.language == item.language);
                let new_host = !chosen.iter().any(|p| p.publisher == item.publisher);
                let similar = chosen.iter().any(|p| {
                    item.language == p.language
                        && item.terms.len() >= 3
                        && item.terms.intersection(&p.terms).count() * 5
                            >= item.terms.union(&p.terms).count() * 4
                });
                (
                    usize::from(item.primary) * 36
                        + usize::from(new_language) * 32
                        + usize::from(new_host) * 18
                        + usize::from(!similar) * 18
                        + item.priority,
                    std::cmp::Reverse(item.hit.rank),
                )
            })
            .map(|(i, _)| i)
            .unwrap();
        chosen.push(candidates.remove(survivor));
    }
    chosen.into_iter().map(|c| c.hit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retain_both_editions_and_direct_sources_ahead_of_reprints() {
        let urls = [
            "https://reprint.example/en/a",
            "https://reprint.example/en/b",
            "https://reprint.example/en/c",
            "https://author.example/en/paper",
            "https://author.example/ja/paper",
            "https://other.example/docs",
        ];
        let hits = urls
            .iter()
            .enumerate()
            .map(|(i, url)| {
                serde_json::from_value(json!({
                    "url":url, "title":"Atlas Storage release", "rank":i+1,
                    "snippet":"Atlas storage results and measurements",
                    "snippet_truncated":false, "engines":[], "category":"general"
                }))
                .unwrap()
            })
            .collect();
        let selected = select(
            "Atlas Storage",
            hits,
            &["author.example".into()],
            &BTreeSet::new(),
        );
        assert_eq!(selected.len(), urls.len());
        assert_eq!(selected[0].url, urls[3]);
        assert_eq!(selected[1].url, urls[4]);
        assert_ne!(selected[2].url, selected[3].url);
        assert!(selected[..4].iter().any(|s| s.url == urls[5]));
    }
}
