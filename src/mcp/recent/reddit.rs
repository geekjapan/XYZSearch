// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::results::social::{Kind, reddit_id};

pub(super) const MAX_PAGES: usize = 2;
pub(super) const COMMENT_LIMIT: usize = 20;
pub(super) const COMMENT_DEPTH: usize = 3;

#[derive(Serialize, JsonSchema)]
pub(super) struct Post {
    id: String,
    outbound_url: Option<String>,
    comment_count: Option<u64>,
    comments: Option<Comments>,
}

impl api::Api<'_> {
    pub(super) async fn reddit_lookup(
        &mut self,
        id: &str,
        comments: bool,
    ) -> Result<Vec<Item>, Reason> {
        let data = if comments {
            self.get(
                &format!("/comments/{id}"),
                &[
                    ("depth", &COMMENT_DEPTH.to_string()),
                    ("limit", &COMMENT_LIMIT.to_string()),
                    ("sort", "top"),
                    ("raw_json", "1"),
                ],
            )
            .await?
        } else {
            self.get(
                "/api/info",
                &[("id", &format!("t3_{id}")), ("raw_json", "1")],
            )
            .await?
        };
        let (posts, replies) = if comments {
            (&data[0], Some(&data[1]))
        } else {
            (&data, None)
        };
        let row = children(posts)?.first().ok_or(Reason::NotFound)?;
        if post_id(row)? != id {
            return Err(Reason::InvalidResponse);
        }
        Ok(vec![post(row, id, replies)?])
    }

    pub(super) async fn reddit_search(&mut self, query: &str) -> Result<Vec<Item>, Reason> {
        let mut by_id = BTreeMap::new();
        let mut after = None::<String>;
        let limit = SEARCH_LIMIT.to_string();
        while self.stats.pages < self.stats.page_limit {
            let mut params = vec![
                ("q", query),
                ("sort", "new"),
                ("type", "link"),
                ("raw_json", "1"),
                ("limit", limit.as_str()),
            ];
            if let Some(cursor) = &after {
                params.push(("after", cursor.as_str()));
            }
            let page = match self.get("/search", &params).await {
                Ok(data) => data,
                Err(reason) if self.stats.pages > 0 => {
                    self.stats.warning = Some(reason);
                    break;
                }
                Err(reason) => return Err(reason),
            };
            let rows = match children(&page) {
                Ok(rows) => rows,
                Err(reason) => {
                    self.stats.warning = Some(reason);
                    break;
                }
            };
            self.stats.pages += 1;
            for row in rows.iter().take(SEARCH_LIMIT) {
                let Ok(id) = post_id(row) else {
                    self.stats.warning = Some(Reason::InvalidResponse);
                    continue;
                };
                match post(row, &id, None) {
                    Ok(item) => {
                        by_id.entry(id).or_insert(Some(item));
                    }
                    Err(reason @ (Reason::Deleted | Reason::Private)) => {
                        by_id.insert(id, None);
                        self.stats.warning = Some(reason);
                    }
                    Err(reason) => self.stats.warning = Some(reason),
                }
            }
            let next = page["data"]["after"].as_str().filter(|s| !s.is_empty());
            self.stats.has_more = next.is_some();
            let Some(next) = next else { break };
            if self.stats.pages >= self.stats.page_limit {
                break;
            }
            if self.stats.rate_limit_remaining == Some(0) {
                self.stats.warning = Some(Reason::RateLimited);
                break;
            }
            if !next.starts_with("t3_")
                || reddit_id(next).is_none()
                || after.as_deref() == Some(next)
            {
                self.stats.warning = Some(Reason::InvalidResponse);
                break;
            }
            after = Some(next.to_owned());
        }
        let items: Vec<_> = by_id.into_values().flatten().collect();
        if items.is_empty()
            && let Some(reason) = self.stats.warning
        {
            return Err(reason);
        }
        Ok(items)
    }
}

fn children(data: &Value) -> Result<&[Value], Reason> {
    data["data"]["children"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Reason::InvalidResponse)
}

fn post_id(row: &Value) -> Result<String, Reason> {
    if row["kind"] != "t3" {
        return Err(Reason::InvalidResponse);
    }
    row["data"]["id"]
        .as_str()
        .and_then(reddit_id)
        .ok_or(Reason::InvalidResponse)
}

