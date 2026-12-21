// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read index statistics from the active reader, without retrieving page bodies.
use super::*;
use serde::Serialize;
use tantivy::{DocSet, TERMINATED};

#[derive(Default, Serialize)]
pub(crate) struct Inventory {
    documents: u64,
    languages: BTreeMap<&'static str, u64>,
    updated_at: Option<u64>,
    due: Option<usize>,
    pub(crate) generation: Option<String>,
}

fn language(raw: &[u8]) -> &'static str {
    let value = std::str::from_utf8(raw)
        .unwrap_or_default()
        .split(['-', '_'])
        .next()
        .unwrap_or_default();
    crate::locales::LOCALES
        .iter()
        .find(|known| known.id.eq_ignore_ascii_case(value))
        .map_or("unknown", |known| known.id)
}

pub(crate) fn due(path: &Path, now: u64) -> Option<usize> {
    use crate::crawler::metadata::{URL_META_FILE, UrlMetaStore};
    if !path.join(URL_META_FILE).is_file() {
        return None;
    }
    let store = UrlMetaStore::load(path).ok()?;
    Some(
        store
            .entries()
            .filter(|entry| entry.next_recrawl_at <= now)
            .count(),
    )
}

impl LocalIndex {
    pub(crate) fn dashboard(&self) -> Option<Inventory> {
        let searcher = self.reader.searcher();
        let now = crate::localindex::schedule::unix_now();
        let mut result = Inventory {
            documents: searcher.num_docs(),
            due: due(&self.path, now),
            generation: self.generation.clone(),
            ..Default::default()
        };
        let mut latest = 0;
        let mut known_times = true;
        for segment in searcher.segment_readers() {
            if segment.num_docs() == 0 {
                continue;
            }
            let inverted = segment.inverted_index(self.fields.lang).ok()?;
            let mut terms = inverted.terms().stream().ok()?;
            while let Some((term, info)) = terms.next() {
                let mut count = u64::from(info.doc_freq);
                if segment.has_deletes() {
                    let mut postings = inverted
                        .read_postings_from_terminfo(info, IndexRecordOption::Basic)
                        .ok()?;
                    while postings.doc() != TERMINATED {
                        if segment.is_deleted(postings.doc()) {
                            count -= 1;
                        }
                        postings.advance();
                    }
                }
                if count != 0 {
                    *result.languages.entry(language(term)).or_default() += count;
                }
            }
            if let Ok(column) = segment.fast_fields().u64(INDEXED_AT) {
                let last = if segment.has_deletes() {
                    segment
                        .doc_ids_alive()
                        .filter_map(|id| column.first(id))
                        .max()
                        .unwrap_or_default()
                } else {
                    column.max_value()
                };
                latest = latest.max(last);
            } else {
                known_times = false;
            }
        }
        let missing = result
            .documents
            .checked_sub(result.languages.values().sum())?;
        if missing != 0 {
            *result.languages.entry("unknown").or_default() += missing;
        }
        result.updated_at = (known_times && (1..=now).contains(&latest)).then_some(latest);
        Some(result)
    }
}
