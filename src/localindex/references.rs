//! V4 lexical ranking for longer questions and reference pages.
//! The query clauses still pass through the caller's scope and date filters.

use std::collections::HashSet;
use std::path::Path;

use tantivy::Term;
use tantivy::query::{BooleanQuery, ConstScoreQuery, PhraseQuery, Query};

use super::{
    Hit, LocalIndex, PHRASE_BOOST, RERANK_WINDOW, SNIPPET_CHARS, TITLE_BOOST, URL_BOOST, query,
    term_in_fields, tokenizer, url_words,
};

impl LocalIndex {
    /// Find named references even when the surrounding question is in a
    /// different language. Every part of a name must occur in both fields.
    pub(super) fn named_references(
        &self,
        searcher: &tantivy::Searcher,
        text: &str,
        words: &[String],
        alternatives: &mut Vec<Box<dyn Query>>,
    ) -> Result<HashSet<String>, String> {
        let broad = |name: &str| {
            searcher
                .doc_freq(&Term::from_field_text(self.fields.url_text, name))
                .map(|n| n > RERANK_WINDOW as u64)
                .map_err(|e| format!("search: {e}"))
        };
        let mut identifiers = HashSet::new();
        let mut remaining = query::MAX_QUERY_TERMS;
        let mut seen = HashSet::new();
        // A bare number is ambiguous. Require one code and a second URL term.
        let mut numbers = words
            .iter()
            .filter(|word| word.len() >= 3 && word.bytes().all(|b| b.is_ascii_digit()));
        let code = numbers.next().filter(|_| numbers.next().is_none());
        for term in
            text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        {
            let name = term.trim_matches(['-', '_', '.']);
            let number = code.is_some_and(|num| num == name);
            let camel = name
                .as_bytes()
                .windows(2)
                .any(|p| p[0].is_ascii_lowercase() && p[1].is_ascii_uppercase());
            if name.len() > 256
                || !(number || camel || name.contains(['-', '_']))
                || !seen.insert(name)
            {
                continue;
            }
            let label = name;
            let name = name.to_ascii_lowercase();
            let parts: Vec<_> = name.split(['-', '_', '.']).collect();
            if parts.len() > remaining || !parts.iter().all(|part| words.iter().any(|w| w == part))
            {
                continue;
            }
            remaining -= parts.len();
            let compound = parts.len() > 1 || number;
            let (title, url) = if compound {
                (TITLE_BOOST, URL_BOOST)
            } else {
                (1.0, 1.0)
            };
            let mut labels = Vec::new();
            for part in &parts {
                labels.push(term_in_fields(part, &[(self.fields.title, title)]));
                labels.push(term_in_fields(part, &[(self.fields.url_text, url)]));
            }
            if parts.len() > 1 && name.contains(['-', '_']) {
                let sequence = parts
                    .iter()
                    .map(|s| Term::from_field_text(self.fields.title, s))
                    .collect();
                labels.push(Box::new(ConstScoreQuery::new(
                    Box::new(PhraseQuery::new(sequence)),
                    0.0,
                )));
            }
            if number {
                let context: Vec<_> = words
                    .iter()
                    .filter(|w| w.bytes().any(|c| c.is_ascii_alphabetic()))
                    .map(|w| term_in_fields(w, &[(self.fields.url_text, 1.0)]))
                    .collect();
                if context.is_empty() {
                    continue;
                }
                labels.push(Box::new(BooleanQuery::union(context)));
            }
            alternatives.push(Box::new(BooleanQuery::intersection(labels)));
            // A broad category with more URLs than the reranked prefix can
            // cover gets no promotion over its individual reference pages.
            if compound || !broad(&name)? {
                identifiers.insert(label.to_owned());
            }
        }
        // Parts of a compound name are not independent context.
        if identifiers.iter().any(|id| id.contains(['-', '_'])) {
            return Ok(identifiers);
        }
        // A mixed-script question may give only the name and one other
        // word in the original language. A named type may also be followed
        // by a member written as a separate word.
        let mixed = super::has_cjk(text);
        let terms = words.iter().filter(|word| context_word(word));
        let Some(name) = terms
            .clone()
            .find(|word| mixed || identifiers.iter().any(|id| id.eq_ignore_ascii_case(word)))
        else {
            return Ok(identifiers);
        };
        // With a broad category, a passing mention in the body is too weak.
        let fields = [
            (self.fields.title, TITLE_BOOST),
            (self.fields.url_text, URL_BOOST),
            (self.fields.body, 1.0),
        ];
        let fields = if broad(name)? {
            &fields[..2]
        } else {
            &fields[..]
        };
        let context: Vec<_> = terms
            .filter(|word| *word != name)
            .map(|word| term_in_fields(word, fields))
            .collect();
        if !context.is_empty() {
            alternatives.push(Box::new(BooleanQuery::intersection(vec![
                term_in_fields(name, &[(self.fields.title, 1.0)]),
                term_in_fields(name, &[(self.fields.url_text, 1.0)]),
                Box::new(BooleanQuery::union(context)),
            ])));
        }
        Ok(identifiers)
    }
}

