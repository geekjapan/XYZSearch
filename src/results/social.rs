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
    Comment,
    Community,
    Video,
    Channel,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    UrlOnly,
    SearchSnippet,
    ProviderBody,
    ProviderMetadata,
    FeedMetadata,
    FeedSummary,
}

pub(super) fn provider(host: &str) -> Option<Provider> {
    match host {
        "x.com" | "www.x.com" | "mobile.x.com" | "twitter.com" | "www.twitter.com"
        | "mobile.twitter.com" | "m.twitter.com" => Some(Provider::X),
        "www.reddit.com" | "reddit.com" | "old.reddit.com" | "new.reddit.com" | "np.reddit.com"
        | "m.reddit.com" | "redd.it" => Some(Provider::Reddit),
        "www.youtube.com" | "youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be" => {
            Some(Provider::Youtube)
        }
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
        Provider::Reddit => reddit_target(url.host_str()? == "redd.it", &parts),
        Provider::Youtube => youtube_target(url, &parts),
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
            Provider::Reddit if self.kind == Kind::Comment => {
                Some(format!("social:reddit:t1_{id}"))
            }
            Provider::Reddit => Some(format!("social:reddit:t3_{id}")),
            Provider::Youtube => Some(format!("social:youtube:{id}")),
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

pub(crate) fn reddit_id(raw: &str) -> Option<String> {
    let id = raw.strip_prefix("t3_").unwrap_or(raw);
    (!id.is_empty() && id.len() <= 13 && id.bytes().all(|c| c.is_ascii_alphanumeric()))
        .then(|| id.to_ascii_lowercase())
}

fn reddit_target(short: bool, parts: &[&str]) -> (Kind, Option<String>) {
    if parts.is_empty() {
        return (Kind::Site, None);
    }
    let (kind, id) = if short {
        match parts {
            [id] => (Kind::Post, reddit_id(id)),
            _ => (Kind::Other, None),
        }
    } else {
        match parts {
            ["r", sub] if !sub.is_empty() => (Kind::Community, None),
            ["u" | "user", name] if !name.is_empty() => (Kind::Account, None),
            ["r", _, "comments", id]
            | ["r", _, "comments", id, _]
            | ["comments", id]
            | ["comments", id, _] => (Kind::Post, reddit_id(id)),
            ["r", _, "comments", post, _, id] | ["comments", post, _, id]
                if reddit_id(post).is_some() =>
            {
                (Kind::Comment, reddit_id(id))
            }
            _ => (Kind::Other, None),
        }
    };
    if matches!(kind, Kind::Post | Kind::Comment) && id.is_none() {
        (Kind::Other, None)
    } else {
        (kind, id)
    }
}

pub(crate) fn youtube_id(raw: &str) -> Option<String> {
    (raw.len() == 11
        && raw
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
    .then(|| raw.to_owned())
}

fn youtube_target(url: &Url, parts: &[&str]) -> (Kind, Option<String>) {
    if parts.is_empty() {
        return (Kind::Site, None);
    }
    let id = match (url.host_str(), parts) {
        (Some("youtu.be"), [id]) => youtube_id(id),
        (Some("youtu.be"), _) => None,
        (_, ["shorts", id]) => youtube_id(id),
        (_, ["watch"]) => {
            let mut candidates = url.query_pairs().filter(|(key, _)| key == "v");
            let first = candidates.next().and_then(|(_, value)| youtube_id(&value));
            first.filter(|_| candidates.next().is_none())
        }
        (_, [name, ..]) if name.starts_with('@') && name.len() > 1 => return (Kind::Channel, None),
        (_, ["channel" | "user" | "c", name, ..]) if !name.is_empty() => {
            return (Kind::Channel, None);
        }
        _ => None,
    };
    if id.is_some() {
        (Kind::Video, id)
    } else {
        (Kind::Other, None)
    }
}
