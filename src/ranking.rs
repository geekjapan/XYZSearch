// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local crawl signals for reranking lexical matches.
use crate::crawl::normalize_url;
use crate::web::crawl_api::CrawledPage;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

#[derive(Serialize, Deserialize)]
struct Source {
    url: String,
    updated: Option<i64>,
    links: BTreeMap<String, String>,
}

fn timestamp(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .or_else(|_| DateTime::parse_from_rfc2822(value))
        .map(|time| time.timestamp())
        .ok()
        .or_else(|| {
            Some(
                NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .ok()?
                    .and_hms_opt(0, 0, 0)?
                    .and_utc()
                    .timestamp(),
            )
        })
}

pub(crate) const DIRECTORY: &str = "link-graph";
/// Replace a source's outbound links, or forget it on removal.
pub fn record(path: &str, page: &CrawledPage, links: &[String]) -> Result<(), String> {
    static ANCHOR: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\[([^\]\n]{1,160})\]\((https?://[^)\s]+)\)").unwrap());
    let root = Path::new(path).join(DIRECTORY);
    let url = normalize_url(&page.url).ok_or("invalid source URL")?;
    let file = root.join(format!(
        "{}.json",
        crate::crawl::body_digest(url.as_bytes()).trim_start_matches("sha256:")
    ));
    let robots = page.directives();
    if page.status != "ok" || robots.noindex {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            Ok(()) => revision(&root),
            _ => Ok(()),
        };
    }
    let mut links: BTreeMap<_, _> = links
        .iter()
        .take(crate::crawl::MAX_PAGE_LINKS)
        .filter(|_| !robots.nofollow)
        .filter_map(|link| normalize_url(link))
        .filter(|target| target != &url)
        .map(|link| (link, String::new()))
        .collect();
    for cap in ANCHOR.captures_iter(page.markdown.as_deref().unwrap_or("")) {
        if let Some(target) = normalize_url(&cap[2])
            && let Some(label) = links.get_mut(&target)
            && label.is_empty()
        {
            *label = cap[1].to_lowercase();
        }
    }
    let now = Utc::now().timestamp();
    let updated = [&page.modified, &page.published, &page.last_modified]
        .into_iter()
        .flatten()
        .filter_map(|s| timestamp(s))
        .find(|t| *t <= now);
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let temp = tempfile::NamedTempFile::new_in(&root).map_err(|e| e.to_string())?;
    serde_json::to_writer(
        &temp,
        &Source {
            url,
            updated,
            links,
        },
    )
    .map_err(|e| e.to_string())?;
    temp.persist(file).map_err(|e| e.to_string())?;
    revision(&root)
}

// Directory timestamps cannot distinguish writes within the same clock tick.
fn revision(root: &Path) -> Result<(), String> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|e| e.to_string())?;
    let mut marker = tempfile::NamedTempFile::new_in(root).map_err(|e| e.to_string())?;
    marker.write_all(&id).map_err(|e| e.to_string())?;
    marker
        .persist(root.join("revision"))
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Default)]
struct Signal {
    rank: f32,
    updated: Option<i64>,
    anchors: String,
}
#[derive(Default)]
pub(crate) struct Graph(BTreeMap<String, Signal>);

pub(crate) struct Cache {
    path: PathBuf,
    snapshot: Mutex<Option<([u8; 16], Arc<Graph>)>>,
}

impl Cache {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.join(DIRECTORY),
            snapshot: Mutex::new(None),
        }
    }

    pub fn load(&self) -> Option<Arc<Graph>> {
        let mut cached = self.snapshot.lock().ok()?;
        let modified: [u8; 16] = std::fs::read(self.path.join("revision"))
            .ok()?
            .try_into()
            .ok()?;
        if let Some((stamp, graph)) = &*cached
            && *stamp == modified
        {
            return Some(graph.clone());
        }
        let graph = Arc::new(Graph::read(&self.path).ok()?);
        *cached = Some((modified, graph.clone()));
        Some(graph)
    }
}

