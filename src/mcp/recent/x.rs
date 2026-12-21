// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::results::social::{x_handle, x_id};

#[derive(Serialize, JsonSchema)]
pub(super) struct Post {
    id: String,
    published_at: String,
    author: Option<Author>,
    display_requirements: &'static str,
}

#[derive(Serialize, JsonSchema)]
struct Author {
    handle: String,
    name: String,
    url: String,
    avatar_url: Option<String>,
}

pub(super) enum Request<'a> {
    Search { query: &'a str, start: NaiveDate },
    Lookup(&'a str),
}

impl api::Api<'_> {
    pub(super) async fn x_posts(&mut self, request: Request<'_>) -> Result<Vec<Item>, Reason> {
        let fields = [
            (
                "tweet.fields",
                "created_at,public_metrics,author_id,note_tweet",
            ),
            ("expansions", "author_id"),
            ("user.fields", "name,username,profile_image_url,protected"),
        ];
        let (data, id) = match request {
            Request::Search { query, start } => {
                let limit = SEARCH_LIMIT.to_string();
                let date = format!("{start}T00:00:00Z");
                let mut params = fields.to_vec();
                params.extend([
                    ("query", query),
                    ("max_results", &limit),
                    ("start_time", &date),
                ]);
                (self.get("/2/tweets/search/recent", &params).await?, None)
            }
            Request::Lookup(id) => (
                self.get(&format!("/2/tweets/{id}"), &fields).await?,
                Some(id),
            ),
        };
        if let Some(error) = data["errors"].as_array().and_then(|list| list.first()) {
            let reason = match error["type"].as_str().and_then(|t| t.rsplit('/').next()) {
                Some("resource-not-found") => Reason::NotFound,
                Some("not-authorized-for-resource" | "client-forbidden" | "missing-scopes") => {
                    Reason::AccessDenied
                }
                Some("usage-capped" | "credits-depleted") => Reason::QuotaExceeded,
                _ => Reason::ProviderError,
            };
            if data["data"].is_null() {
                return Err(reason);
            }
            self.stats.warning = Some(reason);
        }
        self.stats.has_more = data["meta"]["next_token"]
            .as_str()
            .is_some_and(|s| !s.is_empty());
        if id.is_none() && data["meta"]["result_count"] == 0 && data["errors"].is_null() {
            return Ok(Vec::new());
        }
        let rows = if id.is_some() {
            std::slice::from_ref(&data["data"])
        } else {
            data["data"]
                .as_array()
                .ok_or(Reason::InvalidResponse)?
                .as_slice()
        };
        let users = data["includes"]["users"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut items = Vec::new();
        for row in rows.iter().take(SEARCH_LIMIT) {
            match post(row, users, id) {
                Ok(item) => items.push(item),
                Err(why) => self.stats.warning = Some(why),
            }
        }
        if items.is_empty()
            && let Some(why) = self.stats.warning
        {
            return Err(why);
        }
        Ok(items)
    }
}

fn post(row: &Value, users: &[Value], requested: Option<&str>) -> Result<Item, Reason> {
    let id = row["id"]
        .as_str()
        .and_then(x_id)
        .ok_or(Reason::InvalidResponse)?;
    if requested.is_some_and(|expected| expected != id) {
        return Err(Reason::InvalidResponse);
    }
    let user = row["author_id"]
        .as_str()
        .and_then(|author| users.iter().find(|u| u["id"] == author));
    if user.is_some_and(|u| u["protected"] == true) {
        return Err(Reason::Private);
    }
    let author = user.and_then(|user| {
        let name = user["username"].as_str().filter(|name| x_handle(name))?;
        Some(Author {
            handle: format!("@{name}"),
            name: user["name"].as_str()?.to_owned(),
            url: format!("https://x.com/{name}"),
            avatar_url: user["profile_image_url"]
                .as_str()
                .filter(|url| url.starts_with("https://pbs.twimg.com/"))
                .map(str::to_owned),
        })
    });
    let handle = author
        .as_ref()
        .map(|a| a.handle.trim_start_matches('@'))
        .unwrap_or("i");
    let text = row["note_tweet"]["text"]
        .as_str()
        .or_else(|| row["text"].as_str())
        .filter(|s| !s.is_empty() && s.chars().count() <= 25_000)
        .ok_or(Reason::InvalidResponse)?;
    let published_at = row["created_at"]
        .as_str()
        .ok_or(Reason::InvalidResponse)?
        .to_string();
    let mut hit = SearchResult::new(format!("https://x.com/{handle}/status/{id}"), text);
    hit.published_date = Some(published_at.clone());
    for (name, key) in [
        ("likes", "like_count"),
        ("comments", "reply_count"),
        ("reposts", "retweet_count"),
    ] {
        if let Some(value) = row["public_metrics"][key].as_u64() {
            hit.metadata.insert(name.into(), value.to_string());
        }
    }
    Ok(Item {
        hit,
        feed_sources: Vec::new(),
        details: Some(Details::X(Post {
            id,
            published_at,
            author,
            display_requirements: "https://docs.x.com/developer-terms/display-requirements",
        })),
    })
}