pub(super) fn context_word(word: &str) -> bool {
    word.len() >= 3 && word.is_ascii() && word.bytes().any(|b| b.is_ascii_alphabetic())
}

fn visible_match(text: &str, term: &str) -> bool {
    if !term.is_ascii() {
        return text.contains(term);
    }
    let bytes = text.as_bytes();
    text.match_indices(term).any(|(start, _)| {
        (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
            && !bytes
                .get(start + term.len())
                .is_some_and(u8::is_ascii_alphanumeric)
    })
}

// The tokenizer splits release numbers and decimal values at each dot.
pub(super) fn dotted_number(text: &str) -> Option<&str> {
    let mut numbers = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .map(|word| word.trim_matches('.'))
        .filter(|word| {
            word.contains('.')
                && word
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        });
    let number = numbers.next()?;
    numbers.next().is_none().then_some(number)
}

fn heading_match(title: &str, term: &str) -> bool {
    if !term.is_ascii() {
        return title.contains(term);
    }
    let plural = term.len() >= 3 && term.bytes().all(|b| b.is_ascii_alphabetic());
    title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word == term || (plural && word.strip_suffix('s') == Some(term)))
}

pub(super) fn boost_visible_terms(hits: &mut [Hit], words: &[String], decimal: Option<&str>) {
    let mut terms = Vec::new();
    for word in words {
        if tokenizer::has_bigrams(word) {
            terms.extend(query::bigrams(word));
        } else if word.len() > 1 && !word.bytes().all(|b| b.is_ascii_digit()) {
            terms.push(word.clone());
        }
        if terms.len() >= query::MAX_QUERY_TERMS {
            terms.truncate(query::MAX_QUERY_TERMS);
            break;
        }
    }
    if terms.is_empty() {
        return;
    }
    terms.sort_unstable();
    terms.dedup();
    let names = terms.iter().filter(|term| term.is_ascii()).count();
    let mut counts = vec![0usize; terms.len()];
    let mut matches = Vec::with_capacity(hits.len());
    for hit in hits.iter_mut() {
        let title = crate::content::utf8_prefix(&hit.title, SNIPPET_CHARS);
        let snippet = crate::content::utf8_prefix(&hit.snippet, SNIPPET_CHARS);
        let title = title.to_lowercase();
        let snippet = snippet.to_lowercase();
        let mut heading = 0;
        let mut visible = Vec::new();
        for (i, term) in terms.iter().enumerate() {
            if heading_match(&title, term) {
                heading += 1;
            } else if !visible_match(&snippet, term) {
                continue;
            }
            counts[i] += 1;
            visible.push(i);
        }
        if let Some(number) = decimal
            && visible.len() >= 2
            && visible.iter().filter(|&&i| terms[i].is_ascii()).count()
                >= super::required_matches(names)
            && (visible_match(&title, number) || visible_match(&snippet, number))
        {
            hit.score *= TITLE_BOOST * PHRASE_BOOST;
        }
        if visible.len() == terms.len()
            && words.iter().any(|w| tokenizer::has_bigrams(w))
            && words.iter().all(|w| visible_match(&snippet, w))
        {
            hit.score *= PHRASE_BOOST;
        }
        matches.push((
            heading == terms.len() && decimal.is_none_or(|n| visible_match(&title, n)),
            visible,
        ));
    }
    // Compare the frequency of distinct names. Without two names, a rare
    // ending split into several CJK bigrams can outweigh the topic.
    let weights: Vec<_> = counts
        .into_iter()
        .map(|n| match (names, n) {
            (0 | 1, _) => 1.0,
            (_, 0) => 0.0,
            _ => 1.0 / (n as f32).sqrt(),
        })
        .collect();
    let total: f32 = weights.iter().sum();
    if total == 0.0 {
        return;
    }
    for (hit, (heading, visible)) in hits.iter_mut().zip(matches) {
        hit.score *= 1.0 + visible.iter().map(|&i| weights[i]).sum::<f32>() / total;
        if heading && terms.len() > 1 {
            hit.score *= TITLE_BOOST;
        }
    }
}

