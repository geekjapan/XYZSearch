// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read counters from checkpoints, never result files or free-form errors.
use super::*;
use crate::localindex::files::{open_regular, read_bounded};
use serde::de::IgnoredAny;

const MAX_JOBS: usize = 512;
const MAX_THEMES: usize = 64;
const MAX_CHECKPOINT: u64 = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct Record {
    #[serde(skip)]
    interrupted: bool,
    theme: Option<Name>,
    progress: Counts,
    frontier: Option<Vec<IgnoredAny>>,
    pending: Option<Vec<IgnoredAny>>,
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
struct Counts {
    status: Phase,
    processed: u32,
    errors: u32,
    indexed: u32,
    completed_at_ms: Option<i64>,
    expires_at_ms: Option<i64>,
    exploration: Option<Exploration>,
}

#[derive(Deserialize)]
struct Exploration {
    remaining: Option<u32>,
    reason: Option<String>,
    #[serde(default)]
    failures: BTreeMap<String, u32>,
}

fn checkpoint(folder: &Path, now: u64) -> Result<Option<Record>, ()> {
    if !folder.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(());
    }
    let bytes = read_bounded(&folder.join("state"), MAX_CHECKPOINT).map_err(|_| ())?;
    let mut job: Record = serde_json::from_slice(&bytes).map_err(|_| ())?;
    let p = &mut job.progress;
    p.completed_at_ms = p
        .completed_at_ms
        .filter(|ms| *ms >= 1000 && *ms / 1000 <= now as i64);
    if p.expires_at_ms.is_some_and(|ms| ms / 1000 <= now as i64) {
        return Ok(None);
    }
    if p.errors > p.processed || p.indexed > p.processed {
        return Err(());
    }
    if matches!(p.status, Phase::Running | Phase::Queued)
        && let Ok(file) = open_regular(&folder.join("lock"))
        && file.try_lock().is_ok()
    {
        p.status = Phase::Paused;
        job.interrupted = true;
    }
    Ok(Some(job))
}

fn reason(raw: &str) -> &'static str {
    match raw {
        "challenge" => "challenge",
        "login_required" => "login_required",
        "access_denied" => "access_denied",
        "rate_limited" => "rate_limited",
        "indeterminate" => "indeterminate",
        "robots" => "robots",
        "ssrf" => "ssrf",
        "timeout" => "timeout",
        "upstream" => "upstream",
        "redirect" => "redirect",
        "validation" => "validation",
        "body" => "body",
        "fetch" => "fetch",
        _ => "unknown",
    }
}

impl Record {
    fn remaining(&self) -> Option<usize> {
        self.frontier.as_ref().map(Vec::len).or_else(|| {
            self.progress
                .exploration
                .as_ref()?
                .remaining
                .map(|n| n as usize)
        })
    }

    fn reasons(&self) -> BTreeMap<&'static str, u64> {
        let mut unknown = u64::from(self.progress.errors);
        let mut result = BTreeMap::new();
        if let Some(report) = &self.progress.exploration {
            for (kind, &n) in &report.failures {
                let n = u64::from(n);
                let Some(left) = unknown.checked_sub(n) else {
                    return BTreeMap::from([("unknown", u64::from(self.progress.errors))]);
                };
                unknown = left;
                *result.entry(reason(kind)).or_default() += n;
            }
        }
        if unknown > 0 {
            *result.entry("unknown").or_default() += unknown;
        }
        result
    }

    fn stop(&self) -> Option<&'static str> {
        let p = &self.progress;
        if matches!(p.status, Phase::Running | Phase::Queued) {
            return None;
        }
        if self.interrupted {
            return Some("interrupted");
        }
        Some(
            match p
                .exploration
                .as_ref()
                .and_then(|item| item.reason.as_deref())
            {
                Some("page_budget") => "page_budget",
                Some("coverage_saturated") => "coverage_saturated",
                Some("frontier_exhausted") => "frontier_exhausted",
                Some("cancelled") => "cancelled",
                _ => "unknown",
            },
        )
    }

    fn overview(&self) -> Value {
        let p = &self.progress;
        json!({"state": p.status, "successes":p.processed - p.errors,
            "remaining":self.remaining(), "indexed":p.indexed, "errors":p.errors,
            "reasons":self.reasons(), "reason":self.stop(),
            "pending_index":self.pending.as_ref().map(Vec::len),
            "completed_at":p.completed_at_ms.map(|ms| ms/1000)})
    }
}

