// SPDX-License-Identifier: AGPL-3.0-or-later
//! Consume only the fixed daily counters produced by retirement.py --dashboard.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

const DAY: u64 = 86_400;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    schema: u8,
    first: Option<u64>,
    last: Option<u64>,
    unclassified: u32,
    days: Vec<Day>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Day {
    day: u64,
    requests: u32,
    firecrawl: u32,
    standby: u32,
    blocked: u32,
    missing_reason: u32,
}

fn checked(path: &Path, now: u64) -> Option<Value> {
    let bytes = crate::localindex::files::read_bounded(path, 4096).ok()?;
    let mut export: Export = serde_json::from_slice(&bytes).ok()?;
    if export.schema != 1 || export.days.len() > 7 {
        return None;
    }
    let cutoff = (now / DAY).saturating_sub(6) * DAY;
    let mut previous = None;
    for row in &export.days {
        let total = row
            .firecrawl
            .checked_add(row.standby)?
            .checked_add(row.blocked)?;
        if row.requests == 0
            || total > row.requests
            || row.missing_reason > row.requests
            || row.day % DAY != 0
            || row.day > now
            || previous.is_some_and(|day| day >= row.day)
        {
            return None;
        }
        previous = Some(row.day);
    }
    match (export.first, export.last) {
        (None, None) if export.days.is_empty() => {}
        (Some(first), Some(last))
            if first <= last
                && last <= now
                && first / DAY == export.days.first()?.day / DAY
                && last / DAY == export.days.last()?.day / DAY => {}
        _ => return None,
    }
    export.days.retain(|row| row.day >= cutoff);
    if export.first.is_some_and(|first| first < cutoff) {
        export.first = None;
    }
    let state = match export.last {
        None => "empty",
        Some(last) if now - last > DAY => "stale",
        _ => "ready",
    };
    let mut data = json!(export);
    data["state"] = json!(state);
    Some(data)
}

pub(super) fn summary(now: u64) -> Value {
    let Some(path) = std::env::var_os("XYZ_DASHBOARD_GATEWAY").filter(|p| !p.is_empty()) else {
        return json!({"state":"unconfigured"});
    };
    checked(Path::new(&path), now).unwrap_or_else(|| json!({"state":"unavailable"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_rejects_untrusted_shapes_dates_and_denominators() {
        let path = tempfile::NamedTempFile::new().unwrap();
        let now = 20000 * DAY + 200;
        let day = now - 200;
        let data = json!({"schema":1, "first":now-10, "last":now, "unclassified":2,
            "days":[{"day":day, "requests":6, "firecrawl":1, "standby":2, "blocked":1,"missing_reason":1}]});
        for (key, bad) in [
            ("standby", json!(6)),
            ("day", json!(day + DAY)),
            ("day", json!(day + 1)),
            ("requests", json!(0)),
            ("private", json!("private-message")),
        ] {
            let mut malformed = data.clone();
            malformed["days"][0][key] = bad;
            std::fs::write(path.path(), malformed.to_string()).unwrap();
            assert!(checked(path.path(), now).is_none());
        }
        std::fs::write(path.path(), " ".repeat(4097)).unwrap();
        assert!(checked(path.path(), now).is_none());
        std::fs::write(path.path(), data.to_string()).unwrap();
        let result = checked(path.path(), now).unwrap();
        assert_eq!(result["days"], data["days"]);
        assert_eq!(result["state"], "ready");
        let stale = checked(path.path(), now + 8 * DAY).unwrap();
        assert_eq!(stale["state"], "stale");
        assert_eq!(stale["days"], json!([]));
    }
}