// A hit can also enter through the ordinary word query. Require the
// qualifier again before granting the exact-reference bonus.
fn matches_reference(
    title: &str,
    path: &str,
    stem: &str,
    names: &HashSet<String>,
    words: &[String],
) -> bool {
    let contains = |text: &str, word: &str| {
        text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
            .any(|token| token.eq_ignore_ascii_case(word))
    };
    if names.is_empty() || !contains(title, stem) {
        return false;
    }
    if names.contains(stem) {
        if stem.bytes().any(|c| !c.is_ascii_digit()) {
            // Title and path must identify the same symbol. A type and its
            // factory may differ only in their initial capitalization.
            return title
                .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
                .any(|token| token == stem);
        }
        let path = url_words(path);
        return words
            .iter()
            .any(|w| w.bytes().any(|c| c.is_ascii_alphabetic()) && contains(&path, w));
    }
    if words.iter().any(|word| word.eq_ignore_ascii_case(stem))
        && names.iter().any(|owner| {
            !owner.eq_ignore_ascii_case(stem) && contains(title, owner) && contains(path, owner)
        })
    {
        return true;
    }
    names
        .iter()
        .filter_map(|name| name.rsplit_once('.'))
        .any(|(qualifier, member)| {
            member == stem
                && qualifier
                    .split('.')
                    .all(|part| contains(title, part) && contains(path, part))
        })
}

/// A standalone heading and matching file name identify the documented item
/// more precisely than an incidental occurrence in a short member title.
/// Plain phrases need all their words. Explicit symbols need a whole title token.
pub(super) fn rank_references(
    hits: &mut [Hit],
    words: &[String],
    identifiers: &HashSet<String>,
    query: &str,
) {
    let identifier = &words[0];
    for hit in hits.iter_mut() {
        let title = crate::content::utf8_prefix(&hit.title, SNIPPET_CHARS);
        let heading = title
            .split(['—', '–', '-', '|'])
            .next()
            .unwrap_or("")
            .trim();
        let path = hit
            .url
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if matches_reference(title, path, stem, identifiers, words) {
            hit.score *= TITLE_BOOST * PHRASE_BOOST;
            if words.windows(2).any(|pair| {
                pair[1].eq_ignore_ascii_case(stem)
                    && identifiers
                        .iter()
                        .any(|id| id.eq_ignore_ascii_case(&pair[0]))
            }) {
                hit.score *= PHRASE_BOOST;
            }
        } else if let Some((code, _)) = title.strip_prefix('`').and_then(|s| s.split_once('`'))
            && stem.bytes().any(|c| c.is_ascii_alphabetic())
            && code
                .trim_matches(['<', '>', '(', ')'])
                .eq_ignore_ascii_case(stem)
            && query
                .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'))
                .any(|word| word.trim_matches('.').eq_ignore_ascii_case(stem))
        {
            hit.score *= TITLE_BOOST;
        } else if heading.eq_ignore_ascii_case(identifier) && stem.eq_ignore_ascii_case(identifier)
        {
            let title = title.to_ascii_lowercase();
            if words.iter().all(|term| visible_match(&title, term)) {
                hit.score *= TITLE_BOOST;
            }
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
}