impl Graph {
    fn read(path: &Path) -> std::io::Result<Self> {
        let mut sources = Vec::<Source>::new();
        for entry in std::fs::read_dir(path)? {
            let file = entry?.path();
            if file.extension().is_some_and(|e| e == "json") {
                sources.push(serde_json::from_slice(&std::fs::read(file)?)?);
            }
        }
        sources.sort_by(|a, b| a.url.cmp(&b.url));
        let n = sources.len();
        let ids: BTreeMap<_, _> = sources
            .iter()
            .enumerate()
            .map(|(i, s)| (s.url.clone(), i))
            .collect();
        let mut signals: Vec<_> = sources
            .iter()
            .map(|s| Signal {
                updated: s.updated,
                ..Default::default()
            })
            .collect();
        let mut edges = Vec::with_capacity(n);
        for source in sources {
            let mut destinations = Vec::new();
            for (target, label) in source.links {
                if let Some(&id) = ids.get(&target) {
                    destinations.push(id);
                    let anchors = &mut signals[id].anchors;
                    if anchors.len() < 4096 && !label.is_empty() {
                        anchors.push_str(&label);
                        anchors.push('\n');
                    }
                }
            }
            edges.push(destinations);
        }
        // PageRank scaled to mean one. Redistribute dangling mass uniformly.
        let mut rank = vec![1.0f64; n];
        for _ in 0..20 {
            let mut next = vec![0.15; n];
            let mut dangling = 0.;
            for (targets, mass) in edges.iter().zip(&rank) {
                if targets.is_empty() {
                    dangling += mass;
                } else {
                    let share = 0.85 * mass / targets.len() as f64;
                    for &id in targets {
                        next[id] += share;
                    }
                }
            }
            for value in &mut next {
                *value += 0.85 * dangling / n as f64;
            }
            rank = next;
        }
        for (signal, value) in signals.iter_mut().zip(rank) {
            signal.rank = value as f32;
        }
        Ok(Self(ids.into_keys().zip(signals).collect()))
    }

    pub fn rerank(&self, hits: &mut [crate::localindex::Hit], words: &[String]) {
        let now = Utc::now().timestamp();
        for hit in hits.iter_mut() {
            if let Some(url) = normalize_url(&hit.url)
                && let Some(signal) = self.0.get(&url)
            {
                let age = signal
                    .updated
                    .map(|t| now.saturating_sub(t).max(0) as f32 / 86400.);
                let fresh = age.map_or(0., |days| 0.1 / (1. + days / 30.));
                let matches = words
                    .iter()
                    .filter(|word| signal.anchors.contains(word.as_str()))
                    .count();
                let anchor = 0.2 * matches as f32 / words.len() as f32;
                let authority = 0.15 * (signal.rank - 1.).max(0.) / signal.rank.max(1.);
                hit.score *= 1. + fresh + anchor + authority;
            }
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::localindex::{LocalIndex, Page};
    fn page(url: &str) -> CrawledPage {
        CrawledPage {
            body_source: None,
            visibility: None,
            url: url.into(),
            depth: 0,
            fetched_at: None,
            chunks: None,
            status: "ok",
            error: None,
            error_kind: None,
            retry_after_secs: None,
            title: None,
            last_modified: None,
            etag: None,
            digest: None,
            author: None,
            published: None,
            modified: None,
            robots: None,
            next: None,
            prev: None,
            redirects: 0,
            media_type: None,
            markdown: None,
            links: None,
            fingerprint: None,
            truncated: false,
            elapsed_ms: 0,
            alternates: None,
            language: None,
            description: None,
            canonical: None,
            image: None,
            feeds: None,
            alternatives: Vec::new(),
            records: None,
        }
    }
    #[test]
    fn local_crawl_quality() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let writer = LocalIndex::open_for_write(dir.path()).unwrap();
        let a = "https://example.org/a";
        let b = "https://example.org/b";
        for url in [a, b] {
            writer
                .add(&Page {
                    url,
                    title: "Rust 検索",
                    body: "Rust 検索",
                    lang: "ja",
                    snippet: "",
                })
                .unwrap();
            record(path, &page(url), &[]).unwrap();
        }
        writer.commit().unwrap();
        let index = LocalIndex::open(dir.path()).unwrap();
        let best = |q| index.search(q, 1).unwrap().remove(0).url;
        let mut hub = page("https://example.org/hub");
        record(path, &hub, &[b.into()]).unwrap();
        assert_eq!(best("Rust"), b);
        record(path, &hub, &[a.into()]).unwrap();
        assert_eq!(best("Rust"), a);
        hub.markdown = Some(format!("[Rust]({a}) [検索]({b})"));
        record(path, &hub, &[a.into(), b.into()]).unwrap();
        assert_eq!(best("Rust"), a);
        assert_eq!(best("検索"), b);
        assert_eq!(
            index.search_range("検索", 1..2, &[], &[], false).unwrap()[0].url,
            a
        );
        hub.robots = Some("noindex".into());
        record(path, &hub, &[]).unwrap();
        let mut fresh = page(b);
        fresh.modified = Some(chrono::Utc::now().to_rfc3339());
        record(path, &fresh, &[]).unwrap();
        assert_eq!(best("Rust"), b);
    }
}
