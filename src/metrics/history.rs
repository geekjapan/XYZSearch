// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fixed UTC buckets shared by the server and its isolated tool sessions.
//! The recording path takes no user text, performs no I/O and never waits.
use serde::Serialize;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

const HOURS: usize = 7 * 24;
const MAX_TOOLS: usize = 128;

pub(crate) enum LocalOutcome {
    Hit,
    Empty,
    Failed,
}

#[derive(Debug, Default, Clone, Serialize)]
pub(crate) struct Hour {
    hour: u64,
    attempts: u64,
    successes: u64,
    empty: u64,
    decisions: u64,
    fallbacks: u64,
    tools: BTreeMap<String, u64>,
    sample: Option<Sample>,
}

#[derive(Debug, Default, Clone, Serialize)]
struct Sample {
    time: u64,
    cpu_percent: Option<f64>,
    rss_bytes: Option<u64>,
    disk_used_bytes: Option<u64>,
    disk_total_bytes: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    started: u64,
    dropped: u64,
    hours: Vec<Hour>,
}

#[derive(Debug)]
pub(crate) struct History {
    started: u64,
    dropped: AtomicU64,
    hours: Mutex<VecDeque<Hour>>,
}

fn now() -> u64 {
    crate::localindex::schedule::unix_now()
}

impl History {
    pub(crate) fn new() -> Self {
        Self {
            started: now(),
            dropped: AtomicU64::new(0),
            hours: Mutex::default(),
        }
    }

    fn record(&self, at: u64, update: impl FnOnce(&mut Hour)) {
        let Ok(mut hours) = self.hours.try_lock() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let hour = at / 3600 * 3600;
        if hours.back().is_some_and(|last| last.hour > hour) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        while hours
            .front()
            .is_some_and(|first| first.hour + HOURS as u64 * 3600 <= hour)
        {
            hours.pop_front();
        }
        if hours.back().is_none_or(|last| last.hour != hour) {
            hours.push_back(Hour {
                hour,
                ..Hour::default()
            });
        }
        if let Some(last) = hours.back_mut() {
            update(last);
        }
    }

    pub(crate) fn search(&self, local: Option<LocalOutcome>, fallback: Option<bool>) {
        self.record(now(), |row| {
            if let Some(outcome) = local {
                row.attempts += 1;
                row.successes += u64::from(!matches!(outcome, LocalOutcome::Failed));
                row.empty += u64::from(matches!(outcome, LocalOutcome::Empty));
            }
            if let Some(used) = fallback {
                row.decisions += 1;
                row.fallbacks += u64::from(used);
            }
        });
    }

    pub(crate) fn tool(&self, registered: &str) {
        self.record(now(), |row| {
            if registered.len() > 64
                || (row.tools.len() >= MAX_TOOLS && !row.tools.contains_key(registered))
            {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            *row.tools.entry(registered.to_owned()).or_default() += 1;
        });
    }

    pub(crate) fn snapshot(&self) -> Option<Snapshot> {
        let cutoff = now().saturating_sub(HOURS as u64 * 3600);
        let hours = self
            .hours
            .lock()
            .ok()?
            .iter()
            .filter(|row| row.hour > cutoff)
            .cloned()
            .collect();
        Some(Snapshot {
            started: self.started,
            dropped: self.dropped.load(Ordering::Relaxed),
            hours,
        })
    }

    pub(crate) fn sample(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(self);
        runtime.spawn(async move {
            let mut previous = None;
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let Some(history) = weak.upgrade() else {
                    break;
                };
                let Ok((sample, next)) =
                    tokio::task::spawn_blocking(move || resources(previous)).await
                else {
                    history.dropped.fetch_add(1, Ordering::Relaxed);
                    previous = None;
                    continue;
                };
                previous = next;
                history.record(sample.time, |row| row.sample = Some(sample));
            }
        });
    }
}

