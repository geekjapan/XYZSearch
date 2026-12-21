// SPDX-License-Identifier: AGPL-3.0-or-later
//! Keep the site's full wait even when one request cannot wait that long.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::Url;

pub(crate) const MAX_RETRY_AFTER: Duration = Duration::from_secs(6);

struct Pause {
    started: Instant,
    duration: Duration,
}

impl Pause {
    fn remaining(&self) -> Duration {
        self.duration.saturating_sub(self.started.elapsed())
    }
}

#[derive(Default)]
pub(super) struct Pacing(Mutex<HashMap<String, Pause>>);

impl Pacing {
    /// Reserve a request start atomically. Concurrent fetches recheck after waking.
    pub(super) async fn reserve(&self, url: &Url, delay: Duration) -> Result<(), String> {
        if delay > MAX_RETRY_AFTER {
            return Err("robots.txt Crawl-delay exceeds the wait limit; request deferred".into());
        }
        loop {
            let remaining = self.pause(url, delay, false)?;
            if remaining.is_zero() {
                return Ok(());
            }
            if remaining > MAX_RETRY_AFTER {
                let seconds = remaining
                    .as_secs()
                    .saturating_add(u64::from(remaining.subsec_nanos() != 0));
                return Err(format!(
                    "request deferred; the site asks to retry after {seconds}"
                ));
            }
            tokio::time::sleep(remaining).await;
        }
    }

    /// Honor the hint for later requests to the host, including siblings and robots.txt.
    pub(super) fn retry_after(
        &self,
        response: &reqwest::Response,
    ) -> Result<Option<Duration>, String> {
        if !matches!(response.status().as_u16(), 429 | 503) {
            return Ok(None);
        }
        let delay = crate::robots::retry_after(response.headers());
        if let Some(duration) = delay {
            self.pause(response.url(), duration, true)?;
        }
        Ok(delay)
    }

    fn pause(&self, url: &Url, duration: Duration, extend: bool) -> Result<Duration, String> {
        let host = url
            .host_str()
            .ok_or("invalid request host")?
            .trim_end_matches('.');
        let mut hosts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let remaining = hosts.get(host).map(Pause::remaining).unwrap_or_default();
        if (!extend && !remaining.is_zero()) || duration <= remaining {
            return Ok(remaining);
        }
        if hosts.len() >= 512 && !hosts.contains_key(host) {
            hosts.retain(|_, pause| !pause.remaining().is_zero());
            if hosts.len() >= 512 {
                return Err("too many hosts waiting; request deferred".into());
            }
        }
        hosts.insert(
            host.to_owned(),
            Pause {
                started: Instant::now(),
                duration,
            },
        );
        Ok(remaining)
    }
}
