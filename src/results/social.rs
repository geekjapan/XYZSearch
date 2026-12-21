// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::settings::ResearchProvider as Provider;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Link {
    pub provider: Provider,
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub evidence: Evidence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Site,
    Account,
    Post,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    UrlOnly,
    SearchSnippet,
    ProviderBody,
    ProviderMetadata,
}

pub(super) fn provider(host: &str) -> Option<Provider> {
    match host {
        "x.com" | "www.x.com" | "mobile.x.com" | "twitter.com" | "www.twitter.com"
        | "mobile.twitter.com" | "m.twitter.com" => Some(Provider::X),
        _ => None,
    }
}

pub(crate) fn classify(raw: &str) -> Option<Link> {
    from_url(&Url::parse(raw).ok()?)
}

pub(super) fn from_url(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let provider = provider(url.host_str()?)?;
    let path = url.path().trim_end_matches('/');
    let parts: Vec<_> = path.split('/').skip(1).collect();
    let (kind, id) = match provider {
        Provider::X => x_target(&parts),
        Provider::Reddit | Provider::Youtube => return None,
    };
    Some(Link {
        provider,
        kind,
        id,
        evidence: Evidence::UrlOnly,
    })
}

impl Link {
    pub(super) fn key(self) -> Option<String> {
        let id = self.id?;
        match self.provider {
            Provider::X => Some(format!("social:x:{id}")),
            Provider::Reddit | Provider::Youtube => None,
        }
    }
}

pub(crate) fn x_id(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 19 || !raw.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let id = raw.parse::<u64>().ok()?;
    (id > 0).then(|| id.to_string())
}

pub(crate) fn x_handle(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn x_target(parts: &[&str]) -> (Kind, Option<String>) {
    let id = match parts {
        [] => return (Kind::Site, None),
        [name]
            if x_handle(name)
                && !matches!(
                    *name,
                    "i" | "home"
                        | "search"
                        | "explore"
                        | "settings"
                        | "login"
                        | "signup"
                        | "notifications"
                        | "messages"
                        | "compose"
                ) =>
        {
            return (Kind::Account, None);
        }
        ["i", "web", "status", id] => x_id(id),
        [name, "status" | "statuses", id] if x_handle(name) => x_id(id),
        [name, "status", id, "photo" | "video", n] if x_handle(name) && n.parse::<u8>().is_ok() => {
            x_id(id)
        }
        _ => None,
    };
    if id.is_some() {
        (Kind::Post, id)
    } else {
        (Kind::Other, None)
    }
}