type Cpu = (u64, u64);

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn resources(previous: Option<Cpu>) -> (Sample, Option<Cpu>) {
    let sample = |name| std::fs::read_to_string(name).ok();
    let mut point = Sample {
        time: now(),
        ..Sample::default()
    };
    point.rss_bytes = sample("/proc/self/status").and_then(|status| {
        status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    });
    let current = sample("/proc/stat").and_then(|stat| {
        let ticks = stat
            .lines()
            .next()?
            .strip_prefix("cpu ")?
            .split_whitespace()
            .take(8)
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let idle = ticks.get(3)? + ticks.get(4)?;
        Some((ticks.iter().sum(), idle))
    });
    if let (Some((total, idle)), Some((old_total, old_idle))) = (current, previous)
        && total > old_total
        && idle >= old_idle
        && idle - old_idle <= total - old_total
    {
        point.cpu_percent =
            Some((1. - (idle - old_idle) as f64 / (total - old_total) as f64) * 100.);
    }
    let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: "." is NUL-terminated, and statvfs initializes the output on success.
    if unsafe { libc::statvfs(c".".as_ptr(), space.as_mut_ptr()) } == 0 {
        // SAFETY: the call above succeeded.
        let stats = unsafe { space.assume_init() };
        point.disk_total_bytes = stats.f_blocks.checked_mul(stats.f_frsize);
        point.disk_used_bytes = stats
            .f_blocks
            .checked_sub(stats.f_bfree)
            .and_then(|n| n.checked_mul(stats.f_frsize));
    }
    (point, current)
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn resources(_: Option<Cpu>) -> (Sample, Option<Cpu>) {
    (
        Sample {
            time: now(),
            ..Sample::default()
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_metrics_collector_does_not_interrupt_a_real_local_search() {
        use crate::localindex::{LocalIndex, Page};
        use crate::{Query, SearchRequest, Searcher, Settings};
        let dir = tempfile::tempdir().unwrap();
        {
            let index = LocalIndex::open_for_write(dir.path()).unwrap();
            index
                .add(&Page {
                    url: "https://local.invalid/",
                    title: "needle",
                    body: "sample",
                    snippet: "",
                    lang: "en",
                })
                .unwrap();
            index.commit().unwrap();
        }
        let mut settings = Settings::defaults();
        settings.engines.clear();
        settings.general.enable_metrics = true;
        settings.mcp.auth_token = "test-only".into();
        settings.search.local_index_path = dir.path().display().to_string();
        settings.search.wikipedia_index_path.clear();
        let searcher = Searcher::new(settings).unwrap();
        let history = searcher.metrics.history.as_ref().unwrap().clone();
        let failed = history.clone();
        assert!(
            std::thread::spawn(move || {
                let _guard = failed.hours.lock().unwrap();
                panic!("simulate a failed aggregate update");
            })
            .join()
            .is_err()
        );
        let query = SearchRequest::new(Query::parse("needle", &searcher.registry, &[]));
        assert_eq!(searcher.search(query).await.results.len(), 1);
        assert!(history.snapshot().is_none());
        assert_eq!(history.dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn tool_cardinality_and_retained_hours_bound_the_report_size() {
        let history = History::new();
        for id in 0..MAX_TOOLS + 1 {
            history.tool(&format!("{id:064}"));
        }
        history.tool(&"a".repeat(65));
        let mut sample = history.snapshot().unwrap().hours.remove(0);
        assert_eq!(sample.tools.len(), MAX_TOOLS);
        assert_eq!(history.dropped.load(Ordering::Relaxed), 2);
        sample.tools.values_mut().for_each(|v| *v = u64::MAX);
        let bytes = serde_json::to_vec(&vec![sample; HOURS]).unwrap().len();
        assert!(bytes < 2 * 1024 * 1024);
    }

    #[test]
    fn retention_is_bounded_and_collection_failure_cannot_block_a_search() {
        let h = History::new();
        for hour in 0..200 {
            h.record(hour * 3600, |row| row.attempts += 1);
        }
        let rows = h.hours.lock().unwrap();
        assert_eq!(rows.len(), 168);
        assert_eq!(rows.front().unwrap().hour, 32 * 3600);
        h.search(Some(LocalOutcome::Hit), Some(false));
        assert_eq!(h.dropped.load(Ordering::Relaxed), 1);
        drop(rows);
        h.search(Some(LocalOutcome::Failed), Some(true));
        h.search(Some(LocalOutcome::Empty), Some(false));
        h.search(None, Some(true));
        let snapshot = h.snapshot().unwrap();
        assert_eq!(snapshot.hours.len(), 1);
        let current = &snapshot.hours[0];
        assert_eq!(
            (current.attempts, current.successes, current.empty),
            (2, 1, 1)
        );
        assert_eq!((current.decisions, current.fallbacks), (3, 2));
    }
}