fn post(row: &Value, id: &str, replies: Option<&Value>) -> Result<Item, Reason> {
    let data = &row["data"];
    if data["subreddit_type"] == "private" {
        return Err(Reason::Private);
    }
    if deleted(data) {
        return Err(Reason::Deleted);
    }
    let comments = replies
        .map(|listing| Comments::from_listing(listing, id))
        .transpose()?;
    let url = permalink(data, id, Kind::Post)?;
    let mut hit = SearchResult::new(url, data["title"].as_str().ok_or(Reason::InvalidResponse)?);
    hit.content = data["selftext"].as_str().unwrap_or_default().to_owned();
    hit.published_date = utc_date(data);
    for (metric, key) in [("score", "score"), ("comments", "num_comments")] {
        if let Some(value) = data[key].as_i64() {
            hit.metadata.insert(metric.into(), value.to_string());
        }
    }
    let outbound_url = if data["is_self"] == false {
        data["url_overridden_by_dest"]
            .as_str()
            .or_else(|| data["url"].as_str())
            .filter(|raw| {
                raw.len() <= 2048
                    && url::Url::parse(raw).is_ok_and(|link| {
                        matches!(link.scheme(), "http" | "https")
                            && link.has_host()
                            && link.username().is_empty()
                            && link.password().is_none()
                    })
            })
            .map(str::to_owned)
    } else {
        None
    };
    Ok(Item {
        hit,
        feed_sources: Vec::new(),
        details: Some(Details::Reddit(Post {
            id: id.to_owned(),
            outbound_url,
            comment_count: data["num_comments"].as_u64(),
            comments,
        })),
    })
}

fn utc_date(data: &Value) -> Option<String> {
    chrono::DateTime::from_timestamp(data["created_utc"].as_f64()? as i64, 0)
        .map(|d| d.to_rfc3339())
}

fn permalink(data: &Value, id: &str, kind: Kind) -> Result<String, Reason> {
    let path = data["permalink"]
        .as_str()
        .filter(|s| s.starts_with('/') && !s.starts_with("//") && s.len() <= 2048)
        .ok_or(Reason::InvalidResponse)?;
    let url = format!("https://www.reddit.com{path}");
    if !social::classify(&url)
        .is_some_and(|link| link.kind == kind && link.id.as_deref() == Some(id))
    {
        return Err(Reason::InvalidResponse);
    }
    Ok(url)
}

#[derive(Serialize, JsonSchema, Default)]
struct Comments {
    retrieved: usize,
    deleted: usize,
    has_more: bool,
    items: Vec<Comment>,
}

#[derive(Serialize, JsonSchema)]
struct Comment {
    id: String,
    parent_id: Option<String>,
    depth: usize,
    body: String,
    truncated: bool,
    url: String,
    published_at: Option<String>,
}

fn deleted(data: &Value) -> bool {
    data["is_deleted"] == true
        || !data["removed_by_category"].is_null()
        || ["body", "title", "selftext"].into_iter().any(|field| {
            data[field].as_str().is_some_and(|text| {
                matches!(
                    text.trim(),
                    "[deleted]" | "[removed]" | "[ Removed by Reddit ]"
                )
            })
        })
}

impl Comments {
    fn from_listing(root: &Value, post_id: &str) -> Result<Self, Reason> {
        let mut sample = Self::default();
        let name = format!("t3_{post_id}");
        sample.collect(root, post_id, &name, false, 1)?;
        sample.retrieved = sample.items.len();
        Ok(sample)
    }

    fn collect(
        &mut self,
        listing: &Value,
        post_id: &str,
        parent: &str,
        parent_deleted: bool,
        depth: usize,
    ) -> Result<(), Reason> {
        let rows = children(listing)?;
        if depth > COMMENT_DEPTH {
            self.has_more |= !rows.is_empty();
            return Ok(());
        }
        for row in rows {
            if self.items.len() >= COMMENT_LIMIT {
                self.has_more = true;
                break;
            }
            let data = &row["data"];
            if row["kind"] != "t1"
                || data["parent_id"] != parent
                || data["link_id"] != format!("t3_{post_id}")
            {
                self.has_more = true;
                continue;
            }
            if deleted(data) {
                self.deleted += 1;
                if data["replies"].is_object() {
                    if let Some(id) = data["id"].as_str().and_then(reddit_id) {
                        self.collect(
                            &data["replies"],
                            post_id,
                            &format!("t1_{id}"),
                            true,
                            depth + 1,
                        )?;
                    } else {
                        self.has_more = true;
                    }
                }
                continue;
            }
            let id = data["id"]
                .as_str()
                .and_then(reddit_id)
                .ok_or(Reason::InvalidResponse)?;
            if self.items.iter().any(|comment| comment.id == id) {
                continue;
            }
            let url = permalink(data, &id, Kind::Comment)?;
            if !url.contains(&format!("/comments/{post_id}/")) {
                return Err(Reason::InvalidResponse);
            }
            let text = data["body"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .ok_or(Reason::InvalidResponse)?;
            let (body, truncated) = truncate_chars(text, 500);
            let name = format!("t1_{id}");
            self.items.push(Comment {
                id,
                parent_id: (!parent_deleted).then(|| parent.to_owned()),
                depth,
                body,
                truncated,
                url,
                published_at: utc_date(data),
            });
            if data["replies"].is_object() {
                self.collect(&data["replies"], post_id, &name, false, depth + 1)?;
            }
        }
        Ok(())
    }
}
