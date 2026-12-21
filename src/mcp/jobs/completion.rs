// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit completion events to a single administrator-provisioned receiver.
//! Checkpoints hold the operation only. No endpoint, content or client headers.
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Completion {
    Crawl,
    BatchScrape,
    Agent,
    Extract,
}

pub(crate) struct Destination(url::Url);

impl Destination {
    pub(crate) fn configured() -> Result<Self, String> {
        let invalid = "Configure an HTTPS or loopback XYZ_JOB_WEBHOOK_URL";
        let raw = std::env::var("XYZ_JOB_WEBHOOK_URL").map_err(|_| invalid)?;
        let url = url::Url::parse(&raw).map_err(|_| invalid)?;
        let local = matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
        if !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || !(local && url.scheme() == "http"
                || url.scheme() == "https" && crate::fetch::is_fetchable(&url))
        {
            return Err(invalid.to_string());
        }
        Ok(Self(url))
    }

    pub(crate) fn matches(&self, requested: &str) -> bool {
        self.0.as_str() == requested
    }

    pub(crate) async fn send(self, kind: Completion, id: &str) -> bool {
        let event = match kind {
            Completion::Crawl => "crawl.completed",
            Completion::BatchScrape => "batch_scrape.completed",
            Completion::Agent => "agent.completed",
            Completion::Extract => "extract.completed",
        };
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(5));
        if self.0.scheme() == "https" {
            builder = builder.dns_resolver(Arc::new(crate::fetch::public_resolver()));
        }
        let Ok(client) = builder.build() else {
            return false;
        };
        client
            .post(self.0)
            .header("Idempotency-Key", format!("{id}:{event}"))
            .json(&serde_json::json!({"type":event,"id":id,"success":true}))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }
}