fn latest(base: &Path, name: &str, now: u64) -> Value {
    let file = base.join("latest");
    if matches!(file.try_exists(), Ok(false)) {
        return json!({"state":"not_run"});
    }
    let latest = read_bounded(&file, 32)
        .ok()
        .and_then(|id| dir(std::str::from_utf8(&id).ok()?).ok());
    match latest.and_then(|folder| checkpoint(&folder, now).ok()) {
        Some(Some(job)) if job.theme.as_ref().is_some_and(|t| t.name == name) => job.overview(),
        Some(None) => json!({"state":"expired"}),
        _ => json!({"state":"unknown"}),
    }
}

fn index(theme: &Theme, base: &Path) -> Option<Value> {
    let _guard = if theme.isolated() {
        let file = open_regular(&base.join("lock")).ok()?;
        file.try_lock_shared().ok()?;
        Some(file)
    } else {
        None
    };
    let Some(path) = theme.index_path().ok()? else {
        return Some(json!({"state":"not_built"}));
    };
    let mut inventory = LocalIndex::open(&path).ok()?.dashboard()?;
    if theme.isolated() {
        inventory.generation = theme.active().ok()?;
    }
    let mut data = json!(inventory);
    data["state"] = json!("ready");
    Some(data)
}

fn theme(name: &str, now: u64) -> Option<Value> {
    let base = path(name).ok()?;
    if !base.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let bytes = read_bounded(&base.join("theme.json"), 128 * 1024).ok()?;
    let mut item: Theme = serde_json::from_slice(&bytes).ok()?;
    if item.name != name || item.validate().is_err() {
        return None;
    }
    let index = index(&item, &base).unwrap_or_else(|| json!({"state":"unavailable"}));
    let due = (item.interval_hours > 0)
        .then(|| crate::localindex::dashboard::due(&base, now))
        .flatten();
    Some(
        json!({"name":name, "index":index,"interval_hours":item.interval_hours,
        "due":due, "latest":latest(&base,name,now)}),
    )
}

#[derive(Default, Serialize)]
struct Totals {
    completed: usize,
    partially_completed: usize,
    queued: usize,
    running: usize,
    paused: usize,
    cancelled: usize,
    failed: usize,
    unknown: usize,
    successes: u64,
    errors: u64,
    remaining: usize,
    remaining_unknown: usize,
    reasons: BTreeMap<&'static str, u64>,
    stops: BTreeMap<&'static str, usize>,
}

impl Totals {
    fn add(&mut self, record: &Record) {
        let p = &record.progress;
        match p.status {
            Phase::Completed => self.completed += 1,
            Phase::PartiallyCompleted => self.partially_completed += 1,
            Phase::Queued => self.queued += 1,
            Phase::Running => self.running += 1,
            Phase::Paused => self.paused += 1,
            Phase::Cancelled => self.cancelled += 1,
            Phase::Failed => self.failed += 1,
        }
        self.errors += u64::from(p.errors);
        self.successes += u64::from(p.processed - p.errors);
        if let Some(count) = record.remaining() {
            self.remaining += count;
        } else {
            self.remaining_unknown += 1;
        }
        if let Some(reason) = record.stop() {
            *self.stops.entry(reason).or_default() += 1;
        }
        for (reason, n) in record.reasons() {
            *self.reasons.entry(reason).or_default() += n;
        }
    }
}

pub(crate) fn summary(now: u64) -> Value {
    let mut jobs = Totals::default();
    let mut themes = BTreeMap::new();
    let mut truncated = false;
    let mut unreadable = false;
    for (path, limit, theme_dir) in [
        (super::super::root(), MAX_JOBS, false),
        (root(), MAX_THEMES, true),
    ] {
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                unreadable = true;
                continue;
            }
        };
        let mut visited = 0;
        for entry in entries {
            let Ok(entry) = entry else {
                unreadable = true;
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !theme_dir && dir(&name).is_err() {
                continue;
            }
            if visited == limit {
                truncated = true;
                break;
            }
            visited += 1;
            if theme_dir {
                if let Some(data) = theme(&name, now) {
                    themes.insert(name, data);
                } else {
                    unreadable = true;
                }
            } else {
                match checkpoint(&entry.path(), now) {
                    Ok(Some(record)) => jobs.add(&record),
                    Ok(None) => {}
                    Err(()) => jobs.unknown += 1,
                }
            }
        }
    }
    json!({"jobs":jobs,"themes":themes.into_values().collect::<Vec<_>>(),
        "truncated":truncated,"unreadable":unreadable})
}
